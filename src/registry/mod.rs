//! Registration of entities and the Dome (config, permissions, validation) that serves each.
//! `EntityMeta` holds the static information, read-only after startup; `DomeConfig` writes it
//! during `Dome::initialize` with typed columns and associations, so mistakes fail to compile.

mod entity_meta;

pub use entity_meta::EntityMeta;

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::{Expr, ExprTrait};
use sea_orm::{
    ColumnTrait, Condition, EntityTrait, PrimaryKeyTrait, QueryFilter, QuerySelect, QueryTrait,
};

use crate::association::{Association, WrittenKey};
use crate::context::Context;
use crate::dome::{Dome, DomeConfig, TypedVirtual};
use crate::key::{Key, KeyColumns, KeyKind};
use crate::marshal::{Reader, Samples};
use crate::messages::Messages;
use crate::meta::column_named;
use crate::observer::ChangeObserver;
use crate::policy::resolve;
use crate::repo::RepoError;
use crate::row::primary_columns;

/// The Dome type used by a typed declaration, compared by `verify` with the registered Dome type.
#[derive(Clone, Copy)]
pub(crate) struct DomeType {
    entity: TypeId,
    dome: TypeId,
    name: &'static str,
}

impl DomeType {
    pub(crate) fn of<D: Dome>() -> Self {
        Self {
            entity: TypeId::of::<D::Entity>(),
            dome: TypeId::of::<D>(),
            name: std::any::type_name::<D>(),
        }
    }
}

/// What is asked of a registered Dome by its name (`Registry::ops`).
#[async_trait]
pub(crate) trait DomeOps: Send + Sync {
    /// Whether the viewer may know the column `name`.
    async fn column_shown(&self, ctx: &Context, name: &str) -> Result<bool, RepoError>;

    /// The column with the JSON key `json_key`, as an expression for a query on its table. `None` if
    /// there is none or the viewer may not know it.
    async fn column_by_key(&self, ctx: &Context, json_key: &str)
    -> Result<Option<Expr>, RepoError>;

    /// The condition of the rows of its table that do not meet `matching`, a condition on the same
    /// table. One that is NULL for a row is not met.
    fn not_matching(&self, matching: Condition) -> Condition;

    /// Checks that cakedome can follow the serde of the Model, and reads the defaults with it.
    /// `Usage` is a mistake of the developer.
    fn check_input(&self, registry: &Registry) -> Result<(), RepoError>;
}

#[async_trait]
impl<D: Dome> DomeOps for D {
    async fn column_shown(&self, ctx: &Context, name: &str) -> Result<bool, RepoError> {
        let meta = ctx.registry().meta_of::<D::Entity>();
        let Some(field) = meta.and_then(|meta| meta.field(name)) else {
            return Ok(false);
        };
        if field.hidden {
            return Ok(false);
        }
        Ok(resolve::column_access(ctx, self).await?.shows(field))
    }

    async fn column_by_key(
        &self,
        ctx: &Context,
        json_key: &str,
    ) -> Result<Option<Expr>, RepoError> {
        let meta = ctx.registry().meta_of::<D::Entity>();
        let field = meta.and_then(|meta| meta.fields.iter().find(|f| f.json_key == json_key));
        match field {
            Some(field) if self.column_shown(ctx, field.name).await? => {
                Ok(column_named::<D::Entity>(field.name).map(ColumnTrait::into_expr))
            }
            _ => Ok(None),
        }
    }

    fn not_matching(&self, matching: Condition) -> Condition {
        // NOT IN over the foreign key of an association would drop every row once the subquery yields a
        // NULL, so the matching rows are selected by their own primary key instead.
        let matched = D::Entity::find()
            .select_only()
            .columns(primary_columns::<D>())
            .filter(matching)
            .into_query();
        let key = Expr::tuple(primary_columns::<D>().map(ColumnTrait::into_expr));
        Condition::all().add(key.not_in_subquery(matched))
    }

    fn check_input(&self, registry: &Registry) -> Result<(), RepoError> {
        let reader = Reader::of::<D>(registry, None)?;
        reader.check_time_of_delete()?;
        reader.check_defaults::<D::Entity>()
    }
}

/// The registration of one entity; the Dome is held type-erased.
pub(crate) struct Entry {
    pub(crate) meta: EntityMeta,
    /// An `Arc<D>` boxed as `dyn Any`.
    dome: Box<dyn Any + Send + Sync>,
    /// The Dome again, for callers that know only its name.
    ops: Arc<dyn DomeOps>,
    /// The virtual fields as a `Vec<TypedVirtual<E>>` boxed as `dyn Any`, in registration order.
    pub(crate) virtual_values: Box<dyn Any + Send + Sync>,
    /// The registered Dome type, compared by `verify` with the types of typed declarations.
    dome_type: DomeType,
    /// Found when first used, or the message of the mistake that keeps them from being found.
    samples: OnceLock<Result<Samples, String>>,
}

/// The registry: entity type to registration. Built at startup, then read-only (shared by `Arc`
/// through `Context`).
#[derive(Default)]
pub struct Registry {
    entries: HashMap<TypeId, Entry>,
    order: Vec<TypeId>,
    observers: Vec<Arc<dyn ChangeObserver>>,
    messages: Messages,
}

impl Registry {
    /// Creates an empty registry.
    ///
    /// ```text
    /// let mut registry = Registry::new();
    /// registry.add(customers::CustomersDome);
    /// registry.verify();
    /// ```
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the message templates for errors, by the keys of `messages::DEFAULTS`; keys left out
    /// keep the default. `{name}` in a template is replaced by the error's value of that name. A
    /// second call replaces all of them.
    pub fn set_messages(&mut self, entries: &[(&'static str, &'static str)]) {
        self.messages = Messages::new(entries);
    }

    /// Returns the message table.
    pub(crate) fn messages(&self) -> &Messages {
        &self.messages
    }

    /// Registers a Dome and returns its `DomeConfig` after applying `D::initialize` once.
    ///
    /// The entity starts with no managed column: hard delete, no time or order columns, no
    /// defaults and no `unique` group except a primary key that is a string or has several columns.
    /// `initialize` and the returned config set them.
    ///
    /// The returned config can be chained further (for example in tests that need a different
    /// setup). Panics if the entity or the Dome name is registered twice, a `String` of the primary
    /// key is not in a string column (`String(..)` or `Char(..)`) or `auto_increment` is set on a key
    /// other than `i32`, `i64`, `u32` and `u64`. `verify` makes the checks that need every Dome or
    /// the whole config.
    ///
    /// ```text
    /// registry.add(OrdersDome);
    /// registry.add(CustomersDome { credit_cap: config.credit_cap });
    /// registry.add(AppDome::<master_colors::Entity>::new()); // a Dome shared by several entities
    /// ```
    pub fn add<D: Dome>(&mut self, dome: D) -> DomeConfig<'_, D::Entity> {
        let name = <D as Dome>::dome_name();
        if self.contains::<D::Entity>() {
            panic!("an Entity is registered twice: {name}");
        }
        if self.meta(name).is_some() {
            panic!("a Dome with the same name is registered twice: {name}");
        }
        let dome = Arc::new(dome);
        let mut meta = EntityMeta::new::<D::Entity>(name, Key::<D>::kinds());
        check_primary_key::<D::Entity>(&meta);
        // The client sends a string key and one of several columns, so a duplicate becomes a 422
        // `unique` on the first key column before the DB's primary key conflict (409).
        if meta.key.len() > 1 || meta.key == [KeyKind::String] {
            meta.add_unique(meta.primary_key().to_vec());
        }
        let entry = Entry {
            meta,
            dome: Box::new(dome.clone()),
            ops: dome,
            virtual_values: Box::new(Vec::<TypedVirtual<D::Entity>>::new()),
            dome_type: DomeType::of::<D>(),
            samples: OnceLock::new(),
        };
        self.entries.insert(TypeId::of::<D::Entity>(), entry);
        self.order.push(TypeId::of::<D::Entity>());
        D::initialize(DomeConfig::new(self))
    }

    /// Registers an observer for saves, deletes and restores, called in registration order.
    ///
    /// Panics if the same `name()` is registered twice. May be called before or after `add` and
    /// `verify`.
    pub fn observe(&mut self, observer: impl ChangeObserver) {
        let name = observer.name();
        if self.observers.iter().any(|o| o.name() == name) {
            panic!("an observer is registered twice: {name}");
        }
        self.observers.push(Arc::new(observer));
    }

    /// Returns the observers in registration order.
    pub(crate) fn observers(&self) -> &[Arc<dyn ChangeObserver>] {
        &self.observers
    }

    /// Returns the static information of `E`, or `None` if unregistered.
    pub fn meta_of<E: EntityTrait>(&self) -> Option<&EntityMeta> {
        self.entries.get(&TypeId::of::<E>()).map(|e| &e.meta)
    }

    /// Returns the registration of `D`, or `None` if `D::Entity` is unregistered or registered with
    /// another Dome type.
    fn entry_of<D: Dome>(&self) -> Option<&Entry> {
        self.entries
            .get(&TypeId::of::<D::Entity>())
            .filter(|e| e.dome_type.dome == TypeId::of::<D>())
    }

    /// Returns the static information of `D`'s entity, or `NotRegistered` naming the Dome.
    pub(crate) fn registered_meta<D: Dome>(&self) -> Result<&EntityMeta, RepoError> {
        self.entry_of::<D>()
            .map(|e| &e.meta)
            .ok_or_else(not_registered::<D>)
    }

    /// Returns the samples for the input of `D`'s entity. `Usage` if there are none, which `verify`
    /// finds at startup.
    pub(crate) fn samples<D: Dome>(&self) -> Result<&Samples, RepoError> {
        let entry = self.entry_of::<D>().ok_or_else(not_registered::<D>)?;
        let samples = entry
            .samples
            .get_or_init(|| Samples::find::<D::Entity>(&entry.meta));
        samples.as_ref().map_err(RepoError::usage)
    }

    /// Returns the static information of the entity with this Dome name, or `None`.
    pub fn meta(&self, name: &str) -> Option<&EntityMeta> {
        self.entries
            .values()
            .map(|e| &e.meta)
            .find(|m| m.name == name)
    }

    /// Returns the operations of the Dome with this name, or `None`.
    pub(crate) fn ops(&self, name: &str) -> Option<&Arc<dyn DomeOps>> {
        self.entries
            .values()
            .find(|e| e.meta.name == name)
            .map(|e| &e.ops)
    }

    /// Returns the static information of every entity, in registration order.
    pub fn metas_in_order(&self) -> impl Iterator<Item = &EntityMeta> {
        self.order
            .iter()
            .filter_map(|id| self.entries.get(id).map(|e| &e.meta))
    }

    /// Returns direct associations in registration order, or `None` for an unknown Dome name.
    /// Registry lookups describe declarations. They do not check the caller's permissions.
    pub fn associations(&self, source: &str) -> Option<&[Arc<dyn Association>]> {
        self.meta(source).map(|m| m.relations.as_slice())
    }

    /// Looks up a declaration by the source Dome name and the association name.
    pub fn association(&self, source: &str, name: &str) -> Option<&dyn Association> {
        self.meta(source)?.relation(name).map(Arc::as_ref)
    }

    /// Checks the whole registration, to be called once after every entity is added; panics on a
    /// mistake.
    ///
    /// It checks that the Dome types of the targets and join tables of the associations are
    /// registered, and that the type of each foreign key fits the column it refers to.
    ///
    /// Associations that can write the same foreign key must refer to the same column of the same
    /// table, and the belongsTo of one Dome also to the same Dome. A hasMany, hasOne or
    /// many-to-many with a `filter` or `finder` only reads and is not compared.
    ///
    /// A primary key whose type is for another number of columns than it has, possible in an Entity
    /// written by hand, is refused.
    ///
    /// It checks that cakedome can follow the serde of each Model, which decides the JSON of a row:
    ///
    /// - The Model is deserialized as a struct. `#[serde(flatten)]` or a conversion of the whole
    ///   Model (`#[serde(from = "..")]`, `try_from`) would hide the names of the fields.
    /// - It finds a sample for each column, a value that passes the `Deserialize` of the column.
    ///   Samples stand in for the columns that an input of `Repo::patch` leaves out; they are never
    ///   saved. A column that refuses all of them, as with a `deserialize_with` that takes one form
    ///   only, needs `DomeConfig::json_example`.
    /// - A column has the same key when it is serialized and when it is deserialized. No two columns
    ///   have the same one, and none has `_joinData`, the key of the join row of a many-to-many.
    /// - serde and `ColumnTrait::json_key` do not give a column two keys that differ only in `_`, `-`
    ///   and the case. They do for a field with a `_` at an end, such as `_version`, or two in a row,
    ///   under a `rename_all` of `snake_case`, `kebab-case` or the uppercase form of one, as SeaORM
    ///   drops the `_`, and under most of them for a name that is not in snake case. Such a field
    ///   needs `#[serde(rename = "_version")]`. A column with `#[serde(skip)]` is taken for one if a
    ///   field that is no column has such a name: rename that field.
    ///
    /// It does not find every wrong key. A column renamed to the key of another one, for example only
    /// when it is serialized, is taken for that other column, so that `hide` does not leave it out. So is
    /// a field that is no column, such as `version` beside the column `_version` above. An
    /// Entity written by hand has to implement `ColumnTrait::json_key` for the columns that serde
    /// renames. Without it, a name that differs only in `_`, `-` and the case, as `rename_all` makes
    /// them, is refused, and a column with any other name is missing from the JSON.
    ///
    /// It reads each `DomeConfig::default` like an input. A primary key, a creation or update time
    /// and a soft delete flag take none, which no save would use, nor does a column that the
    /// `Deserialize` of the Model skips.
    ///
    /// The column of `DomeConfig::soft_deleted_at` is an `Option` in the Model, as it is NULL in a row
    /// that is not deleted. It is not the creation or update time too, nor is one column both of
    /// these.
    ///
    /// Other than that, it does not compare the Rust type of a column with its column type: a mismatch
    /// fails when SeaORM reads or writes the row.
    ///
    /// It does not use the DB.
    pub fn verify(&self) {
        for meta in self.metas_in_order() {
            meta.verify_primary_key();
            meta.verify_managed_times();
            for relation in &meta.relations {
                relation.verify(meta, self);
            }
        }
        for entry in self.order.iter().filter_map(|id| self.entries.get(id)) {
            if let Err(mistake) = entry.ops.check_input(self) {
                panic!("{mistake}");
            }
        }
        self.check_written_keys();
    }

    fn check_written_keys(&self) {
        struct Written<'r> {
            source: &'r str,
            association: &'static str,
            belongs_to: bool,
            key: WrittenKey,
        }
        let mut written: Vec<Written<'_>> = Vec::new();
        for source in self.metas_in_order() {
            for relation in &source.relations {
                for key in relation.written_keys() {
                    let new = Written {
                        source: &source.name,
                        association: relation.name(),
                        belongs_to: relation.reference_check().is_some(),
                        key,
                    };
                    let conflict = written.iter().find(|old| {
                        let same_key = old.key.foreign_key == new.key.foreign_key;
                        let other_column = old.key.target != new.key.target;
                        // A save checks the target once, and another Dome of the same table may
                        // let the caller view other rows.
                        let same_check =
                            old.belongs_to && new.belongs_to && old.source == new.source;
                        let other_dome_in_check =
                            same_check && old.key.target_dome != new.key.target_dome;
                        same_key && (other_column || other_dome_in_check)
                    });
                    if let Some(old) = conflict {
                        panic!(
                            "{}: associations {}.{} and {}.{} can both write this foreign key but refer to different targets: {}.{} and {}.{}",
                            new.key.foreign_key,
                            old.source,
                            old.association,
                            new.source,
                            new.association,
                            old.key.target_dome,
                            old.key.target.column,
                            new.key.target_dome,
                            new.key.target.column
                        );
                    }
                    written.push(new);
                }
            }
        }
    }

    /// Returns the static information of the Dome type `D` that an association declares. Panics if
    /// its Entity is unregistered, even if another Entity has the same Dome name, or registered with
    /// another Dome type.
    pub(crate) fn declared_meta<D: Dome>(
        &self,
        dome: &str,
        association: &str,
        role: &str,
    ) -> &EntityMeta {
        let declared = DomeType::of::<D>();
        let Some(registered) = self.entries.get(&declared.entity) else {
            panic!(
                "{dome}: association {association}: {role} {} is not registered",
                declared.name
            );
        };
        if registered.dome_type.dome != declared.dome {
            panic!(
                "{dome}: association {association}: {role} type {} differs from the registered Dome type {}",
                declared.name, registered.dome_type.name
            );
        }
        &registered.meta
    }

    /// Returns whether `E` is registered.
    pub fn contains<E: EntityTrait>(&self) -> bool {
        self.entries.contains_key(&TypeId::of::<E>())
    }

    /// Returns the registered Dome `D` as the type it was added with (so its startup settings can
    /// be read), or `None` if `D::Entity` is unregistered or registered with another Dome type.
    ///
    /// `Repo` turns `None` into `NotRegistered`.
    pub fn dome<D: Dome>(&self) -> Option<Arc<D>> {
        let e = self.entry_of::<D>()?;
        e.dome.downcast_ref::<Arc<D>>().cloned()
    }

    pub(crate) fn entry_mut<E: EntityTrait>(&mut self) -> &mut Entry {
        self.entries
            .get_mut(&TypeId::of::<E>())
            .expect("registered by add()")
    }

    /// Returns the virtual fields of `E` in registration order; empty if unregistered.
    pub(crate) fn virtual_values<E: EntityTrait>(&self) -> &[TypedVirtual<E>] {
        self.entries
            .get(&TypeId::of::<E>())
            .and_then(|e| e.virtual_values.downcast_ref::<Vec<TypedVirtual<E>>>())
            .map_or(&[], Vec::as_slice)
    }
}

/// The error for a Dome that is not registered, also if its Entity is, with another Dome type.
pub(crate) fn not_registered<D: Dome>() -> RepoError {
    RepoError::NotRegistered(<D as Dome>::dome_name().to_string())
}

/// Panics if `auto_increment` is set on a key that is not one integer, or a `String` of the key is
/// not in a string column.
fn check_primary_key<E: EntityTrait>(meta: &EntityMeta) {
    let is_integer = matches!(
        meta.key[..],
        [KeyKind::BigInteger | KeyKind::Integer | KeyKind::BigUnsigned | KeyKind::Unsigned]
    );
    if !is_integer && <E::PrimaryKey as PrimaryKeyTrait>::auto_increment() {
        let kinds: Vec<&str> = meta.key.iter().map(KeyKind::as_str).collect();
        panic!(
            "{}: the primary key is {} but auto_increment is set (auto_increment is only for one column of big_integer, integer, big_unsigned or unsigned)",
            E::default().table_name(),
            kinds.join(", ")
        );
    }
    for (primary, kind) in meta.primary_fields().zip(&meta.key) {
        if *kind == KeyKind::String && primary.key_kind() != Some(KeyKind::String) {
            panic!(
                "{}: the primary key {} has type {}, which cannot be a key: use a string column (VARCHAR)",
                meta.name,
                primary.name,
                primary.key_type_name()
            );
        }
    }
}

//! Registration of entities and the Dome (config, permissions, validation) that serves each.
//! `EntityMeta` holds the static information, read-only after startup; `DomeConfig` writes it
//! during `Dome::initialize` with typed columns and associations, so mistakes fail to compile.

mod entity_meta;

pub use entity_meta::EntityMeta;

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::Arc;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{EntityName, EntityTrait, PrimaryKeyTrait};

use crate::association::{Association, WrittenKey};
use crate::context::Context;
use crate::dome::{Dome, DomeConfig, TypedVirtual};
use crate::key::{Key, KeyKind, RowKey};
use crate::messages::Messages;
use crate::meta::{FieldKind, FieldMeta};
use crate::observer::ChangeObserver;
use crate::policy::resolve;
use crate::repo::RepoError;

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
    /// Whether the column `name` is readable at table level.
    async fn column_readable(&self, ctx: &Context, name: &str) -> Result<bool, RepoError>;

    /// The paths of `Dome::default_contain`, unchecked.
    fn default_contain(&self, ctx: &Context) -> Vec<&'static str>;
}

#[async_trait]
impl<D: Dome> DomeOps for D {
    async fn column_readable(&self, ctx: &Context, name: &str) -> Result<bool, RepoError> {
        let access = resolve::column_access(ctx, self).await?;
        Ok(access.can_read_named(name))
    }

    fn default_contain(&self, ctx: &Context) -> Vec<&'static str> {
        Dome::default_contain(self, ctx)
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
    pub(crate) skipped_observers: Vec<&'static str>,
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

    /// Sets the message table for errors; keys not in it keep the default. A second call replaces
    /// it.
    pub fn set_messages(&mut self, entries: &[(&'static str, &'static str)]) {
        self.messages = Messages::new(entries);
    }

    /// Returns the message table.
    pub fn messages(&self) -> &Messages {
        &self.messages
    }

    /// Registers a Dome and returns its `DomeConfig` after applying `D::initialize` once.
    ///
    /// The entity starts with no managed column: hard delete, no time or order columns, no
    /// defaults and no `unique` group except the string primary key's. `initialize` and the
    /// returned config set them.
    ///
    /// The returned config can be chained further (for example in tests that need a different
    /// setup). Panics if the entity or the Dome name is registered twice, a column type is
    /// unsupported or `auto_increment` is set on a non-integer key.
    ///
    /// ```text
    /// registry.add(OrdersDome);
    /// registry.add(CustomersDome { credit_cap: config.credit_cap });
    /// registry.add(AppDome::<master_colors::Entity>::new()); // a Dome shared by several entities
    /// ```
    pub fn add<D: Dome>(&mut self, dome: D) -> DomeConfig<'_, D::Entity> {
        let name = <D as Dome>::dome_name().to_string();
        if self.entries.values().any(|e| e.meta.name == name)
            && !self.entries.contains_key(&TypeId::of::<D::Entity>())
        {
            panic!("a Dome with the same name is registered twice: {name}");
        }
        let dome = Arc::new(dome);
        let key = <Key<D> as RowKey>::KIND;
        if key != KeyKind::BigInteger
            && <<D::Entity as EntityTrait>::PrimaryKey as PrimaryKeyTrait>::auto_increment()
        {
            panic!(
                "{}: the primary key is {} but auto_increment is set (auto_increment is only for big_integer)",
                <D::Entity as Default>::default().table_name(),
                key.as_str()
            );
        }
        let mut meta = EntityMeta::new::<D::Entity>(&name, key);
        if key == KeyKind::String
            && let Some(primary) = meta.primary_field()
            && !matches!(primary.kind, FieldKind::String { .. })
        {
            panic!(
                "{name}: the primary key {} has type {}, but a string key needs a length (String(StringLen::N(n)))",
                primary.name,
                primary.kind.as_str()
            );
        }
        // A string key is sent by the client, so a duplicate key becomes a 422 `unique` on the key
        // column before the DB's primary key conflict (409).
        if key == KeyKind::String
            && let Some(primary) = meta.primary_field().map(|f| f.name)
        {
            meta.add_unique(vec![primary]);
        }
        let entry = Entry {
            meta,
            dome: Box::new(dome.clone()),
            ops: dome,
            virtual_values: Box::new(Vec::<TypedVirtual<D::Entity>>::new()),
            dome_type: DomeType::of::<D>(),
            skipped_observers: Vec::new(),
        };
        if self
            .entries
            .insert(TypeId::of::<D::Entity>(), entry)
            .is_some()
        {
            panic!("an Entity is registered twice: {name}");
        }
        self.order.push(TypeId::of::<D::Entity>());
        D::initialize(DomeConfig::new(self))
    }

    /// Registers an observer for saves and deletes, called in registration order.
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

    pub(crate) fn observers_of<E: EntityTrait>(&self) -> Vec<Arc<dyn ChangeObserver>> {
        let Some(entry) = self.entries.get(&TypeId::of::<E>()) else {
            return Vec::new();
        };
        self.observers
            .iter()
            .filter(|o| !entry.skipped_observers.contains(&o.name()))
            .cloned()
            .collect()
    }

    /// Returns the static information of `E`, or `None` if unregistered.
    pub fn meta_of<E: EntityTrait>(&self) -> Option<&EntityMeta> {
        self.entries.get(&TypeId::of::<E>()).map(|e| &e.meta)
    }

    /// Returns the static information of `D`'s entity, or `NotRegistered` naming the Dome.
    pub(crate) fn registered_meta<D: Dome>(&self) -> Result<&EntityMeta, RepoError> {
        self.meta_of::<D::Entity>()
            .ok_or_else(|| RepoError::NotRegistered(<D as Dome>::dome_name().to_string()))
    }

    /// Returns the static information of the entity with this Dome name, or `None`.
    pub fn meta(&self, name: &str) -> Option<&EntityMeta> {
        self.entries
            .values()
            .map(|e| &e.meta)
            .find(|m| m.name == name)
    }

    /// Returns the operations of the Dome with this name, or `None`.
    pub(crate) fn ops(&self, name: &str) -> Option<&dyn DomeOps> {
        self.entries
            .values()
            .find(|e| e.meta.name == name)
            .map(|e| e.ops.as_ref())
    }

    /// Returns the static information of every entity, in registration order.
    pub fn metas_in_order(&self) -> impl Iterator<Item = &EntityMeta> {
        self.order
            .iter()
            .filter_map(|id| self.entries.get(id).map(|e| &e.meta))
    }

    /// Returns the fields of `E`, or `None` if unregistered.
    pub fn fields_of<E: EntityTrait>(&self) -> Option<&[FieldMeta]> {
        self.meta_of::<E>().map(|m| m.fields.as_slice())
    }

    /// Returns the associations of `E` in registration order, or `None` if unregistered.
    pub fn relations_of<E: EntityTrait>(&self) -> Option<&[Arc<dyn Association>]> {
        self.meta_of::<E>().map(|m| m.relations.as_slice())
    }

    /// Returns direct associations in registration order, or `None` for an unknown Dome name.
    /// Registry lookups describe declarations. They do not check the caller's permissions.
    pub fn associations(&self, source: &str) -> Option<&[Arc<dyn Association>]> {
        self.meta(source).map(|m| m.relations.as_slice())
    }

    /// Looks up a declaration by the source Dome name and the association name.
    pub fn association(&self, source: &str, name: &str) -> Option<&dyn Association> {
        self.associations(source)?
            .iter()
            .find(|a| a.name() == name)
            .map(Arc::as_ref)
    }

    /// Checks the whole registration, to be called once after every entity is added; panics on a
    /// mistake.
    ///
    /// It checks that the Dome types of the targets and join tables of the built-in associations are
    /// registered, that hasMany children have the foreign key column, and `skip_observer` names.
    ///
    /// Built-in associations that can write the same foreign key must refer to the same column of
    /// the same table, and the belongsTo of one Dome also to the same Dome. A hasMany, hasOne or
    /// many-to-many with a `filter` or `finder` only reads and is not compared, nor is an
    /// association of the application.
    ///
    /// It does not use the DB.
    pub fn verify(&self) {
        for full in self.entries.values() {
            let entry = &full.meta;
            for name in &full.skipped_observers {
                if !self.observers.iter().any(|o| o.name() == *name) {
                    panic!("{}: skip_observer {name} is not registered", entry.name);
                }
            }
            for relation in &entry.relations {
                relation.verify(entry, self);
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
                let Some(built_in) = relation.built_in() else {
                    continue;
                };
                for key in built_in.written_keys() {
                    let new = Written {
                        source: &source.name,
                        association: relation.name(),
                        belongs_to: built_in.reference_check().is_some(),
                        key,
                    };
                    let conflict = written.iter().find(|old| {
                        // A save checks the target once, and another Dome of the same table may
                        // let the caller view other rows.
                        let one_check =
                            old.belongs_to && new.belongs_to && old.source == new.source;
                        old.key.foreign_key == new.key.foreign_key
                            && (old.key.target != new.key.target
                                || one_check && old.key.target_dome != new.key.target_dome)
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
        table: &str,
        association: &str,
        role: &str,
    ) -> &EntityMeta {
        let declared = DomeType::of::<D>();
        let Some(registered) = self.entries.get(&declared.entity) else {
            panic!(
                "{table}: association {association}: {role} {} is not registered",
                declared.name
            );
        };
        if registered.dome_type.dome != declared.dome {
            panic!(
                "{table}: association {association}: {role} type {} differs from the registered Dome type {}",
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
        let e = self.entries.get(&TypeId::of::<D::Entity>())?;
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

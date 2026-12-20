//! Registration of entities and the Dome (config, permissions, validation) that serves each.
//! `EntityMeta` holds the static information, read-only after startup; `DomeConfig` writes it
//! during `Dome::initialize` with typed columns and associations, so mistakes fail to compile.

mod entity_meta;
mod string_keys;

use crate::messages::Messages;
pub use entity_meta::EntityMeta;
pub(crate) use string_keys::StringKeys;
pub use string_keys::{KeyColumnProblem, VerifyKeysError};

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use sea_orm::{DatabaseConnection, EntityName, EntityTrait, PrimaryKeyTrait};

use crate::association::Association;
use crate::context::Connection;
use crate::defaults::DynamicDefault;
use crate::dome::{Dome, DomeConfig, TypedVirtual};
use crate::json::{TargetOps, ops_of};
use crate::key::{Key, KeyKind, RowKey};
use crate::meta::{FieldKind, FieldMeta};
use crate::observer::ChangeObserver;
use crate::repo::{RepoError, TypedDecl, typed_decl_of};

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

/// The registration of one entity; the Dome is held type-erased.
pub(crate) struct Entry {
    pub(crate) meta: EntityMeta,
    /// An `Arc<D>` boxed as `dyn Any`.
    dome: Box<dyn Any + Send + Sync>,
    /// The operations of the Dome, for callers that know only the name.
    ops: Arc<dyn TargetOps>,
    pub(crate) dynamic_defaults: Vec<(&'static str, Arc<dyn DynamicDefault>)>,
    /// The virtual fields as a `Vec<TypedVirtual<E>>` boxed as `dyn Any`, in registration order.
    pub(crate) virtual_values: Box<dyn Any + Send + Sync>,
    /// The registered Dome type, compared by `verify` with the types of typed declarations.
    dome_type: DomeType,
    pub(crate) skipped_observers: Vec<&'static str>,
    /// The DB table of the entity; the Dome name may differ.
    schema_name: Option<String>,
    table_name: &'static str,
}

/// The registry: entity type to registration. Built at startup, then read-only (shared by `Arc`
/// through `Context`).
pub struct Registry {
    entries: HashMap<TypeId, Entry>,
    order: Vec<TypeId>,
    base_labels: HashMap<String, String>,
    base_entity_labels: HashMap<String, String>,
    observers: Vec<Arc<dyn ChangeObserver>>,
    messages: Messages,
    /// Built on first use and reset by `add`.
    string_keys: OnceLock<Arc<StringKeys>>,
}

impl Registry {
    /// Creates a registry from two label dictionaries; pass `&[]` for none.
    ///
    /// `entity_labels` maps Dome names to entity labels (precedence: `Dome::initialize`'s `label`,
    /// this dictionary, the Dome name). `labels` maps column names to field labels (precedence:
    /// explicit in `Dome::initialize`, this dictionary, the column name), also for foreign key
    /// columns and virtual fields.
    ///
    /// ```text
    /// let mut registry = Registry::new(ENTITY_LABELS, BASE_LABELS);
    /// registry.add(customers::CustomersDome);
    /// registry.verify();
    /// ```
    pub fn new(entity_labels: &[(&str, &str)], labels: &[(&str, &str)]) -> Self {
        let to_map = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<HashMap<String, String>>()
        };
        Registry {
            entries: HashMap::new(),
            order: Vec::new(),
            base_labels: to_map(labels),
            base_entity_labels: to_map(entity_labels),
            observers: Vec::new(),
            messages: Messages::default(),
            string_keys: OnceLock::new(),
        }
    }

    /// Sets the message table for errors and warnings; keys not in it keep the default. A second
    /// call replaces it.
    pub fn set_messages(&mut self, entries: &[(&'static str, &'static str)]) {
        self.messages = Messages::new(entries);
    }

    /// Returns the message table.
    pub fn messages(&self) -> &Messages {
        &self.messages
    }

    /// Returns the label of the field `name` in the dictionary given to `new`.
    pub(crate) fn base_label(&self, name: &str) -> Option<&str> {
        self.base_labels.get(name).map(String::as_str)
    }

    /// Registers a Dome and returns its `DomeConfig` after applying `D::initialize` once.
    ///
    /// The entity starts with no managed column: hard delete, no time or order columns, no
    /// defaults and no `unique` or `warn_duplicate` group except the string primary key's.
    /// `initialize` and the returned config set them.
    ///
    /// The returned config can be chained further (for example in tests that need a different
    /// setup). Panics if the entity or the Dome name is registered twice, a column type is
    /// unsupported or `auto_increment` is set on a non-integer key.
    ///
    /// ```text
    /// registry.add(OrdersDome);
    /// registry.add(CustomersDome { credit_cap: config.credit_cap });
    /// registry.add(DefaultDome::<master_colors::Entity>::new());
    /// ```
    pub fn add<D: Dome>(&mut self, dome: D) -> DomeConfig<'_, D::Entity> {
        self.string_keys = OnceLock::new();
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
        let mut meta =
            EntityMeta::new::<D::Entity>(&name, key, &self.base_entity_labels, &self.base_labels);
        if key == KeyKind::String
            && let Some(primary) = meta.fields.iter().find(|f| f.primary_key)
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
            && let Some(primary) = meta.fields.iter().find(|f| f.primary_key).map(|f| f.name)
        {
            meta.add_unique(vec![primary]);
        }
        let table = <D::Entity as Default>::default();
        let entry = Entry {
            meta,
            dome: Box::new(dome.clone()),
            ops: ops_of::<D>(),
            dynamic_defaults: Vec::new(),
            virtual_values: Box::new(Vec::<TypedVirtual<D::Entity>>::new()),
            dome_type: DomeType::of::<D>(),
            skipped_observers: Vec::new(),
            schema_name: table.schema_name().map(str::to_string),
            table_name: table.table_name(),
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
    pub(crate) fn ops(&self, name: &str) -> Option<Arc<dyn TargetOps>> {
        self.entries
            .values()
            .find(|e| e.meta.name == name)
            .map(|e| Arc::clone(&e.ops))
    }

    /// Returns the static information of every entity, in registration order.
    pub fn metas_in_order(&self) -> impl Iterator<Item = &EntityMeta> {
        self.order
            .iter()
            .filter_map(|id| self.entries.get(id).map(|e| &e.meta))
    }

    /// Returns the static information of every entity on this physical table (the schema name is
    /// not compared), in registration order. One table can be served by several Domes; use `meta`
    /// to look one up by its Dome name.
    pub fn metas_for_table(&self, table: &str) -> impl Iterator<Item = &EntityMeta> {
        self.order
            .iter()
            .filter_map(|id| self.entries.get(id))
            .filter(move |e| e.table_name == table)
            .map(|e| &e.meta)
    }

    /// Returns the display name of `E`, or `None` if unregistered.
    pub fn label_of<E: EntityTrait>(&self) -> Option<&str> {
        self.meta_of::<E>().map(|m| m.label.as_str())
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

    /// Iterates over all direct declarations from one Dome name to another, in registration order.
    pub fn associations_between(
        &self,
        source: &str,
        target: &str,
    ) -> impl Iterator<Item = &dyn Association> {
        self.associations(source)
            .unwrap_or_default()
            .iter()
            .filter(move |a| a.target() == target)
            .map(Arc::as_ref)
    }

    /// Iterates over the sources and declarations targeting this Dome name, in Dome and
    /// association registration order. Includes self-references and never infers inverse links.
    pub fn incoming_associations(
        &self,
        target: &str,
    ) -> impl Iterator<Item = (&EntityMeta, &dyn Association)> {
        self.metas_in_order()
            .flat_map(|source| source.relations.iter().map(move |a| (source, a.as_ref())))
            .filter(move |(_, a)| a.target() == target)
    }

    /// Returns the display field column of `E`, or `None` if unregistered.
    pub fn display_field_of<E: EntityTrait>(&self) -> Option<&'static str> {
        self.meta_of::<E>().map(|m| m.display_field)
    }

    /// Checks the whole registration, to be called once after every entity is added; panics on a
    /// mistake.
    ///
    /// It checks that the display field is a column or a registered virtual field, that
    /// association targets are registered (with the table name in the message), that hasMany
    /// children have the foreign key column, dynamic defaults (`DynamicDefault::verify`),
    /// `skip_observer` names, and that the Dome types of typed declarations (including those added
    /// with `DomeConfig::add_association`) match the registered Dome types.
    ///
    /// It does not use the DB. With string keys, call `verify_keys` on the connection as well.
    pub fn verify(&self) {
        for full in self.entries.values() {
            let entry = &full.meta;
            let display = entry.display_field;
            if !entry.fields.iter().any(|f| f.name == display)
                && !entry.virtual_fields.iter().any(|v| v.name == display)
            {
                panic!(
                    "{}: display field {display} is not a column or a registered virtual field",
                    entry.name
                );
            }
            for name in &full.skipped_observers {
                if !self.observers.iter().any(|o| o.name() == *name) {
                    panic!("{}: skip_observer {name} is not registered", entry.name);
                }
            }
            for (column, default) in &full.dynamic_defaults {
                default.verify(self, &entry.name, column);
            }
            for relation in &entry.relations {
                relation.verify(entry, self);
            }
        }
    }

    /// Checks that the DB compares and stores the string keys as Rust does, and returns the
    /// connection to pass to `Context::new`.
    ///
    /// Call it once per connection pool, after `verify`, and keep the result. While a registry has
    /// string keys, every read and write on any other connection fails with
    /// `RepoError::UnverifiedKeys`. Without string keys it runs no query.
    ///
    /// ```text
    /// registry.verify();
    /// let db = registry.verify_keys(&db).await?;
    /// // For each request; `registry` is the same one, in an `Arc`.
    /// let ctx = Context::new(identity, db.clone(), authz, registry.clone());
    /// ```
    ///
    /// The string keys are the `String` primary keys and the string columns that associations join
    /// on (foreign keys, also those of join tables, and the columns they point at). Accepted
    /// columns:
    ///
    /// - MySQL: `VARCHAR` with the collation `utf8mb4_0900_bin`.
    /// - PostgreSQL: `varchar` or `text` with a deterministic collation, in a UTF-8 database. A
    ///   foreign key and the column it points at have the same collation, or one of them has the
    ///   default one.
    /// - SQLite: enable cakedome's `sqlite` feature. Use a type with TEXT affinity (such as
    ///   `VARCHAR` or `TEXT`) and the built-in `BINARY` collation on both the column and its
    ///   entries in primary keys and unique indexes. Do not override `BINARY` on the connection.
    ///
    /// On MySQL and PostgreSQL the column must also hold as many characters as the entity allows;
    /// SQLite does not limit the length. All columns that are missing or not accepted are returned
    /// together in `VerifyKeysError::Columns`.
    ///
    /// Check again after changing the columns or indexes.
    pub async fn verify_keys(
        &self,
        db: &DatabaseConnection,
    ) -> Result<Connection, VerifyKeysError> {
        let keys = self.string_keys();
        let problems = keys.problems(db).await?;
        if problems.is_empty() {
            Ok(Connection::verified(db.clone(), Arc::clone(keys)))
        } else {
            Err(VerifyKeysError::Columns(problems))
        }
    }

    pub(crate) fn string_keys(&self) -> &Arc<StringKeys> {
        self.string_keys
            .get_or_init(|| Arc::new(StringKeys::of(self)))
    }

    /// Panics if the Dome type `D` declared by an association differs from the one registered for
    /// its Entity. An unregistered Entity is not checked.
    pub(crate) fn check_declared_dome<D: Dome>(&self, table: &str, association: &str, role: &str) {
        let declared = DomeType::of::<D>();
        if let Some(registered) = self.entries.get(&declared.entity)
            && registered.dome_type.dome != declared.dome
        {
            panic!(
                "{table}: association {association}: {role} type {} differs from the registered Dome type {}",
                declared.name, registered.dome_type.name
            );
        }
    }

    /// Sets an extension of entity `E` after registration, replacing one of the same type. Panics
    /// if `E` is unregistered.
    ///
    /// Lets the app attach data that `extension` reads where only the name is known.
    pub fn set_extension<E: EntityTrait, T: Any + Send + Sync>(&mut self, value: T) {
        let entry = self.entries.get_mut(&TypeId::of::<E>()).unwrap_or_else(|| {
            panic!(
                "{} is not registered",
                <E as Default>::default().table_name()
            )
        });
        entry.meta.set_extension(value);
    }

    /// Returns the extension of type `T` of the entity with this table name, or `None`.
    pub fn extension<T: Any + Send + Sync>(&self, name: &str) -> Option<&T> {
        self.meta(name)?.extension::<T>()
    }

    pub(crate) fn meta_of_entity(&self, entity: TypeId) -> Option<&EntityMeta> {
        self.entries.get(&entity).map(|e| &e.meta)
    }

    /// Returns whether `E` is registered.
    pub fn contains<E: EntityTrait>(&self) -> bool {
        self.entries.contains_key(&TypeId::of::<E>())
    }

    /// Returns the registered name (Dome name) of `E`, or `None`.
    pub fn name_of<E: EntityTrait>(&self) -> Option<&str> {
        self.meta_of::<E>().map(|m| m.name.as_str())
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

    pub(crate) fn typed_decl<D: Dome>(&self, name: &str) -> Option<Arc<dyn TypedDecl<D>>> {
        let relation = self
            .meta_of::<D::Entity>()?
            .relations
            .iter()
            .find(|a| a.name() == name)?;
        typed_decl_of::<D>(relation.as_ref())
    }

    /// Returns the virtual fields of `E` in registration order; empty if unregistered.
    pub(crate) fn virtual_values<E: EntityTrait>(&self) -> &[TypedVirtual<E>] {
        self.entries
            .get(&TypeId::of::<E>())
            .and_then(|e| e.virtual_values.downcast_ref::<Vec<TypedVirtual<E>>>())
            .map_or(&[], Vec::as_slice)
    }

    pub(crate) fn dynamic_defaults<E: EntityTrait>(
        &self,
    ) -> Vec<(&'static str, Arc<dyn DynamicDefault>)> {
        self.entries
            .get(&TypeId::of::<E>())
            .map(|e| e.dynamic_defaults.clone())
            .unwrap_or_default()
    }
}

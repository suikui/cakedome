//! Registration of entities and the Repo (config, Policy, validation) that serves each.
//! `EntityMeta` holds the static information, read-only after startup; `RepoConfig` writes it
//! during `Repo::initialize` with typed columns and associations, so mistakes fail to compile.

mod config;
mod entity_meta;
mod string_keys;

use crate::messages::Messages;
pub use config::{FieldConfig, RepoConfig};
pub use entity_meta::EntityMeta;
pub(crate) use string_keys::StringKeys;
pub use string_keys::{KeyColumnProblem, VerifyKeysError};

use crate::repo::GuardedRepo;
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::{Arc, OnceLock};

use sea_orm::{DatabaseConnection, EntityName, EntityTrait, PrimaryKeyTrait};

use crate::association::Association;
use crate::context::Connection;
use crate::defaults::DynamicDefault;
use crate::key::{Key, KeyKind, RowKey};
use crate::meta::{FieldKind, FieldMeta, TableRules, TableSpec, spec_for};
use crate::observer::ChangeObserver;
use crate::repo::{Repo, TypedDecl, typed_decl_of};

/// The Repo type used by a typed declaration, compared by `verify` with the registered Repo type.
#[derive(Clone, Copy)]
pub(crate) struct RepoType {
    entity: TypeId,
    repo: TypeId,
    name: &'static str,
}

impl RepoType {
    pub(crate) fn of<R: GuardedRepo>() -> Self {
        Self {
            entity: TypeId::of::<R::Entity>(),
            repo: TypeId::of::<R>(),
            name: std::any::type_name::<R>(),
        }
    }
}

/// The registration of one entity; the Repo is held type-erased.
struct Entry {
    meta: EntityMeta,
    /// An `Arc<R>` boxed as `dyn Any`.
    repo: Box<dyn Any + Send + Sync>,
    dynamic_defaults: Vec<(&'static str, Arc<dyn DynamicDefault>)>,
    /// Groups added by `RepoConfig::unique`, kept when `table_spec` overrides the spec.
    own_uniques: Vec<Vec<&'static str>>,
    /// Groups added by `RepoConfig::warn_duplicate`, kept when `table_spec` overrides the spec.
    own_warn_duplicates: Vec<Vec<&'static str>>,
    /// The registered Repo type, compared by `verify` with the types of typed declarations.
    repo_type: RepoType,
    skipped_observers: Vec<&'static str>,
    /// The DB table of the entity; the Repo name may differ.
    schema_name: Option<String>,
    table_name: &'static str,
}

/// The registry: entity type to registration. Built at startup, then read-only (shared by `Arc`
/// through `Context`).
pub struct Registry {
    rules: Arc<dyn TableRules>,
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
    /// Creates a registry from the table rules and two label dictionaries; pass `&[]` for none.
    ///
    /// `entity_labels` maps Repo names to entity labels (precedence: `Repo::initialize`'s `label`,
    /// this dictionary, the Repo name). `labels` maps column names to field labels (precedence:
    /// explicit in `Repo::initialize`, this dictionary, the column name), also for foreign key
    /// columns.
    ///
    /// ```text
    /// let mut registry = Registry::new(AppTableRules, ENTITY_LABELS, BASE_LABELS);
    /// registry.add(customers::CustomersRepo);
    /// registry.verify();
    /// ```
    pub fn new(
        rules: impl TableRules + 'static,
        entity_labels: &[(&str, &str)],
        labels: &[(&str, &str)],
    ) -> Self {
        let to_map = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<HashMap<String, String>>()
        };
        Registry {
            rules: Arc::new(rules),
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

    /// Returns the `TableSpec` of `E`: the registered one (with `table_spec` overrides), else built
    /// from the rules. Panics if the rules return `Err` (`table: reason`).
    pub fn spec_of<E: EntityTrait>(&self) -> TableSpec {
        if let Some(e) = self.entries.get(&TypeId::of::<E>()) {
            return e.meta.spec.clone();
        }
        spec_for::<E>(&*self.rules)
            .unwrap_or_else(|reason| panic!("{}: {reason}", E::default().table_name()))
    }

    /// Registers a Repo and returns its `RepoConfig` after applying `R::initialize` once.
    ///
    /// The returned config can be chained further (for example in tests that need a different
    /// setup). Panics if the entity or the Repo name is registered twice, the rules return `Err`,
    /// the spec is invalid, a column type is unsupported or `auto_increment` is set on a
    /// non-integer key.
    ///
    /// ```text
    /// registry.add(OrdersRepo);
    /// registry.add(CustomersRepo { credit_cap: config.credit_cap });
    /// registry.add(DefaultRepo::<master_colors::Entity>::new());
    /// ```
    pub fn add<R: GuardedRepo>(&mut self, repo: R) -> RepoConfig<'_, R::Entity> {
        self.string_keys = OnceLock::new();
        let name = <R as Repo>::repo_name().to_string();
        if self.entries.values().any(|e| e.meta.name == name)
            && !self.entries.contains_key(&TypeId::of::<R::Entity>())
        {
            panic!("a Repo with the same name is registered twice: {name}");
        }
        let repo = Arc::new(repo);
        let key = <Key<R> as RowKey>::KIND;
        if key != KeyKind::BigInteger
            && <<R::Entity as EntityTrait>::PrimaryKey as PrimaryKeyTrait>::auto_increment()
        {
            panic!(
                "{}: the primary key is {} but auto_increment is set (auto_increment is only for big_integer)",
                <R::Entity as Default>::default().table_name(),
                key.as_str()
            );
        }
        let mut meta = EntityMeta::new::<R::Entity>(
            &name,
            key,
            &*self.rules,
            &self.base_entity_labels,
            &self.base_labels,
        );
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
        // column before the DB's primary key conflict (409). Kept in `own_uniques` across
        // `table_spec`.
        let mut own_uniques = Vec::new();
        if key == KeyKind::String
            && let Some(primary) = meta.fields.iter().find(|f| f.primary_key).map(|f| f.name)
        {
            meta.spec.uniques.push(vec![primary]);
            own_uniques.push(vec![primary]);
        }
        let table = <R::Entity as Default>::default();
        let entry = Entry {
            meta,
            repo: Box::new(repo.clone()),
            dynamic_defaults: Vec::new(),
            own_uniques,
            own_warn_duplicates: Vec::new(),
            repo_type: RepoType::of::<R>(),
            skipped_observers: Vec::new(),
            schema_name: table.schema_name().map(str::to_string),
            table_name: table.table_name(),
        };
        if self
            .entries
            .insert(TypeId::of::<R::Entity>(), entry)
            .is_some()
        {
            panic!("an Entity is registered twice: {name}");
        }
        self.order.push(TypeId::of::<R::Entity>());
        R::initialize(RepoConfig {
            registry: self,
            _entity: PhantomData,
        })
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

    /// Returns the static information of the entity with this Repo name, or `None`.
    pub fn meta(&self, name: &str) -> Option<&EntityMeta> {
        self.entries
            .values()
            .map(|e| &e.meta)
            .find(|m| m.name == name)
    }

    /// Returns the static information of every entity, in registration order.
    pub fn metas_in_order(&self) -> impl Iterator<Item = &EntityMeta> {
        self.order
            .iter()
            .filter_map(|id| self.entries.get(id).map(|e| &e.meta))
    }

    /// Returns the static information of every entity on this physical table (the schema name is
    /// not compared), in registration order. One table can be served by several Repos; use `meta`
    /// to look one up by its Repo name.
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

    /// Returns direct associations in registration order, or `None` for an unknown Repo name.
    /// Registry lookups describe declarations. They do not check the caller's permissions.
    pub fn associations(&self, source: &str) -> Option<&[Arc<dyn Association>]> {
        self.meta(source).map(|m| m.relations.as_slice())
    }

    /// Looks up a declaration by the source Repo name and the association name.
    pub fn association(&self, source: &str, name: &str) -> Option<&dyn Association> {
        self.associations(source)?
            .iter()
            .find(|a| a.name() == name)
            .map(Arc::as_ref)
    }

    /// Iterates over all direct declarations from one Repo name to another, in registration order.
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

    /// Iterates over the sources and declarations targeting this Repo name, in Repo and
    /// association registration order. Includes self-references and never infers inverse links.
    pub fn incoming_associations(
        &self,
        target: &str,
    ) -> impl Iterator<Item = (&EntityMeta, &dyn Association)> {
        self.metas_in_order()
            .flat_map(|source| source.relations.iter().map(move |a| (source, a.as_ref())))
            .filter(move |(_, a)| a.target() == target)
    }

    /// Returns the `default_contain` of `E`, or `None` if unregistered.
    pub fn default_contain_of<E: EntityTrait>(&self) -> Option<&[&'static str]> {
        self.meta_of::<E>().map(|m| m.default_contain.as_slice())
    }

    /// Returns the display field column of `E`, or `None` if unregistered.
    pub fn display_field_of<E: EntityTrait>(&self) -> Option<&'static str> {
        self.meta_of::<E>().map(|m| m.display_field)
    }

    /// Checks the whole registration, to be called once after every entity is added; panics on a
    /// mistake.
    ///
    /// It checks that the columns of each final `TableSpec` (managed columns, defaults, `uniques`
    /// and `warn_duplicates`) exist and that no constraint group is empty, that association targets
    /// are registered (with the table name in the message), that hasMany children have the foreign
    /// key column, the second and later levels of `default_contain`, dynamic defaults
    /// (`DynamicDefault::verify`), `skip_observer` names, and that the
    /// Repo types of typed declarations (including those added with `RepoConfig::add_association`)
    /// match the registered Repo types.
    ///
    /// It does not use the DB. With string keys, call `verify_keys` on the connection as well.
    pub fn verify(&self) {
        for full in self.entries.values() {
            let entry = &full.meta;
            entry.verify_spec();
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
            for path in &entry.default_contain {
                let mut current = entry;
                for (index, segment) in path.split('.').enumerate() {
                    let Some(relation) = current.relations.iter().find(|r| r.name() == segment)
                    else {
                        panic!(
                            "{}: default_contain {path}: {segment} is not registered on {}",
                            entry.name, current.name
                        );
                    };
                    if index + 1 == path.split('.').count() {
                        break;
                    }
                    let Some(next) = self.meta(relation.target()) else {
                        break;
                    };
                    current = next;
                }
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

    /// Panics if the Repo type `R` declared by an association differs from the one registered for
    /// its Entity. An unregistered Entity is not checked.
    pub(crate) fn check_declared_repo<R: GuardedRepo>(
        &self,
        table: &str,
        association: &str,
        role: &str,
    ) {
        let declared = RepoType::of::<R>();
        if let Some(registered) = self.entries.get(&declared.entity)
            && registered.repo_type.repo != declared.repo
        {
            panic!(
                "{table}: association {association}: {role} type {} differs from the registered Repo type {}",
                declared.name, registered.repo_type.name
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

    /// Returns the registered name (Repo name) of `E`, or `None`.
    pub fn name_of<E: EntityTrait>(&self) -> Option<&str> {
        self.meta_of::<E>().map(|m| m.name.as_str())
    }

    /// Returns the registered Repo `R` as the type it was added with (so its startup settings can
    /// be read), or `None` if `R::Entity` is unregistered or registered with another Repo type.
    ///
    /// `RepoHandle` turns `None` into `NotRegistered`.
    pub fn repo<R: GuardedRepo>(&self) -> Option<Arc<R>> {
        let e = self.entries.get(&TypeId::of::<R::Entity>())?;
        e.repo.downcast_ref::<Arc<R>>().cloned()
    }

    pub(crate) fn typed_decl<R: GuardedRepo>(&self, name: &str) -> Option<Arc<dyn TypedDecl<R>>> {
        let relation = self
            .meta_of::<R::Entity>()?
            .relations
            .iter()
            .find(|a| a.name() == name)?;
        typed_decl_of::<R>(relation.as_ref())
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

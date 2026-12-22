//! `Dome`, the trait that bundles an Entity's configuration, permissions, validation and hooks,
//! and `DomeConfig`, which `Dome::initialize` uses to configure the Entity.

mod config;
mod virtual_field;

pub use config::{DomeConfig, FieldConfig};
pub(crate) use virtual_field::TypedVirtual;
pub use virtual_field::{VirtualField, VirtualFieldConfig, VirtualFn, VirtualFuture, VirtualType};

use std::marker::PhantomData;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{Condition, EntityName, EntityTrait};

use crate::context::Context;
use crate::key::{Key, RowKey};
use crate::marshal::{FieldErrors, WriteMode};
use crate::policy::{Action, ColumnAccess, entity_permission};
use crate::repo::{FindOptions, FindQuery, RepoEntity, RepoError};
use crate::schema::SchemaRefs;
use crate::validate::{ValidationInput, Warning};

/// Per-Entity configuration, permissions, validation and hooks.
///
/// Every method has a default, so a Dome that needs nothing else names only its Entity. Register
/// the Dome with `Registry::add`. Values that exist only at startup go in the Dome's fields.
///
/// `get`, `find`, `save` and `delete` are methods of the `Repo` returned by `ctx.repo::<D>()`
/// and cannot be overridden, so the permissions cannot be bypassed; use `can`, `row_access`,
/// `column_access`, `validate` and the hooks instead.
///
/// System work, such as batches and seeds, runs in a Context made with `BasicIdentity::system()`
/// and goes through the same methods. Its Identity answers true to every `ctx.identity().can(..)`
/// and to `is_system()`, and its `user_id()` is `None`, but this Dome's own `can`, `row_access`,
/// `column_access`, `validate` and hooks still apply to it. Anonymous and the system both have no
/// `user_id()`, so decisions on `user_id()` must handle `None`; check `is_system()` to treat the
/// system apart.
///
/// Within one `Context` (and the transactions begun from it), `can`, `row_access` and
/// `column_access` are called once per Dome type and argument and the result is reused, even if
/// the permission table changes in between. A result found inside a transaction or savepoint is
/// dropped when that is rolled back. The save and delete hooks run for every row.
///
/// The hooks are `before_find`, `before_save`, `after_save`, `before_delete` and `after_delete`.
/// A save checks `can`, reads the current row on update and checks the caller's columns, then
/// runs `before_save`, `validate`, `warnings`, the write and `after_save`. A delete checks `can`
/// and reads the row, then runs `before_delete`, the reference check, the delete and
/// `after_delete`.
///
/// The permission methods and hooks are async, so an impl that overrides one needs
/// `#[async_trait]` (`sea_orm::prelude::async_trait`).
///
/// ```ignore
/// impl Dome for CountriesDome {
///     type Entity = countries::Entity;
/// }
///
/// #[async_trait]
/// impl Dome for OrdersDome {
///     type Entity = orders::Entity;
///
///     async fn row_access(&self, ctx: &Context, action: Action) -> Result<Condition, RepoError> {
///         Ok(Condition::all().add(orders::Column::IsPublic.eq(true)))
///     }
///
///     async fn after_save(&self, ctx: &Context, model: &orders::Model, mode: WriteMode,
///                         before: Option<&orders::Model>) -> Result<(), RepoError> {
///         Ok(())
///     }
/// }
/// ```
#[async_trait]
pub trait Dome: Send + Sync + 'static {
    type Entity: RepoEntity;

    /// Returns the name used by the Registry, schema, permission strings and association targets.
    /// Defaults to the table name, which SQL uses on its own.
    fn dome_name() -> &'static str
    where
        Self: Sized,
    {
        <Self::Entity as Default>::default().table_name()
    }

    /// Configures labels, defaults and associations. Called once, at `Registry::add`.
    fn initialize(t: DomeConfig<'_, Self::Entity>) -> DomeConfig<'_, Self::Entity>
    where
        Self: Sized,
    {
        t
    }

    /// Returns the association paths that `get_detail`, `find().contain_default()` and a schema
    /// without `contain` use, chosen per request (for example from a `Context` extension). Empty by
    /// default.
    ///
    /// A path is dot-separated (`"items.product"`) and may have any number of levels. Each time the
    /// paths are used, every level is checked against the registered associations: an empty or
    /// unregistered name is a `Db` error. The levels from the first one the caller cannot use are
    /// left out.
    ///
    /// ```text
    /// fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
    ///     vec!["customer", "items.product"]
    /// }
    /// ```
    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        Vec::new()
    }

    /// Returns the belongsTo each schema foreign key refers to (`FieldSchema::reference`), chosen
    /// per request. Chooses none by default.
    ///
    /// A chosen association must be the one registered under its name on the same foreign key;
    /// otherwise building the schema is a `Db` error. A foreign key that is not chosen refers to its
    /// belongsTo when exactly one is registered on it, and gets no `reference` when there are none
    /// or several. An association with a `binding_key`, or one the caller cannot use, gives no
    /// `reference`, without falling back to another one. Choosing a `reference` contains nothing.
    ///
    /// ```text
    /// fn schema_refs(&self, ctx: &Context) -> SchemaRefs<Self> {
    ///     SchemaRefs::new().reference(Self::customer_for(ctx))
    /// }
    /// ```
    fn schema_refs(&self, _ctx: &Context) -> SchemaRefs<Self>
    where
        Self: Sized,
    {
        SchemaRefs::new()
    }

    /// Returns whether the action is allowed; the default checks `entity.<name>.<action>`.
    ///
    /// Called first by every `Repo` operation. When false, no DB read happens and the result
    /// is `Forbidden` (403) for a logged-in identity or `Unauthenticated` (401) otherwise.
    /// Overriding replaces the default; call it yourself for actions that should keep it.
    /// Row-dependent checks belong in `row_access`, `before_save` or `before_delete`.
    ///
    /// ```text
    /// Ok(match action {
    ///     Action::Delete => false,
    ///     _ => ctx.identity().can(&entity_permission::<CustomersDome>(action)),
    /// })
    /// ```
    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError>
    where
        Self: Sized,
    {
        Ok(ctx.identity().can(&entity_permission::<Self>(action)))
    }

    /// Returns the condition for visible and touchable rows; the default is no restriction.
    ///
    /// `Repo` adds it to the WHERE clause. Rows outside it are left out of lists and counts
    /// and `get` returns `NotFound` (404). `View` covers find and get; `Edit` and `Delete` apply
    /// when the current row is fetched before the write; `Add` is not used, as the row is not in
    /// the DB yet (refuse an add in `before_save`). This is the only place to restrict visible
    /// rows, so lists, counts and gets share one SQL condition.
    ///
    /// With an anonymous identity, `user_id` is `None`, so a condition like `owner_id = NULL`
    /// matches nothing.
    ///
    /// ```text
    /// Ok(match action {
    ///     Action::View => Condition::all(),
    ///     _ => Condition::all().add(Column::OwnerId.eq(owner_id)),
    /// })
    /// ```
    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all())
    }

    /// Returns the readable and writable columns and the per-row hiding conditions; the default
    /// allows everything (`ColumnAccess::all()`).
    ///
    /// `read_where` conditions apply to output, display names, search and the `q` of choices, not
    /// to sorting (`unsortable`). Output reads the ids matching the condition once and omits the
    /// column in other rows; `id` and `modified` are always shown. Typed Models cannot hide
    /// columns, so this takes effect in JSON output and search.
    ///
    /// An association is usable when the target's `can(View)` (and the join table's, for
    /// many-to-many) is true and, for belongsTo, the foreign key column is readable here.
    async fn column_access(&self, _ctx: &Context) -> Result<ColumnAccess<Self::Entity>, RepoError> {
        Ok(ColumnAccess::all())
    }

    /// Adds conditions and ordering before rows are read. Does nothing by default.
    ///
    /// Called by `Find::all`, `count` and `subquery`, `Repo::get`, and before the current row
    /// is read for an update, touch or delete (`query.action()` is `Edit` or `Delete`). Conditions
    /// are ANDed and cannot remove `row_access`, soft delete or caller conditions; ordering is
    /// appended after the caller's and used by `all` only. It cannot change columns or joins.
    ///
    /// `primary` is false when the ORM itself reads an association target (contain, filters across
    /// associations, belongsTo checks, the current children and join rows of an association
    /// operation, RefBy defaults). `options` are the values passed with `Repo::option` or
    /// `Find::option`.
    ///
    /// Not applied to unique checks, duplicate Warnings, the reads that make sure an association
    /// operation sees every row of the parent, the reference check before a delete, or
    /// `read_where`.
    /// Reading another Entity through `ctx.repo` is allowed; reading the same one fails with
    /// `BeforeFindReentered`. It runs once per query, so keep it cheap.
    async fn before_find(
        &self,
        _ctx: &Context,
        _query: &mut FindQuery<Self::Entity>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        Ok(())
    }

    /// Second-stage input validation (business rules). Does nothing by default.
    ///
    /// Called by every save that writes, after `before_save`, so `input.after` holds the values
    /// the hook set. belongsTo references, unique groups and string keys are checked at the same
    /// time. Add field errors with `errors.add(field, code, message)`; any error makes the save
    /// fail with `RepoError::Validation`, together with the errors of those checks, and nothing is
    /// written. Not called by an update that writes no column.
    ///
    /// The belongsTo check only makes sure that the target exists and that the caller may view
    /// it; no association `finder` applies to a save. A rule on which targets a row may point at,
    /// for every way it is saved, belongs here.
    fn validate(&self, _input: &ValidationInput<'_, Self::Entity>, _errors: &mut FieldErrors) {}

    /// Returns Warnings: things that can be saved but a person should confirm. Empty by default.
    ///
    /// Called only by layers that save from request data (`save_patch`), after `before_save` and
    /// the validation, with the values that passed it, and after the duplicate Warnings of
    /// `warn_duplicate`. An update that writes no column checks none. Rules that must hold belong
    /// in `validate`.
    async fn warnings(
        &self,
        _ctx: &Context,
        _input: &ValidationInput<'_, Self::Entity>,
    ) -> Result<Vec<Warning>, RepoError> {
        Ok(Vec::new())
    }

    /// Returns the primary key of a new row. Defaults to the type's default: `None` for `i64`
    /// (AUTO_INCREMENT), a v7 UUID for `Uuid`, `None` for `String` (the caller must supply it;
    /// otherwise the save fails with `required`).
    fn new_key(&self) -> Option<Key<Self>>
    where
        Self: Sized,
    {
        <Key<Self> as RowKey>::generate()
    }

    /// Runs before a save is validated. Does nothing by default.
    ///
    /// Called after `can`, the read of the current row on update, the check of the columns the
    /// caller writes and the condition of `save_if`. Not called by an update that writes no
    /// column.
    ///
    /// It may change `am`, for example to fill in columns from the Identity. The values it sets are
    /// validated with the caller's (`validate`, belongsTo references, unique groups, string keys),
    /// but `column_access` is not applied to them, so it can write read-only columns. It cannot
    /// change the primary key of an update or write the soft delete flag: each fails with
    /// `ManagedColumn` before anything is written. A `created` or `modified` it sets is saved
    /// instead of the current time.
    ///
    /// It may change the keys an association operation set on a child or join row (the foreign
    /// key to the parent, or the target's key), or leave them `NotSet`. They are validated like
    /// the other values and not set back; whether the row may move is for the app to decide.
    ///
    /// `Err` aborts the save; return `RepoError::Forbidden` to refuse a row the caller may not add
    /// or edit. A save retried after validation errors or Warnings calls it again, so leave
    /// notifications outside the DB to the caller. Writes join the surrounding transaction.
    ///
    /// `before` is the row before the save (`None` on insert), without a re-read.
    async fn before_save(
        &self,
        _ctx: &Context,
        _am: &mut <Self::Entity as EntityTrait>::ActiveModel,
        _mode: WriteMode,
        _before: Option<&<Self::Entity as EntityTrait>::Model>,
    ) -> Result<(), RepoError> {
        Ok(())
    }

    /// Runs after a successful save, before the Registry observers. Does nothing by default.
    ///
    /// Called after `before_save`, the validation and the write; not called when no column is
    /// written. An association operation calls it for each child or join row it writes, never for
    /// the parent of a hasMany, hasOne or many-to-many; belongsTo `select` and `clear` call it for
    /// the row that holds the foreign key.
    ///
    /// `model` is the row after the write. `before` is the row before the save (`None` on insert).
    /// `Err` is returned to the caller and undoes the save, with the whole association operation or
    /// transaction it is part of (see `Context::begin`).
    ///
    /// The hook always runs in a transaction, so ignoring the error of a statement or a write does
    /// not let the save succeed. To go on after one, run it in a savepoint from `Context::begin`.
    async fn after_save(
        &self,
        _ctx: &Context,
        _model: &<Self::Entity as EntityTrait>::Model,
        _mode: WriteMode,
        _before: Option<&<Self::Entity as EntityTrait>::Model>,
    ) -> Result<(), RepoError> {
        Ok(())
    }

    /// Runs just before a delete (soft or hard), after the row is read under `can(Delete)`,
    /// `row_access(Delete)` and `before_find`, and before the references to it are checked
    /// (`Restricted`). Does nothing by default.
    ///
    /// `model` is the row read before the delete. `Err` aborts the delete; return
    /// `RepoError::Forbidden` to refuse a row the caller may not delete.
    async fn before_delete(
        &self,
        _ctx: &Context,
        _model: &<Self::Entity as EntityTrait>::Model,
    ) -> Result<(), RepoError> {
        Ok(())
    }

    /// Runs right after a delete, before the Registry observers. Does nothing by default.
    ///
    /// `model` is the row read before the delete (also for soft delete). `Err` is returned to the
    /// caller and undoes the delete, with the whole association operation or transaction it is
    /// part of.
    async fn after_delete(
        &self,
        _ctx: &Context,
        _model: &<Self::Entity as EntityTrait>::Model,
    ) -> Result<(), RepoError> {
        Ok(())
    }
}

/// A Dome with default configuration and permissions, for tests and Entities that need no setup.
pub struct DefaultDome<E>(PhantomData<fn() -> E>);

impl<E> DefaultDome<E> {
    pub fn new() -> Self {
        Self(PhantomData)
    }
}

impl<E> Default for DefaultDome<E> {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl<E: RepoEntity> Dome for DefaultDome<E> {
    type Entity = E;
}

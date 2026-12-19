//! `Repo`, the trait that bundles an Entity's configuration, permissions and validation, and
//! `RepoHandle`, which applies the permissions to reads and writes.
//!
//! Supported Entities have a single-column primary key of type `i64`, `Uuid` or `String`. With
//! string keys, the connection must be one that `Registry::verify_keys` returned.

mod aggregate;
mod before_find;
mod chunks;
mod contain;
pub(crate) mod contain_by_name;
mod find;
mod find_with;
mod guard;
mod handle;
mod loaded;
mod relations;

pub use before_find::{FindOptions, FindQuery};
pub use chunks::Chunks;
pub use contain::{Containable, MAX_CONTAIN_DEPTH, MAX_CONTAIN_PATHS, With};
pub use contain_by_name::typed_contain;
pub(crate) use contain_by_name::{NameTree, load_related};
pub(crate) use contain_by_name::{TypedDecl, typed_decl_of};
pub use find::Find;
pub(crate) use find::shared_lock;
pub use find_with::FindWith;
pub use handle::RepoHandle;
pub(crate) use loaded::JoinJson;
pub use loaded::{Is, Loaded, NotLoaded, Related};
pub use relations::{BelongsToHandle, HasManyHandle, HasOneHandle, ManyToManyHandle};

use std::marker::PhantomData;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{Condition, DbErr, EntityName, EntityTrait, IntoActiveModel, PrimaryKeyTrait};

use crate::context::Context;
use crate::key::{Key, RowKey};
use crate::marshal::{FieldErrors, WriteMode};
use crate::policy::{Action, ColumnAccess, entity_permission};
use crate::registry::RepoConfig;
use crate::validate::{ValidationInput, Warning};

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RepoError {
    #[error("not authenticated")]
    Unauthenticated,
    #[error("forbidden")]
    Forbidden,
    #[error("not found")]
    NotFound,
    #[error("entity is not registered: {0}")]
    NotRegistered(String),
    #[error("column is managed by the repo and cannot be set: {0}")]
    ManagedColumn(String),
    #[error("entity cannot be deleted (deactivate it instead)")]
    NotDeletable,
    /// A row of the association still refers to the row to delete (`delete`, `purge`). Holds the
    /// association name.
    #[error("rows of association {0} still reference this row")]
    Restricted(String),
    /// Second-stage input validation (`Repo::validate`) failed.
    #[error("invalid input")]
    Validation(FieldErrors),
    /// There are Warnings the caller has not accepted.
    #[error("there are warnings to accept")]
    Warnings(Vec<Warning>),
    /// The row does not meet the condition of `save_if`.
    #[error("conflict with another update")]
    Conflict,
    /// A unique constraint was violated, e.g. by a concurrent insert.
    #[error("value is already in use")]
    Duplicate,
    #[error(transparent)]
    Db(DbErr),
    /// The registry has string keys, and the connection was not checked by its `verify_keys`.
    #[error(
        "the registry has string keys, so pass the connection returned by its Registry::verify_keys to Context::new"
    )]
    UnverifiedKeys,
    /// `before_find` read the same Entity again.
    #[error("before_find read the same entity again: {0}")]
    BeforeFindReentered(String),
}

impl From<DbErr> for RepoError {
    fn from(e: DbErr) -> Self {
        if matches!(
            e.sql_err(),
            Some(sea_orm::SqlErr::UniqueConstraintViolation(_))
        ) {
            RepoError::Duplicate
        } else {
            RepoError::Db(e)
        }
    }
}

/// An Entity a Repo can handle: a single-column primary key of type `RowKey`, and a Model and
/// ActiveModel that are `Send + Sync`.
pub trait RepoEntity:
    EntityTrait<
        PrimaryKey: PrimaryKeyTrait<ValueType: RowKey>,
        Model: Send + Sync + IntoActiveModel<<Self as EntityTrait>::ActiveModel>,
        ActiveModel: Send + Sync,
    >
{
}

impl<E> RepoEntity for E
where
    E: EntityTrait,
    E::PrimaryKey: PrimaryKeyTrait<ValueType: RowKey>,
    E::Model: Send + Sync + IntoActiveModel<E::ActiveModel>,
    E::ActiveModel: Send + Sync,
{
}

type ModelOf<E> = <E as EntityTrait>::Model;
type ActiveModelOf<E> = <E as EntityTrait>::ActiveModel;
type ColumnOf<E> = <E as EntityTrait>::Column;

/// Per-Entity configuration, permissions, validation and hooks.
///
/// Every method has a default, so a Repo that needs nothing else names only its Entity. Register
/// the Repo with `Registry::add`. Values that exist only at startup go in the Repo's fields.
///
/// `get`, `find`, `save` and `delete` are methods of the `RepoHandle` returned by `ctx.repo::<R>()`
/// and cannot be overridden, so the permissions cannot be bypassed; use `can`, `row_access`,
/// `column_access`, `validate` and the hooks instead.
///
/// System work, such as batches and seeds, runs in a Context made with `BasicIdentity::system()`
/// and goes through the same methods. Its Identity answers true to every `ctx.identity().can(..)`
/// and to `is_system()`, and its `user_id()` is `None`, but this Repo's own `can`, `row_access`,
/// `column_access`, `validate` and hooks still apply to it. Anonymous and the system both have no
/// `user_id()`, so decisions on `user_id()` must handle `None`; check `is_system()` to treat the
/// system apart.
///
/// Within one `Context` (and the transactions begun from it), `can`, `row_access` and
/// `column_access` are called once per Repo type and argument and the result is reused, even if
/// the permission table changes in between. The save and delete hooks run for every row.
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
/// impl Repo for CountriesRepo {
///     type Entity = countries::Entity;
/// }
///
/// #[async_trait]
/// impl Repo for OrdersRepo {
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
pub trait Repo: Send + Sync + 'static {
    type Entity: RepoEntity;

    /// Returns the name used by the Registry, schema, permission strings and association targets.
    /// Defaults to the table name, which SQL uses on its own.
    fn repo_name() -> &'static str
    where
        Self: Sized,
    {
        <Self::Entity as Default>::default().table_name()
    }

    /// Configures labels, defaults and associations. Called once, at `Registry::add`.
    fn initialize(t: RepoConfig<'_, Self::Entity>) -> RepoConfig<'_, Self::Entity>
    where
        Self: Sized,
    {
        t
    }

    /// Returns whether the action is allowed; the default checks `entity.<name>.<action>`.
    ///
    /// Called first by every `RepoHandle` operation. When false, no DB read happens and the result
    /// is `Forbidden` (403) for a logged-in identity or `Unauthenticated` (401) otherwise.
    /// Overriding replaces the default; call it yourself for actions that should keep it.
    /// Row-dependent checks belong in `row_access`, `before_save` or `before_delete`.
    ///
    /// ```text
    /// Ok(match action {
    ///     Action::Delete => false,
    ///     _ => ctx.identity().can(&entity_permission::<CustomersRepo>(action)),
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
    /// `RepoHandle` adds it to the WHERE clause. Rows outside it are left out of lists and counts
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
    /// Called by `Find::all`, `count` and `subquery`, `RepoHandle::get`, and before the current row
    /// is read for an update, touch or delete (`query.action()` is `Edit` or `Delete`). Conditions
    /// are ANDed and cannot remove `row_access`, soft delete or caller conditions; ordering is
    /// appended after the caller's and used by `all` only. It cannot change columns or joins.
    ///
    /// `primary` is false when the ORM itself reads an association target (contain, filters across
    /// associations, belongsTo checks, the current children and join rows of an association
    /// operation, RefBy defaults). `options` are the values passed with `RepoHandle::option` or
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
    /// change the primary key of an update, write a managed column (`created`, `modified`, the
    /// soft delete flag), or change the keys an association operation set on a child or join row
    /// (the foreign key to the parent, or the target's key): each fails with `ManagedColumn`
    /// before anything is written.
    ///
    /// `Err` aborts the save; return `RepoError::Forbidden` to refuse a row the caller may not add
    /// or edit. A save retried after validation errors or Warnings calls it again, so leave
    /// notifications outside the DB to the caller. Writes join the surrounding transaction.
    ///
    /// `before` is the row before the save (`None` on insert), without a re-read.
    async fn before_save(
        &self,
        _ctx: &Context,
        _am: &mut ActiveModelOf<Self::Entity>,
        _mode: WriteMode,
        _before: Option<&ModelOf<Self::Entity>>,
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
    /// `Err` is returned to the caller and rolls back the save's transaction (a savepoint inside
    /// one), so nothing is left; inside an association operation it rolls back the whole
    /// operation.
    ///
    /// The hook always runs in a transaction, so see `Context::conn` before ignoring the error of a
    /// statement.
    async fn after_save(
        &self,
        _ctx: &Context,
        _model: &ModelOf<Self::Entity>,
        _mode: WriteMode,
        _before: Option<&ModelOf<Self::Entity>>,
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
        _model: &ModelOf<Self::Entity>,
    ) -> Result<(), RepoError> {
        Ok(())
    }

    /// Runs right after a delete, before the Registry observers. Does nothing by default.
    ///
    /// `model` is the row read before the delete (also for soft delete). `Err` is returned to the
    /// caller and rolls back the delete's transaction (a savepoint inside one), so nothing is
    /// left; inside an association operation it rolls back the whole operation.
    async fn after_delete(
        &self,
        _ctx: &Context,
        _model: &ModelOf<Self::Entity>,
    ) -> Result<(), RepoError> {
        Ok(())
    }
}

/// A Repo with default configuration and permissions, for tests and Entities that need no setup.
pub struct DefaultRepo<E>(PhantomData<fn() -> E>);

impl<E> DefaultRepo<E> {
    pub fn new() -> Self {
        Self(PhantomData)
    }
}

impl<E> Default for DefaultRepo<E> {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl<E: RepoEntity> Repo for DefaultRepo<E> {
    type Entity = E;
}

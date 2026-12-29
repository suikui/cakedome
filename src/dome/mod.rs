//! `Dome`, the trait that bundles an Entity's configuration, permissions, validation and hooks,
//! and `DomeConfig`, which `Dome::initialize` uses to configure the Entity.

mod config;
mod virtual_field;

pub use config::DomeConfig;
pub(crate) use virtual_field::TypedVirtual;
pub use virtual_field::{VirtualField, VirtualFieldConfig, VirtualFn, VirtualFuture, VirtualType};

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{Condition, EntityName, EntityTrait, IntoActiveModel, PrimaryKeyTrait};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::context::Context;
use crate::key::{Key, RowKey};
use crate::marshal::{FieldErrors, WriteMode};
use crate::policy::{Action, ColumnAccess};
use crate::repo::{FindOptions, FindQuery, RepoError};
use crate::validate::ValidationInput;

/// Per-Entity configuration, permissions, validation and hooks.
///
/// Every method but `can` has a default, so a Dome that needs nothing else names its Entity and
/// answers `can`. Register the Dome with `Registry::add`. Values that exist only at startup go in
/// the Dome's fields.
///
/// `get`, `find`, `insert`, `update` and `delete` are methods of the `Repo` returned by
/// `ctx.repo::<D>()` and cannot be overridden, so the permissions cannot be bypassed; use `can`,
/// `row_access`, `column_access`, `validate` and the hooks instead.
///
/// cakedome does not know the user of the request. The application adds it to the `Context` with
/// `with_extension`, and these methods read it with `ctx.extension::<AppUser>()`. Batches and seeds
/// go through the same methods; to let one do more, have your user type say so and allow it here.
///
/// Within one `Context` (and the transactions begun from it), `can`, `row_access` and
/// `column_access` are called once per Dome type and argument and the result is reused, even if
/// the permission table changes in between. Operations started at the same time on one `Context` may
/// each call them, until the first result is there. A result found inside a transaction is dropped
/// when that is rolled back. The save, delete and restore hooks run for every row.
///
/// The hooks are `before_find`, `before_save`, `after_save`, `before_delete`, `after_delete`,
/// `before_restore` and `after_restore`. Every operation first refuses mistakes in the code, such as
/// a wrong declaration (`Usage`) or a save that gives the soft delete flag of a deleted row
/// (`ManagedColumn`), before it calls a permission method or a hook. Then a save checks `can`, reads
/// the current row on update and checks the caller's columns, then runs `before_save`, `validate`,
/// the write and `after_save`. A delete checks `can` and reads the row, then runs `before_delete`,
/// the delete and `after_delete`. A restore checks `can` and reads the deleted row, then runs
/// `before_restore`, the check of the unique groups, the write and `after_restore`. An operation
/// that uses associations checks that they are usable after `can` and before it reads the row.
///
/// These methods run in the transaction that the application began for the operation, and what they
/// write is committed or rolled back with it. cakedome begins none: outside one, each statement is on
/// its own, and what was written before an `Err` stays, also what a `before_find` wrote before a
/// read that fails. Write through the `ctx` they are given, and do not begin a transaction in them: it
/// is an `Err` if the application has begun one (see `Context::begin`).
///
/// Do not change values in the `before_save` that SeaORM has on the Entity (`ActiveModelBehavior`). It
/// runs just before the write, and nothing checks what it sets: neither the validation nor the
/// permissions. Change them in the `before_save` of the Dome. The `before_delete` and `after_delete`
/// of SeaORM are never called: refuse a delete in the `before_delete` of the Dome.
///
/// The permission methods and hooks are async, so an impl needs `#[async_trait]`
/// (`sea_orm::prelude::async_trait`).
///
/// ```ignore
/// #[async_trait]
/// impl Dome for OrdersDome {
///     type Entity = orders::Entity;
///
///     async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
///         Ok(ctx.extension::<AppUser>().is_some_and(|user| user.admin || action == Action::View))
///     }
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
    type Entity: DomeEntity;

    /// Returns the name used by the Registry, schema and association targets.
    /// Defaults to the table name, which SQL uses on its own.
    fn dome_name() -> &'static str
    where
        Self: Sized,
    {
        <Self::Entity as Default>::default().table_name()
    }

    /// Configures the lifecycle, defaults and associations. Called once, at `Registry::add`.
    fn initialize(e: DomeConfig<'_, Self::Entity>) -> DomeConfig<'_, Self::Entity>
    where
        Self: Sized,
    {
        e
    }

    /// Returns the association paths that `get_detail` and `find().contain_default()` read, chosen
    /// per request (for example from a `Context` extension). Empty by default.
    ///
    /// A path is dot-separated (`"items.product"`) and may have any number of levels. Each time the
    /// paths are used, every level is checked against the registered associations: an empty or
    /// unregistered name is a `Usage` error. The levels from the first one the caller cannot use
    /// are left out.
    ///
    /// ```text
    /// fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
    ///     vec!["customer", "items.product"]
    /// }
    /// ```
    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        Vec::new()
    }

    /// Returns whether the action is allowed. It has no default, because cakedome does not know the
    /// user.
    ///
    /// The first permission method that every `Repo` operation calls, once it has refused the
    /// mistakes in the code. When false, the result is `Forbidden` and no DB read happens.
    /// Row-dependent checks belong in `row_access`, `before_save` or `before_delete`.
    ///
    /// Refusing a caller who is not logged in is up to this method. Refuse with `Ok(false)`, not
    /// `Err`: it also decides whether an association is usable, where false leaves the association
    /// out and an `Err` fails the whole read.
    ///
    /// Do not read this Dome through `ctx.repo` here: the read asks `can` again, and one that never
    /// ends fails with `Usage`, also when it goes through another Dome. Read the rows beforehand and
    /// pass them with `Context::with_extension`, or read them with `ctx.conn()`, which skips the
    /// permission checks.
    ///
    /// ```rust
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/doctest/entities.rs"));
    /// # use cakedome::prelude::*;
    /// # struct AppUser {
    /// #     admin: bool,
    /// # }
    /// # struct CustomersDome;
    /// # fn main() {}
    /// #[async_trait]
    /// impl Dome for CustomersDome {
    ///     type Entity = customers::Entity;
    ///
    ///     async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
    ///         let Some(user) = ctx.extension::<AppUser>() else {
    ///             return Ok(false); // not logged in
    ///         };
    ///         Ok(user.admin || action == Action::View)
    ///     }
    /// }
    /// ```
    ///
    /// The same Dome without it does not compile:
    ///
    /// ```compile_fail,E0046
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/doctest/entities.rs"));
    /// # use cakedome::prelude::*;
    /// # struct AppUser {
    /// #     admin: bool,
    /// # }
    /// # struct CustomersDome;
    /// # fn main() {}
    /// #[async_trait]
    /// impl Dome for CustomersDome {
    ///     type Entity = customers::Entity;
    /// }
    /// ```
    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError>;

    /// Returns the condition for visible and touchable rows; the default is no restriction.
    ///
    /// `Repo` adds it to the WHERE clause. Rows outside it are left out of lists and counts
    /// and `get` returns `NotFound` (404). `View` covers find and get; `Edit` and `Delete` apply
    /// when the current row is fetched before the write (`Delete` also before a restore); `Add` is
    /// not used, as the row is not in the DB yet (refuse an add in `before_save`). This is the only
    /// place to restrict visible rows, so lists, counts and gets share one SQL condition.
    ///
    /// The conditions of the actions are separate: with only `View` narrowed, a row missing from the
    /// lists can still be updated and deleted by its primary key. They are about the row before the
    /// change; refuse a change that moves it out of reach in `before_save`.
    ///
    /// If `can` allows callers without a user, handle them here as well.
    ///
    /// As in `can`, a read of this Dome through `ctx.repo` here that never ends fails with `Usage`:
    /// use `Context::with_extension` or `ctx.conn()`.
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

    /// Returns the readable and writable columns, the same for every row; the default allows
    /// everything (`ColumnAccess::all()`).
    ///
    /// To show a value in some rows only, `hide` the column and return the value from an `Option`
    /// virtual field. Hiding does not restrict the filters and orders of a `Find` by a typed column;
    /// `Find::filter_path` and `Find::order_by_path`, which take a name, refuse a hidden one. Typed
    /// Models cannot hide columns, so `get` and `find` return them all.
    ///
    /// An association is usable when the target's `can(View)` (and the join table's, for
    /// many-to-many) is true and, for belongsTo, the foreign key column is readable here.
    ///
    /// The foreign keys that `insert` of a hasMany or hasOne, `attach`, `sync`, `attach_with` and
    /// `sync_with` set need no permission here. With such a column `read_only`, rows are added to a
    /// parent but not moved to another one.
    ///
    /// As in `can`, a read of this Dome through `ctx.repo` here that never ends fails with `Usage`:
    /// use `Context::with_extension` or `ctx.conn()`.
    async fn column_access(&self, _ctx: &Context) -> Result<ColumnAccess<Self::Entity>, RepoError> {
        Ok(ColumnAccess::all())
    }

    /// Adds conditions and ordering before rows are read. Does nothing by default.
    ///
    /// Called by `Find::all`, `first`, `count`, `subquery` and `into_select`, by `Repo::get` and
    /// `scope`, and before the current row is read for an update or touch (`query.action()` is
    /// `Edit`) and for a delete or restore (`Delete`). Conditions are ANDed and cannot remove `row_access`, soft delete or caller
    /// conditions; ordering is appended after the caller's and used by `all` and `first` only. It
    /// cannot change columns or joins.
    ///
    /// `primary` is false when the ORM itself reads an association target (contain, filters across
    /// associations, belongsTo checks, the current children and join rows of an association
    /// operation). `options` are the values passed with `Repo::option` or `Find::option`.
    ///
    /// Not applied to unique checks or the reads that make sure an association operation sees every
    /// row of the parent.
    ///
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
    /// Called by every save that writes, after `before_save`, so `input.after` holds the values the
    /// hook set. belongsTo references and unique groups are checked at the same time. Add field
    /// errors with `errors.add(field, code, message)`, where `field` is the key of the column in
    /// the JSON of a row, as in the errors of `Repo::patch`; any error makes the save fail with
    /// `RepoError::Validation`, together with the errors of those checks, and the row is not written.
    /// Not called by an update that changes no value. In one that does, `input.after` is the whole
    /// row: a column that keeps its value is `Unchanged`. A rule that reads values with
    /// `try_as_ref` also refuses an old value that breaks it; match `Set` to check new ones only.
    ///
    /// `input.ctx` reads the database, in the transaction of the save if it is in one. An `Err` is for
    /// what is not a mistake in the input, such as a failed read: it is returned to the caller as it
    /// is, without `errors`.
    ///
    /// The belongsTo check only makes sure that the target exists and that the caller may view
    /// it; no association `finder` applies to a save. A rule on which targets a row may point at,
    /// for every way it is saved, belongs here.
    async fn validate(
        &self,
        _input: &ValidationInput<'_, Self::Entity>,
        _errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        Ok(())
    }

    /// Returns the primary key of a new row. Defaults to the type's default: `None` for the integers
    /// (AUTO_INCREMENT), a v7 UUID for `Uuid`, `None` for `String` and for a key of
    /// several columns (the caller must supply it; otherwise the save fails with `required`).
    ///
    /// Called after `before_save` if the key, or one of its columns, is still `NotSet`; the columns
    /// that are set keep their values. Validated like a key the caller sets: it is refused if the row
    /// it refers to as a foreign key cannot be chosen.
    fn new_key(&self) -> Option<Key<Self>>
    where
        Self: Sized,
    {
        <Key<Self> as RowKey>::generate()
    }

    /// Runs before a save is validated. Does nothing by default.
    ///
    /// Called after `can`, the read of the current row on update, the check of the columns the
    /// caller writes and the condition of `update_if`. Not called by an update that changes no value.
    ///
    /// On an update `am` is the whole row. A column whose value differs from `before` is `Set`, and
    /// every other one is `Unchanged` with its current value, also when the caller left it out.
    /// Read a value with `try_as_ref`, which takes both, and match `Set` only to ask whether the
    /// column changes.
    ///
    /// It may change `am`, for example to fill in columns from the user. The values it sets are
    /// validated with the caller's (`validate`, belongsTo references, unique groups), but
    /// `column_access` is not applied to them, so it can write read-only columns. It cannot change
    /// the primary key of an update, and it can set the soft delete flag only as in a row that is not
    /// deleted: anything else fails with `ManagedColumn` before the row is written. A `created` or
    /// `modified` it sets is saved instead of the current time.
    ///
    /// It may change the keys an association operation set on a child or join row (the foreign
    /// key to the parent, or the target's key), or leave them `NotSet`. They are validated like
    /// the other values and not set back; whether the row may move is for the app to decide.
    ///
    /// A key left `NotSet` in a new row gets its value from the database, such as a `DEFAULT` or that
    /// of a generated column. It is checked only if this Dome has a belongsTo on the column, right
    /// after the write: `invalid_ref` if the caller cannot view the row it refers to. If the key is also
    /// the primary key, `new_key` comes first, and a value from it is checked before the write.
    ///
    /// `Err` aborts the save; return `RepoError::Forbidden` to refuse a row the caller may not add
    /// or edit. A save retried after validation errors calls it again, so leave notifications
    /// outside the DB to the caller. What it writes to other rows stays when the save fails, unless the
    /// application rolls back its transaction.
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
    /// `Err` is returned to the caller. The row is written by then: it is undone only if the
    /// application rolls back its transaction (see `Context::begin`), and stays without one.
    ///
    /// In a transaction, a statement that fails in the hook fails the save with `Db`, even if its error
    /// is ignored. The hook can go on after a write that was refused without one, such as with
    /// `Validation` or `Forbidden`.
    async fn after_save(
        &self,
        _ctx: &Context,
        _model: &<Self::Entity as EntityTrait>::Model,
        _mode: WriteMode,
        _before: Option<&<Self::Entity as EntityTrait>::Model>,
    ) -> Result<(), RepoError> {
        Ok(())
    }

    /// Runs just before a delete (soft or hard) and a purge, after the row is read under
    /// `can(Delete)`, `row_access(Delete)` and `before_find`. Does nothing by default.
    ///
    /// `model` is the row read before the delete. `Err` aborts the delete; return
    /// `RepoError::Forbidden` to refuse a row the caller may not delete.
    ///
    /// cakedome does not check whether children or join rows are left. A foreign key constraint of
    /// the database stops a physical delete (`RepoError::Restricted`), but not a soft delete, as the
    /// row stays. To refuse a soft delete, count the children here and return `Restricted`. Count
    /// them with SeaORM on `ctx.conn()`: `ctx.repo` leaves out the rows the caller may not view. If
    /// the children are soft-deleted, filter on their flag, or the deleted ones refuse the delete too.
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
    /// caller. As with `after_save`, the delete is undone only if the application rolls back its
    /// transaction.
    async fn after_delete(
        &self,
        _ctx: &Context,
        _model: &<Self::Entity as EntityTrait>::Model,
    ) -> Result<(), RepoError> {
        Ok(())
    }

    /// Runs just before `Repo::restore` puts a soft-deleted row back, after the row is read under
    /// `can(Delete)`, `row_access(Delete)` and `before_find`. Does nothing by default.
    ///
    /// `model` is the row before the restore. `Err` aborts the restore; return
    /// `RepoError::Forbidden` to refuse a row the caller may not restore. The unique groups are
    /// checked after this, with the values of `model`.
    async fn before_restore(
        &self,
        _ctx: &Context,
        _model: &<Self::Entity as EntityTrait>::Model,
    ) -> Result<(), RepoError> {
        Ok(())
    }

    /// Runs right after a restore, before the Registry observers. Does nothing by default.
    ///
    /// `model` is the row after the restore. `Err` is returned to the caller. As with `after_save`, the
    /// restore is undone only if the application rolls back its transaction. A restore leaves the
    /// children as they are: if `before_delete` or `after_delete` changes other rows, undo that here.
    async fn after_restore(
        &self,
        _ctx: &Context,
        _model: &<Self::Entity as EntityTrait>::Model,
    ) -> Result<(), RepoError> {
        Ok(())
    }
}

/// An Entity a Dome can be written for: a primary key of one or several columns that is a
/// [`RowKey`], a Model and ActiveModel that are `Send + Sync`, and a Model with the `Serialize` and
/// `Deserialize` of serde, which decide the JSON of a row and the input of `Repo::patch`. sea-orm-cli
/// writes them with `--with-serde both`.
pub trait DomeEntity:
    EntityTrait<
        PrimaryKey: PrimaryKeyTrait<ValueType: RowKey>,
        Model: Send
                   + Sync
                   + Serialize
                   + DeserializeOwned
                   + IntoActiveModel<<Self as EntityTrait>::ActiveModel>,
        ActiveModel: Send + Sync,
    >
{
}

impl<E> DomeEntity for E
where
    E: EntityTrait,
    E::PrimaryKey: PrimaryKeyTrait<ValueType: RowKey>,
    E::Model: Send + Sync + Serialize + DeserializeOwned + IntoActiveModel<E::ActiveModel>,
    E::ActiveModel: Send + Sync,
{
}

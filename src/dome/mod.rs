//! `Dome`, the trait that bundles an Entity's configuration, permissions, validation and hooks,
//! and `DomeConfig`, which `Dome::initialize` uses to configure the Entity.

mod config;
mod virtual_field;

pub use config::DomeConfig;
pub(crate) use virtual_field::TypedVirtual;
pub use virtual_field::{VirtualField, VirtualFieldConfig, VirtualFn, VirtualFuture, VirtualType};

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{Condition, EntityName, EntityTrait, IntoActiveModel, PrimaryKeyTrait};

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
/// the permission table changes in between. A result found inside a transaction or savepoint is
/// dropped when that is rolled back. The save, delete and restore hooks run for every row.
///
/// The hooks are `before_find`, `before_save`, `after_save`, `before_delete`, `after_delete`,
/// `before_restore` and `after_restore`. Every operation first refuses mistakes in the code, such as
/// a wrong declaration (`Usage`) or the soft delete flag in a save (`ManagedColumn`), before it calls a
/// permission method or a hook. Then a save checks `can`, reads the current row on update and checks
/// the caller's columns, then runs `before_save`, `validate`, the write and `after_save`. A delete
/// checks `can` and reads the row, then runs `before_delete`, the delete and `after_delete`. A
/// restore checks `can` and reads the deleted row, then runs `before_restore`, the check of the
/// unique groups, the write and `after_restore`. An operation that uses associations checks that
/// they are usable after `can` and before it reads the row.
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
    fn initialize(t: DomeConfig<'_, Self::Entity>) -> DomeConfig<'_, Self::Entity>
    where
        Self: Sized,
    {
        t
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
    /// ```rust
    /// # mod customers {
    /// #     use sea_orm::entity::prelude::*;
    /// #     #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    /// #     #[sea_orm(table_name = "customers")]
    /// #     pub struct Model {
    /// #         #[sea_orm(primary_key)]
    /// #         pub id: i64,
    /// #     }
    /// #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    /// #     pub enum Relation {}
    /// #     impl ActiveModelBehavior for ActiveModel {}
    /// # }
    /// # use cakedome::prelude::*;
    /// # struct AppUser {
    /// #     admin: bool,
    /// # }
    /// # struct CustomersDome;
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
    /// # mod customers {
    /// #     use sea_orm::entity::prelude::*;
    /// #     #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    /// #     #[sea_orm(table_name = "customers")]
    /// #     pub struct Model {
    /// #         #[sea_orm(primary_key)]
    /// #         pub id: i64,
    /// #     }
    /// #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    /// #     pub enum Relation {}
    /// #     impl ActiveModelBehavior for ActiveModel {}
    /// # }
    /// # use cakedome::prelude::*;
    /// # struct AppUser {
    /// #     admin: bool,
    /// # }
    /// # struct CustomersDome;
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
    /// virtual field. Hiding does not restrict the filters and orders of a `Find`. Typed Models
    /// cannot hide columns, so `get` and `find` return them all.
    ///
    /// An association is usable when the target's `can(View)` (and the join table's, for
    /// many-to-many) is true and, for belongsTo, the foreign key column is readable here.
    ///
    /// The foreign keys that `insert` of a hasMany or hasOne, `attach` and `sync` set need no
    /// permission here. With such a column `read_only`, rows are added to a parent but not moved to
    /// another one.
    async fn column_access(&self, _ctx: &Context) -> Result<ColumnAccess<Self::Entity>, RepoError> {
        Ok(ColumnAccess::all())
    }

    /// Adds conditions and ordering before rows are read. Does nothing by default.
    ///
    /// Called by `Find::all`, `first`, `count` and `subquery`, `Repo::get`, and before the current
    /// row is read for an update or touch (`query.action()` is `Edit`) and for a delete or restore
    /// (`Delete`). Conditions are ANDed and cannot remove `row_access`, soft delete or caller
    /// conditions; ordering is appended after the caller's and used by `all` and `first` only. It
    /// cannot change columns or joins.
    ///
    /// `primary` is false when the ORM itself reads an association target (contain, filters across
    /// associations, belongsTo checks, the current children and join rows of an association
    /// operation). `options` are the values passed with `Repo::option` or `Find::option`.
    ///
    /// Not applied to unique checks or the reads that make sure an association operation sees every
    /// row of the parent.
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
    /// the hook set. belongsTo references and unique groups are checked at the same time. Add field
    /// errors with `errors.add(field, code, message)`; any error makes the save fail with
    /// `RepoError::Validation`, together with the errors of those checks, and nothing is written.
    /// Not called by an update that changes no value. In one that does, `input.after` is the whole
    /// row: a column that keeps its value is `Unchanged`. A rule that reads values with
    /// `try_as_ref` also refuses an old value that breaks it; match `Set` to check new ones only.
    ///
    /// `input.ctx` reads the database, in the transaction of the save. An `Err` is for what is not a
    /// mistake in the input, such as a failed read: it is returned to the caller as it is, without
    /// `errors`.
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

    /// Returns the primary key of a new row. Defaults to the type's default: `None` for `i32` and
    /// `i64` (AUTO_INCREMENT), a v7 UUID for `Uuid`, `None` for `String` (the caller must supply
    /// it; otherwise the save fails with `required`).
    ///
    /// Called after `before_save` if the key is still `NotSet`, and validated like a key the caller
    /// sets: it is refused if the row it refers to as a foreign key cannot be chosen.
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
    /// the primary key of an update or write the soft delete flag: each fails with `ManagedColumn`
    /// before anything is written. A `created` or `modified` it sets is saved instead of the
    /// current time.
    ///
    /// It may change the keys an association operation set on a child or join row (the foreign
    /// key to the parent, or the target's key), or leave them `NotSet`. They are validated like
    /// the other values and not set back; whether the row may move is for the app to decide.
    ///
    /// `Err` aborts the save; return `RepoError::Forbidden` to refuse a row the caller may not add
    /// or edit. A save retried after validation errors calls it again, so leave notifications
    /// outside the DB to the caller. Writes join the surrounding transaction.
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
    /// caller and undoes the delete, with the whole association operation or transaction it is
    /// part of.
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
    /// `model` is the row after the restore. `Err` is returned to the caller and undoes the
    /// restore, with the transaction it is part of. A restore leaves the children as they are: if
    /// `before_delete` or `after_delete` changes other rows, undo that here.
    async fn after_restore(
        &self,
        _ctx: &Context,
        _model: &<Self::Entity as EntityTrait>::Model,
    ) -> Result<(), RepoError> {
        Ok(())
    }
}

/// An Entity a Dome can be written for: a single-column primary key of type `RowKey`, and a Model and
/// ActiveModel that are `Send + Sync`.
///
/// A Dome for an Entity whose primary key has two columns fails to compile:
///
/// ```compile_fail,E0277
/// # mod order_tags {
/// #     use sea_orm::entity::prelude::*;
/// #     #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
/// #     #[sea_orm(table_name = "order_tags")]
/// #     pub struct Model {
/// #         #[sea_orm(primary_key, auto_increment = false)]
/// #         pub order_id: i64,
/// #         #[sea_orm(primary_key, auto_increment = false)]
/// #         pub tag_id: i64,
/// #     }
/// #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
/// #     pub enum Relation {}
/// #     impl ActiveModelBehavior for ActiveModel {}
/// # }
/// # use cakedome::prelude::*;
/// # struct OrderTagsDome;
/// # #[async_trait]
/// impl Dome for OrderTagsDome {
///     type Entity = order_tags::Entity;
/// #     async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
/// #         Ok(true)
/// #     }
/// }
/// ```
pub trait DomeEntity:
    EntityTrait<
        PrimaryKey: PrimaryKeyTrait<ValueType: RowKey>,
        Model: Send + Sync + IntoActiveModel<<Self as EntityTrait>::ActiveModel>,
        ActiveModel: Send + Sync,
    >
{
}

impl<E> DomeEntity for E
where
    E: EntityTrait,
    E::PrimaryKey: PrimaryKeyTrait<ValueType: RowKey>,
    E::Model: Send + Sync + IntoActiveModel<E::ActiveModel>,
    E::ActiveModel: Send + Sync,
{
}

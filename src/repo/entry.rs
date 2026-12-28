//! `Repo`, the entry point for reading, saving and deleting rows through a Dome.

use std::any::Any;
use std::borrow::Borrow;
use std::marker::PhantomData;
use std::sync::Arc;

use sea_orm::sea_query::IntoCondition;
use sea_orm::{Condition, QueryFilter};
use serde_json::Value as Json;

use super::before_find::run_before_find;
use super::guard::{
    DeletedRows, Guard, authorize, deleted_flag, registered_dome, scoped_condition,
};
use super::{Find, FindOptions, Loaded, RepoError};
use crate::association::{Association, LoadQuery, Loadable, require_usable};
use crate::context::Context;
use crate::dome::{Dome, DomeEntity};
use crate::json::loaded_to_json;
use crate::key::Key;
use crate::marshal::WriteMode;
use crate::policy::resolve;
use crate::policy::{Action, ColumnAccess};
use crate::row::{ModelOf, has_key, row_key};

mod checks;
mod delete;
mod notify;
mod patch;
mod restore;
mod save;
mod setup;

use delete::Removal;
pub(crate) use save::KnownRefs;
pub(crate) use setup::Checked;

// What `Repo::open` returns.
pub(super) struct Opened<D: Dome> {
    pub(super) guard: Guard<D>,
    // The conditions that `row` met, to read it again under them.
    pub(super) scope: Condition,
    pub(super) row: ModelOf<D>,
}

/// Reads and writes the rows of Dome `D`'s Entity through its permissions. Created by
/// `ctx.repo::<D>()`.
///
/// - Read: `get`, `get_detail`, `find`, `load`, `load_where`, `to_json`, `to_json_one`.
/// - Input: `patch` converts JSON to the columns to save.
/// - Write: `insert`, `update`, `update_if`, `touch`, `delete`, `purge`, `restore`.
/// - Associations, each operation chosen by the caller: `has_many`, `has_one`, `belongs_to`,
///   `belongs_to_many`. Run several in one transaction begun with `Context::begin`.
/// - Authorization: `can`, `column_access`, and `schema` with what the caller may read and enter.
/// - Modes: `option` passes a value to `before_find`.
pub struct Repo<'c, D: Dome> {
    ctx: &'c Context,
    // Ties `D` to the `Repo`. `fn() -> D` keeps `Send`/`Sync` independent of `D`.
    _dome: PhantomData<fn() -> D>,
    options: FindOptions,
}

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    pub(crate) fn new(ctx: &'c Context) -> Self {
        Self {
            ctx,
            _dome: PhantomData,
            options: FindOptions::default(),
        }
    }

    /// Passes a value to `before_find`, looked up by type. It reaches `get`, the reads before
    /// updates, deletes and restores, and any `find` made from this `Repo`.
    ///
    /// The reads before updates include the parent row read by the association operations.
    /// Associated rows (children, belongsTo targets, join rows and many-to-many targets) are read
    /// through their own Dome without these values.
    pub fn option<T: Any + Send + Sync>(mut self, value: T) -> Self {
        self.options.insert(value);
        self
    }

    pub(crate) fn with_context<'t>(&self, ctx: &'t Context) -> Repo<'t, D> {
        Repo {
            ctx,
            _dome: PhantomData,
            options: self.options.clone(),
        }
    }

    // Runs `op`, one write, on this Repo. In a transaction it holds back the other operations until it
    // ends. Outside one, it is on its own: what it wrote before an `Err` stays.
    pub(crate) async fn write<R>(
        &self,
        op: impl AsyncFnOnce(Repo<'_, D>) -> Result<R, RepoError>,
    ) -> Result<R, RepoError> {
        registered_dome::<D>(self.ctx)?;
        let in_transaction = self.ctx.begin_write().await?;
        let ctx = in_transaction.as_ref().map_or(self.ctx, |(ctx, _)| ctx);
        let value = op(self.with_context(ctx)).await?;
        // A hook may have ignored the error of a statement.
        ctx.check_usable()?;
        Ok(value)
    }

    // Reads the row `id` for `action`, after the checks that come before it. `association` is the one
    // the operation uses. `get`, the writes of a row that exists and the association operations all
    // read their row here.
    pub(super) async fn open(
        &self,
        action: Action,
        association: Option<&dyn Association>,
        id: Key<D>,
        deleted: DeletedRows,
    ) -> Result<Opened<D>, RepoError> {
        let guard = authorize::<D>(self.ctx, action).await?;
        if let Some(association) = association {
            require_usable(self.ctx, association).await?;
        }
        let scope = self.row_condition(&guard, action, deleted).await?;
        let row = self
            .read_row(id, scope.clone())
            .await?
            .ok_or(RepoError::NotFound)?;
        Ok(Opened { guard, scope, row })
    }

    // The conditions a row must meet to be read for `action`: `row_access`, the soft delete flag
    // that `deleted` asks for, and `before_find`.
    async fn row_condition(
        &self,
        guard: &Guard<D>,
        action: Action,
        deleted: DeletedRows,
    ) -> Result<Condition, RepoError> {
        let scope = scoped_condition(self.ctx, guard, action, deleted).await?;
        let found = run_before_find::<D>(self.ctx, &guard.dome, action, &self.options, true)
            .await?
            .condition;
        Ok(Condition::all().add(scope).add(found))
    }

    /// Returns the Context, so other Domes can be read and written in the same Context.
    pub(crate) fn context(&self) -> &'c Context {
        self.ctx
    }

    /// Starts a query. Nothing is checked or read until it runs, such as with `all`, `first` or
    /// `count`.
    pub fn find(&self) -> Find<'c, D> {
        Find::new(self.ctx, self.options.clone())
    }

    /// Returns one row, checking `can(View)`, `row_access(View)`, soft delete and `before_find`.
    ///
    /// Returns `Forbidden` without permission, and `NotFound` for a missing or deleted row or one
    /// that `row_access(View)` or `before_find` leaves out.
    pub async fn get(&self, id: Key<D>) -> Result<E::Model, RepoError> {
        let opened = self
            .open(Action::View, None, id, DeletedRows::Without)
            .await?;
        Ok(opened.row)
    }

    // The row `id` if it meets `condition`.
    async fn read_row(
        &self,
        id: Key<D>,
        condition: Condition,
    ) -> Result<Option<E::Model>, RepoError> {
        let select = E::find_by_id(id).filter(condition);
        Ok(select.one(&self.ctx.repo_conn()?).await?)
    }

    /// Reads one row like `get` and contains the associations of `Dome::default_contain`.
    pub async fn get_detail(&self, id: Key<D>) -> Result<Loaded<E::Model>, RepoError> {
        self.find()
            .filter(has_key::<D>(id))
            .contain_default()
            .first()
            .await?
            .ok_or(RepoError::NotFound)
    }

    /// Loads an association for `rows`, the `Loaded` rows of a `find` or Models, reading the targets
    /// with one `IN` query for every 30,000 keys. The targets of a many-to-many with an order
    /// (`sort`, `finder` or `load_where`) are read in one query, which fails if the database does
    /// not take that many values.
    ///
    /// belongsTo returns target id to model (rows with a null foreign key are skipped); hasMany and
    /// many-to-many return parent id to `Vec` in the target's default order. Targets are read
    /// through their own Dome, so its `can(View)`, `row_access` and soft delete apply.
    ///
    /// Before reading any row, returns `Usage` if the declaration does not match the registry, `Db`
    /// in a failed transaction, and `Forbidden` if the association is not usable (see
    /// `Dome::column_access`), also if `rows` is empty. Empty `rows` then give an empty map without
    /// a query. A declaration nested with `with` is `Usage`, as a Model cannot hold the nested rows:
    /// use `Find::contain`.
    ///
    /// ```text
    /// let orders = ctx.repo::<OrdersDome>().find().filter(..).all().await?;
    /// let items: HashMap<Key<OrdersDome>, Vec<order_items::Model>> =
    ///     ctx.repo::<OrdersDome>().load(&orders, OrdersDome::ITEMS).await?;
    /// ```
    pub async fn load<A: Loadable<D>>(
        &self,
        rows: &[impl Borrow<E::Model>],
        association: A,
    ) -> Result<A::Output, RepoError> {
        self.load_where(rows, association, |q| q).await
    }

    /// Like `load`, with conditions and ordering on the targets built by the closure.
    ///
    /// The target's permissions and the `IN` condition cannot be removed; conditions are ANDed.
    /// There is no `limit`. Order is the given ordering, then the target's default.
    ///
    /// - hasMany: orders each parent's children.
    /// - belongsTo: the result is a map, so ordering is ignored.
    /// - many-to-many: the join table gets no conditions. Without ordering, each parent's targets
    ///   follow the join table; with it, the target read order. Targets that do not match are
    ///   omitted.
    ///
    /// ```text
    /// let items = ctx.repo::<OrdersDome>().load_where(&orders, OrdersDome::ITEMS, |q| {
    ///     q.filter(order_items::Column::Quantity.gte(5))
    ///         .order_by_desc(order_items::Column::Quantity)
    /// }).await?;
    /// ```
    pub async fn load_where<A, F>(
        &self,
        rows: &[impl Borrow<E::Model>],
        association: A,
        query: F,
    ) -> Result<A::Output, RepoError>
    where
        A: Loadable<D>,
        F: FnOnce(LoadQuery<A::Target>) -> LoadQuery<A::Target>,
    {
        association.declared(self.ctx)?;
        self.ctx.check_usable()?;
        association.require_usable(self.ctx).await?;
        let rows: Vec<&E::Model> = rows.iter().map(Borrow::borrow).collect();
        let targets = association
            .read(self.ctx, &rows, query(LoadQuery::new()))
            .await?;
        Ok(A::output(targets))
    }

    /// Inserts a row and returns it.
    ///
    /// Columns written are `Set` and `Unchanged`. The soft delete flag can only be given as in a row
    /// that is not deleted (`ManagedColumn`), which is the same as leaving it out. Then checks
    /// `can(Add)`, then `can_write` per column (`Forbidden`), fills the columns that are `NotSet` with
    /// their defaults (`DomeConfig::default`), also those the caller cannot write, and runs
    /// `before_save` and the validation. Then sets `created` and `modified` unless `am` or
    /// `before_save` wrote them and, for soft delete, the flag.
    ///
    /// The caller may set the primary key, such as a string one or one of several columns. What is
    /// still `NotSet` after `before_save` comes from `new_key` or AUTO_INCREMENT; without either each
    /// such column is `required`. A string primary key already in use is a `unique` validation
    /// error, including a key supplied by `new_key`, and so is one of several columns, on the first
    /// of them. A soft-deleted row still has its key: put it back with `restore`. A concurrent insert
    /// after the check may still cause `Duplicate`.
    ///
    /// A key given to an Entity with `auto_increment`, the default of SeaORM for an integer key, must
    /// be the key of the saved row. If the row comes back with another one, as for 0 on MySQL, it is
    /// `Usage`, or `Db` if SeaORM finds no row to read back. Where SeaORM does not use `RETURNING`, as
    /// on MySQL and SQLite, a negative key is `Usage` before the write.
    /// Write `auto_increment = false` on the primary key if the application gives the keys. On SQLite,
    /// a key that the database generates must be an `INTEGER PRIMARY KEY`.
    ///
    /// A foreign key that is still `NotSet` gets its value from the database, such as a `DEFAULT`.
    /// That value is checked like a given one right after the write, before `after_save`: if the
    /// caller cannot view the row it refers to, it is `invalid_ref`.
    ///
    /// The validation and what follows the write are as in [`Self::update`]; see there also for what
    /// stays after an `Err`. The errors of the two checks after the write, of the key and of the foreign
    /// key, leave the row inserted unless the application rolls back its transaction.
    pub async fn insert(&self, am: E::ActiveModel) -> Result<E::Model, RepoError> {
        let am = Checked::new(self.ctx, am, WriteMode::Add)?;
        self.write(async |repo| repo.insert_row(am, &KnownRefs::default()).await)
            .await
    }

    /// Updates the row with this primary key and returns it.
    ///
    /// Leave the primary key in `changes` unset or supply the same key. A different value in any of
    /// its columns, even an `Unchanged` one, returns `ManagedColumn`. The soft delete flag can only be
    /// given as in a row that is not deleted (`ManagedColumn`), which is the same as leaving it out.
    ///
    /// Columns written are `Set`. Checks `can(Edit)`, then reads the current row under
    /// `row_access(Edit)`, soft delete and `before_find` (`NotFound` if missing), then checks
    /// `can_write` per `Set` column (primary key and soft delete flag excluded), even one equal to the
    /// current row. Values equal to the current row are then left out. If none differ, nothing is
    /// written, no hook, validation or observer runs, and the current row is returned; to advance only
    /// `modified`, use `touch`. Otherwise it runs `before_save` and the validation, which are given the
    /// whole row with the columns that differ `Set` and the others `Unchanged`, then sets `modified`
    /// unless `changes` changes it or `before_save` set it. `created` changes only if one of them sets
    /// it.
    ///
    /// The validation sees the values after `before_save`: `Dome::validate`, belongsTo targets
    /// (`invalid_ref`, without any association `finder`) and unique groups, which take the `created`
    /// and `modified` this save writes. Errors are returned together as `Validation` and the row is not
    /// written. A foreign key that the database computes, as in a generated column, is checked right
    /// after the write if it changed (`invalid_ref`).
    ///
    /// After the write, `after_save` and the observers run. If `before_save` leaves no column to write,
    /// they do not, and the row is returned as it is now.
    ///
    /// A save begins no transaction. Outside one, what was written before an `Err` stays: what the
    /// hooks saved, and the row itself if the `Err` comes after the write, from the check of a computed
    /// foreign key, `after_save` or an observer. To undo it, save in a transaction from
    /// `Context::begin` and roll back; see there for what can go on after an `Err`.
    ///
    /// No row is locked. Another connection can change the row between that read and the write, and
    /// the update then goes by what was read, also for the values it leaves out as equal; if it
    /// deleted the row, also softly, the update is `NotFound`, and if it changed a foreign key to a
    /// row that the caller may not view, `invalid_ref`. To hold others back, begin a transaction and
    /// read the row with `Find::lock_exclusive` in it, before the save or in `before_save`. To refuse
    /// the update when a value has changed, use [`Self::update_if`].
    ///
    /// On SQLite a save outside a transaction, or in one from `Context::begin_immediate`, waits for
    /// another connection that is writing (up to the busy timeout). In one from `Context::begin`
    /// the write follows the reads, so if another connection writes in between, the save fails at
    /// once with `Db` (`database is locked`). Retry the whole transaction then.
    pub async fn update(&self, id: Key<D>, changes: E::ActiveModel) -> Result<E::Model, RepoError> {
        self.update_matching(id, changes, None).await
    }

    /// Updates a row like [`Self::update`], only if the row meets `condition`.
    ///
    /// `condition` is a SeaORM condition on this Entity's columns, such as
    /// `Column::Version.eq(3)` or `Column::Status.eq("draft")`. It is ANDed to `row_access(Edit)`,
    /// so it never widens what can be updated.
    ///
    /// The condition is checked after the row is read and `can_write` per column (`NotFound` and
    /// `Forbidden` come first), by reading the row again, and is a `Conflict` if it does not hold, even
    /// when no column changes. The rest is as in `update`, with the row that met the condition as the
    /// current one: values equal to it are left out, and if any differ, `before_save`, validation,
    /// `modified`, `after_save` and observers follow.
    ///
    /// `condition` is also in the `WHERE` of the UPDATE. If it no longer holds by then, because
    /// another connection or a hook of this save changed the row, or if the row was deleted, that is
    /// a `Conflict` too, and nothing is overwritten; only then have `before_save` and the validation
    /// already run. A `Conflict` does not write the row, but what those hooks saved stays as after any
    /// `Err` (see `update`). On MySQL, a subquery in `condition` that reads the table being updated is a
    /// `Db` error; check such a rule in `Dome::validate`. SQLx must also report the rows matched, as it
    /// does unless `found_rows(false)` is set.
    ///
    /// A value left out as equal can still be changed by another connection before the UPDATE, if
    /// `condition` holds on the changed row too. Compare a value that every save changes, such as a
    /// version, to refuse that. `modified` does not change between two saves in the same second if its
    /// column keeps whole seconds (`TIMESTAMPTZ(0)` on PostgreSQL, `DATETIME` on MySQL): the later save
    /// then overwrites the earlier one.
    ///
    /// If no value differs, nothing is written: `condition` is then checked only when the row is
    /// read, and may no longer hold at the commit. Two transactions can both pass it and both
    /// commit. For an edit that changes only the children, read the row with
    /// `Find::lock_exclusive` first and compare it, or put a version column that always changes in
    /// `changes`.
    ///
    /// ```text
    /// let changes = products::ActiveModel {
    ///     price: Set(200),
    ///     version: Set(expected + 1),
    ///     ..Default::default()
    /// };
    /// let saved = repo.update_if(42, changes, products::Column::Version.eq(expected)).await?;
    /// ```
    pub async fn update_if(
        &self,
        id: Key<D>,
        changes: E::ActiveModel,
        condition: impl IntoCondition,
    ) -> Result<E::Model, RepoError> {
        self.update_matching(id, changes, Some(condition.into_condition()))
            .await
    }

    async fn update_matching(
        &self,
        id: Key<D>,
        changes: E::ActiveModel,
        condition: Option<Condition>,
    ) -> Result<E::Model, RepoError> {
        let changes = Checked::new(self.ctx, changes, WriteMode::Edit)?;
        changes.check_key(&id)?;
        self.write(async |repo| repo.update_row(id, changes, condition).await)
            .await
    }

    /// Returns the condition that a row must meet for `action`, for an `update_many` or
    /// `delete_many` of SeaORM, or for a table that a query joins.
    ///
    /// The condition names the columns of the table under its own name. **It does not narrow a table
    /// joined under another one**, as with `join_as`: where a table is joined to itself, only the
    /// first is narrowed, and the rows of the other are read past the permissions. Narrow the primary
    /// key under that name by `Find::subquery` instead.
    ///
    /// Checks `can(action)` (`Forbidden`). The condition is that of `row_access(action)`, the soft
    /// delete, which leaves out the deleted rows, and `before_find`. `Usage` for `Action::Add`,
    /// which has no row yet: ask `can(Action::Add)` before an `insert_many`.
    ///
    /// From here on, SeaORM writes the rows: **no hook, `validate`, check of references and unique
    /// groups or observer runs, the update time stays, and `delete_many` deletes the rows for good,
    /// also with a soft delete**. `Dome::column_access` does not apply.
    ///
    /// ```text
    /// let editable = ctx.repo::<OrderItemsDome>().scope(Action::Edit).await?;
    /// order_items::Entity::update_many()
    ///     .col_expr(order_items::Column::Seq, Expr::col(order_items::Column::Seq).add(1))
    ///     .filter(editable)
    ///     .filter(order_items::Column::OrderId.eq(order_id))
    ///     .exec(&ctx.conn())
    ///     .await?;
    /// ```
    pub async fn scope(&self, action: Action) -> Result<Condition, RepoError> {
        registered_dome::<D>(self.ctx)?;
        if action == Action::Add {
            return Err(RepoError::usage(format!(
                "{}: an add has no row to narrow; ask can(Action::Add)",
                <D as Dome>::dome_name()
            )));
        }
        let guard = authorize::<D>(self.ctx, action).await?;
        self.row_condition(&guard, action, DeletedRows::Without)
            .await
    }

    /// Returns whether `action` is allowed in this Context (`Dome::can`), e.g. to show a button.
    ///
    /// Returns `NotRegistered` if the Dome is not registered.
    pub async fn can(&self, action: Action) -> Result<bool, RepoError> {
        let dome = registered_dome::<D>(self.ctx)?;
        resolve::can(self.ctx, &*dome, action).await
    }

    /// Returns the readable and writable columns (`Dome::column_access`), without checking `can`.
    ///
    /// Returns `NotRegistered` if the Dome is not registered.
    pub async fn column_access(&self) -> Result<Arc<ColumnAccess<E>>, RepoError> {
        let dome = registered_dome::<D>(self.ctx)?;
        resolve::column_access(self.ctx, &*dome).await
    }

    /// Converts rows to JSON as the caller may see them.
    ///
    /// The `Serialize` of the Model decides the keys and the form of the values, so `#[serde(rename
    /// = "..")]` and `#[serde(serialize_with = "..")]` change them, and
    /// `#[serde(skip_serializing)]` leaves a column out. Always omits `hidden` columns and fields of
    /// the Model that are no column, and applies `can_read`.
    /// Contained associations are nested. Takes the rows of a `find` as they are; wrap a Model, such
    /// as that of `get` or `insert`, with `Loaded::from`. Returns one value per row, in order.
    ///
    /// The number that `Find::with_count` read of an association `items` is `items_count`, and the
    /// answer of `with_exists` is `items_exists`. It is `Usage` if a column, also a `hidden` one, an
    /// association or a virtual field has that name too, or if only some of `rows` were read with
    /// the same association, number or answer.
    ///
    /// The readable virtual fields of each row, also of contained rows and `_joinData`, are
    /// computed one after another and follow the columns; hidden ones are not computed. A `value`
    /// error is returned.
    pub async fn to_json(&self, rows: &[Loaded<E::Model>]) -> Result<Vec<Json>, RepoError> {
        loaded_to_json::<D>(self.ctx, rows).await
    }

    /// Converts one row like `to_json`.
    pub async fn to_json_one(&self, row: &Loaded<E::Model>) -> Result<Json, RepoError> {
        let mut rows = loaded_to_json::<D>(self.ctx, std::slice::from_ref(row)).await?;
        rows.pop()
            .ok_or_else(|| RepoError::usage("to_json_one: no result"))
    }

    /// Sets `modified` to now and returns the updated row, so that the parent shows a change after
    /// only its children changed (an `update_if` on the old `modified` then fails). In a column of whole
    /// seconds the time stays the same within one second, and such an `update_if` succeeds: use a
    /// version column that every change of the row or of its children increases.
    ///
    /// It does not refuse a concurrent edit: two transactions can both touch the row. To refuse one,
    /// read the parent with `Find::lock_exclusive` first in the same transaction and compare its
    /// `modified`.
    ///
    /// Checks `can(Edit)` and reads the row under `row_access(Edit)` (`NotFound` if missing); skips
    /// `can_write` and `validate`. Writes nothing when there is no `modified` column.
    ///
    /// A foreign key that the database computes from `modified` is checked as in `update`, after the
    /// write: if it changes and the caller cannot view the row it then refers to, it is `invalid_ref`.
    /// See `update` for what stays after an `Err`.
    pub async fn touch(&self, id: Key<D>) -> Result<E::Model, RepoError> {
        self.write(async |repo| repo.touch_row(id).await).await
    }

    /// Deletes a row, depending on its lifecycle.
    ///
    /// - `SoftDelete`: `can(Delete)`, reads under `row_access(Delete)` and `before_find`
    ///   (`NotFound` if missing), `before_delete` (which may refuse the row), then flags the row
    ///   as deleted and sets `modified`.
    /// - `HardDelete`: the same checks, then deletes the row.
    ///
    /// A foreign key that the database computes from the flag or `modified` is checked after a soft
    /// delete as in `update`: if it changes and the caller cannot view the row it then refers to, it
    /// is `invalid_ref`.
    ///
    /// `after_delete` and the observers run after the delete. Children and join rows are neither
    /// looked for nor changed. A foreign key constraint of the database that stops a hard delete
    /// is `Restricted`. No constraint stops a soft delete, as the row stays: to refuse one, count
    /// the children in `before_delete`. To delete or detach them first, do it in the same
    /// transaction:
    ///
    /// ```text
    /// let tx = ctx.begin().await?;
    /// let orders = tx.repo::<OrdersDome>();
    /// orders.has_many(OrdersDome::ITEMS, 42).delete_all().await?;
    /// orders.belongs_to_many(OrdersDome::TAGS, 42).detach_all().await?;
    /// orders.delete(42).await?;
    /// tx.commit().await?;
    /// ```
    ///
    /// No row is locked, as in `update`, so a child can be added after `before_delete` counted them.
    /// Where that matters, read the parent with `Find::lock_exclusive` first in the same
    /// transaction, both here and where children are added. A row that another connection deleted
    /// after it was read is `NotFound`.
    ///
    /// Like `update`, a delete begins no transaction: outside one, the row stays deleted after an `Err`
    /// that comes after the delete, from that check, `after_delete` or an observer. On SQLite it waits
    /// for another connection, or fails, like `update`.
    pub async fn delete(&self, id: Key<D>) -> Result<(), RepoError> {
        self.write(async |repo| repo.remove_row(id, Removal::Delete).await)
            .await
    }

    /// Physically deletes the row whatever the table lifecycle, including soft-deleted rows.
    ///
    /// Checks run as in `delete` (`can(Delete)`, `row_access(Delete)` and `before_find`, then
    /// `before_delete`), but without the soft-delete filter. Like a hard `delete`, it neither looks
    /// for nor changes children and join rows, and returns `Restricted` if a foreign key constraint
    /// of the database stops it. Delete hooks and observers run with `ChangeKind::Delete`. See
    /// `delete` for what stays after an `Err`.
    ///
    /// The association operations do not find a soft-deleted parent: `has_many(..).delete_all()` on
    /// it is `NotFound`. To purge its children first, find them through their own `Repo` by the
    /// foreign key, `with_deleted` if they are soft-deleted too, and purge each.
    pub async fn purge(&self, id: Key<D>) -> Result<(), RepoError> {
        self.write(async |repo| repo.remove_row(id, Removal::Purge).await)
            .await
    }

    /// Puts a soft-deleted row back and returns it. `Find::only_deleted` lists the deleted rows.
    ///
    /// Needs `can(Delete)`, as `delete` does. Reads the row under `row_access(Delete)` and
    /// `before_find` (`NotFound` if missing, and also if it is not deleted), then runs
    /// `before_restore`, which may refuse the row, and checks the unique groups: values another row
    /// has taken since are a `Validation` with the code `unique`. Then it flags the row as not
    /// deleted, sets `modified`, and runs `after_restore` and the observers. A row that another
    /// connection restored or purged after it was read is `NotFound`. On a Dome without soft delete
    /// it is a `Usage` error, before anything is read.
    ///
    /// It writes no other column, so the save hooks and `validate` do not run, and the belongsTo
    /// targets are not checked again. Only a foreign key that the database computes from the flag
    /// or `modified` is checked as in `update`, after the write: if it changes and the caller cannot
    /// view the row it then refers to, it is `invalid_ref`. Children are neither looked for nor changed,
    /// as in `delete`: to restore those a delete hook deleted, do it in `after_restore`.
    ///
    /// Like `update`, it begins no transaction: outside one, the row stays restored after an `Err` that
    /// comes after the write, from that check, `after_restore` or an observer.
    ///
    /// ```text
    /// let order = ctx.repo::<OrdersDome>().restore(42).await?;
    /// ```
    pub async fn restore(&self, id: Key<D>) -> Result<E::Model, RepoError> {
        deleted_flag::<D>(self.ctx)?;
        self.write(async |repo| repo.restore_row(id).await).await
    }
}

pub(super) fn key_of<D: Dome>(row: &ModelOf<D>) -> Result<Key<D>, RepoError> {
    row_key::<D>(row).ok_or_else(|| RepoError::usage("the row has no id"))
}

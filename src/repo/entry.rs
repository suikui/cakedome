//! `Repo`, the entry point for reading, saving and deleting rows through a Dome.

use std::any::Any;
use std::marker::PhantomData;
use std::sync::Arc;

use sea_orm::sea_query::IntoCondition;
use sea_orm::{ActiveModelTrait, ActiveValue, ColumnTrait, Condition, QueryFilter};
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
use crate::row::{ModelOf, primary_column, row_key};

mod checks;
mod delete;
mod notify;
mod patch;
mod restore;
mod save;
mod setup;

pub(crate) use delete::Removal;
pub(crate) use save::KnownRefs;
pub(crate) use setup::Checked;

/// Reads and writes the rows of Dome `D`'s Entity through its permissions. Created by
/// `ctx.repo::<D>()`.
///
/// - Read: `get`, `get_detail`, `find`, `load`, `load_where`, `to_json`, `to_json_one`.
/// - Input: `patch` converts JSON to the columns to save.
/// - Write: `save`, `insert`, `update`, `save_if`, `touch`, `delete`, `purge`,
///   `restore`.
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

    // Runs `op` on this Repo in the transaction of one write, which `Err` undoes. An `Err` of `op`
    // fails the transaction it joins, so the caller refuses mistakes in the code before calling this.
    pub(crate) async fn write<R>(
        &self,
        op: impl AsyncFnOnce(Repo<'_, D>) -> Result<R, RepoError>,
    ) -> Result<R, RepoError> {
        registered_dome::<D>(self.ctx)?;
        let tx = self.ctx.begin_write().await?;
        let result = op(self.with_context(&tx)).await;
        tx.finish(result).await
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
    ) -> Result<(Guard<D>, E::Model), RepoError> {
        let guard = authorize::<D>(self.ctx, action).await?;
        if let Some(association) = association {
            require_usable(self.ctx, association).await?;
        }
        let condition = self.row_condition(&guard, action, deleted).await?;
        let row = self.read_row(id, condition).await?;
        Ok((guard, row.ok_or(RepoError::NotFound)?))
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
        let (_, row) = self
            .open(Action::View, None, id, DeletedRows::Without)
            .await?;
        Ok(row)
    }

    // The row `id` if it meets `condition`.
    async fn read_row(
        &self,
        id: Key<D>,
        condition: Condition,
    ) -> Result<Option<E::Model>, RepoError> {
        let select = E::find_by_id(id).filter(condition);
        Ok(select.one(&self.ctx.repo_conn().await?).await?)
    }

    /// Reads one row like `get` and contains the associations of `Dome::default_contain`.
    pub async fn get_detail(&self, id: Key<D>) -> Result<Loaded<E::Model>, RepoError> {
        self.find()
            .filter(primary_column::<D>().eq(id))
            .contain_default()
            .first()
            .await?
            .ok_or(RepoError::NotFound)
    }

    /// Loads an association for `rows`, reading the targets with one `IN` query for every 30,000
    /// keys. The targets of a many-to-many with an order (`sort`, `finder` or `load_where`) are
    /// read in one query, which fails if the database does not take that many values.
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
        rows: &[E::Model],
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
        rows: &[E::Model],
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
        let targets = association
            .read(self.ctx, rows, query(LoadQuery::new()))
            .await?;
        Ok(A::output(targets))
    }

    /// Inserts or updates a row and returns the saved row. A `NotSet` primary key inserts; `Set` or
    /// `Unchanged` updates.
    ///
    /// Columns written are `Set` and `Unchanged` on insert, and `Set` only on update. Returns
    /// `ManagedColumn` first if the soft delete flag is written.
    ///
    /// - Insert: `can(Add)`, then `can_write` per column (`Forbidden`), the defaults of writable
    ///   columns that are `NotSet` (`DomeConfig::default`), `before_save`, the primary key if it is
    ///   still `NotSet` (`new_key`), and the validation. Then sets `created` and `modified` unless
    ///   `am` or `before_save` wrote them and, for soft delete, the flag.
    /// - Update: `can(Edit)`, then reads the current row under `row_access(Edit)`, soft delete and
    ///   `before_find` (`NotFound` if missing), then `can_write` per `Set` column (primary key
    ///   excluded), even one equal to the current row. Values equal to the current row are then
    ///   left out. If none differ, nothing is written, no hook, validation or observer runs, and
    ///   the current row is returned; to advance only `modified`, use `touch`. Otherwise it runs
    ///   `before_save` and the validation, which are given the whole row with the columns that
    ///   differ `Set` and the others `Unchanged`, then sets `modified` unless `am` changes it or
    ///   `before_save` set it. `created` changes only if one of them sets it.
    ///
    /// The validation sees the values after `before_save`: `Dome::validate`, belongsTo targets
    /// (`invalid_ref`, without any association `finder`) and unique groups, which take the `created`
    /// and `modified` this save writes. Errors are returned together as `Validation` and nothing is
    /// written. For a caller-chosen primary key on insert, use `insert`.
    ///
    /// After the write, `after_save` and the observers run. It all runs in one transaction, so an
    /// `Err` from `after_save` or an observer leaves no change. Inside a transaction the save joins
    /// it: after an `Err` of the save, validation errors included, that transaction can only be
    /// rolled back, unless the save was refused before it began (`ManagedColumn` for `am`). To go on
    /// without the row, save it in a savepoint (see `Context::begin`).
    ///
    /// No row is locked. Another connection can change the row between that read and the write, and
    /// the update then goes by what was read, also for the values it leaves out as equal; if it
    /// deleted the row, the update is `NotFound`. To hold others back, read the row with
    /// `Find::lock_exclusive` first in the same transaction, or in `before_save`. To refuse the
    /// update when a value has changed, use `save_if`.
    ///
    /// On SQLite a save outside a transaction, or in one from `Context::begin_immediate`, waits for
    /// another connection that is writing (up to the busy timeout). In one from `Context::begin`
    /// the write follows the reads, so if another connection writes in between, the save fails at
    /// once with `Db` (`database is locked`). Retry the whole transaction then.
    pub async fn save(&self, am: E::ActiveModel) -> Result<E::Model, RepoError> {
        if matches!(am.get(primary_column::<D>()), ActiveValue::NotSet) {
            return self.insert(am).await;
        }
        let am = Checked::new(self.ctx, am, WriteMode::Edit)?;
        let id = am.key()?;
        self.write(async |repo| repo.update_row(id, am, None).await)
            .await
    }

    /// Inserts a row even with a caller-supplied primary key, such as a string one. When the key
    /// is `NotSet`, `new_key` or AUTO_INCREMENT supplies it; without either it is `required`.
    /// A string primary key already in use is a `unique` validation error, including a key
    /// supplied by `new_key`. A concurrent insert after the check may still cause `Duplicate`.
    /// Like the insert path of `save`, this runs in one transaction; see `save` for its failures.
    pub async fn insert(&self, am: E::ActiveModel) -> Result<E::Model, RepoError> {
        let am = Checked::new(self.ctx, am, WriteMode::Add)?;
        self.write(async |repo| repo.insert_row(am, &KnownRefs::default()).await)
            .await
    }

    /// Updates the existing row with this primary key, using the edit checks and hooks of
    /// [`Self::save`]. Returns `NotFound` if the row is missing or outside `row_access(Edit)`. As
    /// there, values equal to the current row are left out, and nothing is written if none differ.
    ///
    /// Leave the primary key in `changes` unset or supply the same key. A different key,
    /// even an `Unchanged` one, returns `ManagedColumn`. To update only while the row meets a
    /// condition, use [`Self::save_if`].
    pub async fn update(&self, id: Key<D>, changes: E::ActiveModel) -> Result<E::Model, RepoError> {
        let changes = Checked::new(self.ctx, changes, WriteMode::Edit)?;
        changes.check_key(&id)?;
        self.write(async |repo| repo.update_row(id, changes, None).await)
            .await
    }

    /// Updates a row like the update path of [`Self::save`], only if the row meets `condition`.
    ///
    /// `condition` is a SeaORM condition on this Entity's columns, such as
    /// `Column::Version.eq(3)` or `Column::Status.eq("draft")`. It is ANDed to `row_access(Edit)`,
    /// so it never widens what can be updated.
    ///
    /// Updates only: a `NotSet` primary key is a `Usage` error before the DB is touched; it
    /// never inserts. Order: registration and `ManagedColumn`, `can(Edit)`, then the row is read
    /// under `row_access(Edit)`, soft delete and `before_find` (`NotFound` if missing),
    /// `can_write` per column (`Forbidden`), then `condition` is checked (`Conflict` if it does
    /// not hold), even when no column changes. The rest is the update path of `save`: values equal
    /// to the current row are left out, and if any differ, `before_save`, validation, `modified`,
    /// `after_save` and observers follow.
    ///
    /// `condition` is also in the `WHERE` of the UPDATE. If it no longer holds by then, because
    /// another connection or a hook of this save changed the row, or if the row was deleted, that is
    /// a `Conflict` too, and nothing is overwritten; only then have `before_save` and the validation
    /// already run. A `Conflict` changes nothing. On MySQL, a subquery in `condition` that reads the
    /// table being updated is a `Db` error; check such a rule in `before_save`. SQLx must also report
    /// the rows matched, as it does unless `found_rows(false)` is set.
    ///
    /// If no value differs, nothing is written: `condition` is then checked only when the row is
    /// read, and may no longer hold at the commit. Two transactions can both pass it and both
    /// commit. For an edit that changes only the children, read the row with
    /// `Find::lock_exclusive` first and compare it, or put a version column that always changes in
    /// `am`.
    ///
    /// Runs in one transaction as `save`; see there for SQLite.
    ///
    /// ```text
    /// let changes = products::ActiveModel {
    ///     id: Set(42),
    ///     price: Set(200),
    ///     version: Set(expected + 1),
    ///     ..Default::default()
    /// };
    /// let saved = repo.save_if(changes, products::Column::Version.eq(expected)).await?;
    /// ```
    pub async fn save_if(
        &self,
        am: E::ActiveModel,
        condition: impl IntoCondition,
    ) -> Result<E::Model, RepoError> {
        registered_dome::<D>(self.ctx)?;
        if matches!(am.get(primary_column::<D>()), ActiveValue::NotSet) {
            return Err(RepoError::usage("save_if only supports updates"));
        }
        let am = Checked::new(self.ctx, am, WriteMode::Edit)?;
        let id = am.key()?;
        let condition = condition.into_condition();
        self.write(async |repo| repo.update_row(id, am, Some(condition)).await)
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
    /// Always omits `hidden` columns and applies `can_read`. Contained associations are nested. Wrap
    /// a bare Model with `Loaded::from`. Returns one value per row, in order.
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
    /// only its children changed (a `save_if` on the old `modified` then fails).
    ///
    /// It does not refuse a concurrent edit: two transactions can both touch the row. To refuse one,
    /// read the parent with `Find::lock_exclusive` first in the same transaction and compare its
    /// `modified`.
    ///
    /// Checks `can(Edit)` and reads the row under `row_access(Edit)` (`NotFound` if missing); skips
    /// `can_write` and `validate`. Writes nothing when there is no `modified` column.
    ///
    /// Like `save`, it runs in one transaction, or joins the one it is called in; see `save` for
    /// its failures.
    pub async fn touch(&self, id: Key<D>) -> Result<E::Model, RepoError> {
        self.write(async |repo| repo.touch_row(id).await).await
    }

    /// Deletes a row, depending on its lifecycle.
    ///
    /// - `SoftDelete`: `can(Delete)`, reads under `row_access(Delete)` and `before_find`
    ///   (`NotFound` if missing), `before_delete` (which may refuse the row), then sets
    ///   `is_active = FALSE` and `modified`.
    /// - `HardDelete`: the same checks, then deletes the row.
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
    /// No row is locked, as in `save`, so a child can be added after `before_delete` counted them.
    /// Where that matters, read the parent with `Find::lock_exclusive` first in the same
    /// transaction, both here and where children are added. A row that another connection deleted
    /// after it was read is `NotFound`.
    ///
    /// Runs in one transaction, so an `Err` from `after_delete` or an observer leaves no change.
    /// Inside a transaction it joins it and fails it on an `Err`, `Restricted` included, like
    /// `save`. On SQLite it waits for another connection, or fails, like `save`.
    pub async fn delete(&self, id: Key<D>) -> Result<(), RepoError> {
        self.write(async |repo| repo.remove_row(id, Removal::Delete).await)
            .await
    }

    /// Physically deletes the row whatever the table lifecycle, including soft-deleted rows.
    ///
    /// Checks run as in `delete` (`can(Delete)`, `row_access(Delete)` and `before_find`, then
    /// `before_delete`), but without the soft-delete filter. Like a hard `delete`, it neither looks
    /// for nor changes children and join rows, and returns `Restricted` if a foreign key constraint
    /// of the database stops it. Delete hooks and observers run with `ChangeKind::Delete`. Runs in
    /// one transaction as `delete`; see `save` for its failures.
    pub async fn purge(&self, id: Key<D>) -> Result<(), RepoError> {
        self.write(async |repo| repo.remove_row(id, Removal::Purge).await)
            .await
    }

    /// Puts a soft-deleted row back and returns it. `Find::only_deleted` lists the deleted rows.
    ///
    /// Needs `can(Delete)`, as `delete` does. Reads the row under `row_access(Delete)` and
    /// `before_find` (`NotFound` if missing, and also if it is not deleted), then runs
    /// `before_restore`, which may refuse the row, and checks the unique groups: values another row
    /// has taken since are a `Validation` with the code `unique`. Then it sets `is_active = TRUE`
    /// and `modified`, and runs `after_restore` and the observers. A row that another connection
    /// restored or purged after it was read is `NotFound`. On a Dome without soft delete it is a
    /// `Usage` error, before anything is read.
    ///
    /// No other column changes, so the save hooks, `validate` and the check of the belongsTo
    /// targets do not run. Children are neither looked for nor changed, as in `delete`: to restore
    /// those a delete hook deleted, do it in `after_restore`.
    ///
    /// Runs in one transaction as `delete`; see `save` for its failures.
    ///
    /// ```text
    /// let order = ctx.repo::<OrdersDome>().restore(42).await?;
    /// ```
    pub async fn restore(&self, id: Key<D>) -> Result<E::Model, RepoError> {
        deleted_flag::<D>(self.ctx)?;
        self.write(async |repo| repo.restore_row(id).await).await
    }
}

fn key_of<D: Dome>(row: &ModelOf<D>) -> Result<Key<D>, RepoError> {
    row_key::<D>(row).ok_or_else(|| RepoError::usage("the row has no id"))
}

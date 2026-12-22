//! `Repo`, the entry point for reading, saving and deleting rows through a Dome.

use std::any::Any;
use std::collections::HashSet;
use std::marker::PhantomData;
use std::sync::Arc;

use sea_orm::sea_query::IntoCondition;
use sea_orm::{ActiveModelTrait, ActiveValue, Condition, DbErr, QueryFilter, Value};

use super::before_find::run_before_find;
use super::guard::{Guard, authorize, registered, scoped_condition};
use super::{Find, FindOptions, Loaded, RepoEntity, RepoError};
use crate::association::util::check_key;
use crate::association::{LoadQuery, Loadable};
use crate::context::Context;
use crate::dome::Dome;
use crate::key::{Key, RowId};
use crate::policy::resolve as policy_resolve;
use crate::policy::{Action, ColumnAccess};

mod checks;
mod delete;
mod notify;
mod save;

/// The name of a belongsTo and a value of its foreign key.
type Reference = (&'static str, RowId);

/// Reads and writes the rows of Dome `D`'s Entity through its permissions. Created by
/// `ctx.repo::<D>()`.
///
/// - Read: `get`, `get_detail`, `find`, `load`, `load_where`, `to_json`.
/// - Write: `save`, `insert`, `update`, `save_if`, `touch`, `delete`, `purge`.
/// - Associations, each operation chosen by the caller: `has_many`, `has_one`, `belongs_to`,
///   `belongs_to_many`. Run several in one transaction begun with `Context::begin`.
/// - Authorization: `check`, `can`, `column_access`.
/// - Modes: `option` passes a value to `before_find`.
pub struct Repo<'c, D: Dome> {
    ctx: &'c Context,
    // Ties `D` to the `Repo`. `fn() -> D` keeps `Send`/`Sync` independent of `D`.
    _dome: PhantomData<fn() -> D>,
    // Set only when saving from request data; `None` skips Warning checks.
    accepted_warnings: Option<Vec<String>>,
    // Set only while one association operation adds its rows: references it has already checked,
    // which a save does not check again.
    known_refs: Option<Arc<HashSet<Reference>>>,
    options: FindOptions,
}

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: RepoEntity,
{
    pub(crate) fn new(ctx: &'c Context) -> Self {
        Self {
            ctx,
            _dome: PhantomData,
            accepted_warnings: None,
            known_refs: None,
            options: FindOptions::default(),
        }
    }

    /// Passes a value to `before_find`, looked up by type. It reaches `get`, the reads before
    /// updates and deletes, and any `find` made from this `Repo`.
    ///
    /// The reads before updates include the parent row read by the association operations and
    /// `save_patch`. Associated rows (children, belongsTo targets, join rows and many-to-many
    /// targets) are read through their own Dome without these values.
    pub fn option<T: Any + Send + Sync>(mut self, value: T) -> Self {
        self.options.insert(value);
        self
    }

    pub(crate) fn find_options(&self) -> &FindOptions {
        &self.options
    }

    pub(crate) fn with_find_options(self, options: FindOptions) -> Self {
        Self { options, ..self }
    }

    pub(crate) fn with_context<'t>(&self, ctx: &'t Context) -> Repo<'t, D> {
        Repo {
            ctx,
            _dome: PhantomData,
            accepted_warnings: self.accepted_warnings.clone(),
            known_refs: self.known_refs.clone(),
            options: self.options.clone(),
        }
    }

    // The conditions a row must meet to be read for `action`: `row_access`, soft delete unless
    // `only_active` is false, and `before_find`.
    pub(super) async fn row_condition(
        &self,
        guard: &Guard<D>,
        action: Action,
        only_active: bool,
    ) -> Result<Condition, RepoError> {
        let scope = scoped_condition(self.ctx, guard, action, only_active).await?;
        let found = run_before_find::<D>(self.ctx, &guard.dome, action, &self.options, true)
            .await?
            .condition;
        Ok(Condition::all().add(scope).add(found))
    }

    pub(crate) fn accepting_warnings(self, accepted: Vec<String>) -> Self {
        Self {
            accepted_warnings: Some(accepted),
            ..self
        }
    }

    pub(crate) fn with_known_refs(self, known: HashSet<Reference>) -> Self {
        Self {
            known_refs: Some(Arc::new(known)),
            ..self
        }
    }

    /// Returns the Context, so `Loadable::load` can read targets in the same Context.
    pub fn context(&self) -> &'c Context {
        self.ctx
    }

    /// Starts a query. The permissions are checked when `all` or `count` runs.
    pub fn find(&self) -> Find<'c, D> {
        Find {
            ctx: self.ctx,
            condition: Condition::all(),
            orders: Vec::new(),
            limit: None,
            offset: None,
            options: self.options.clone(),
            primary: true,
            relations: Vec::new(),
            aggregated: Vec::new(),
            relation_error: None,
            drop_found_orders: false,
            lock: None,
        }
    }

    /// Returns one row, checking `can(View)` and `row_access(View)` (and `is_active = TRUE` for
    /// soft delete).
    ///
    /// Returns `Forbidden` (`Unauthenticated` if not logged in) without permission, and `NotFound`
    /// for a missing or deleted row or one outside `row_access(View)`.
    pub async fn get(&self, id: Key<D>) -> Result<E::Model, RepoError> {
        let guard = authorize::<D>(self.ctx, Action::View).await?;
        let condition = self.row_condition(&guard, Action::View, true).await?;
        let model = E::find_by_id(id)
            .filter(condition)
            .one(self.ctx.repo_conn().await?.db())
            .await?
            .ok_or(RepoError::NotFound)?;
        Ok(model)
    }

    /// Reads one row like `get` and contains the associations of `Dome::default_contain`.
    pub async fn get_detail(&self, id: Key<D>) -> Result<super::Loaded<E::Model>, RepoError> {
        let column = crate::association::primary_column::<D>();
        self.find()
            .filter(sea_orm::ColumnTrait::eq(&column, id))
            .contain_default()
            .all()
            .await?
            .into_iter()
            .next()
            .ok_or(RepoError::NotFound)
    }

    /// Loads an association for `rows`, reading the targets with one `IN` query for every 30,000
    /// keys. The targets of a many-to-many with an order (`sort`, `finder` or `load_where`) are
    /// read in one query, which fails if the database does not take that many values.
    ///
    /// belongsTo returns target id to model (rows with a null foreign key are skipped); hasMany and
    /// many-to-many return parent id to `Vec` in the target's default order. Targets are read
    /// through their own Dome, so its `can(View)`, `row_access` and soft delete apply (inactive
    /// `Activatable` rows are read). Returns `Db` if the declaration does not match the registry.
    /// Returns an empty map without a query if `rows` is empty. For belongsTo, the foreign key
    /// column must be readable (`Forbidden` otherwise).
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
        association.load(self, rows, query(LoadQuery::new())).await
    }

    /// Inserts or updates a row and returns the saved row. A `NotSet` primary key inserts; `Set` or
    /// `Unchanged` updates.
    ///
    /// Columns written are `Set` and `Unchanged` on insert, and `Set` only on update. Returns
    /// `ManagedColumn` first if a managed column (`created`, `modified`, or `is_active` of soft
    /// delete) is written. A `NotSet` `is_active` of an `Activatable` Entity is set to TRUE.
    ///
    /// - Insert: `can(Add)`, then `can_write` per column (`Forbidden`), `before_save` and the
    ///   validation. Sets the primary key (`new_key`), `created` and `modified` unless
    ///   `before_save` wrote them, and, for soft delete, `is_active` before the write.
    /// - Update: `can(Edit)`, then reads and locks the current row under `row_access(Edit)`, soft
    ///   delete and `before_find` (`NotFound` if missing), then `can_write` per `Set` column
    ///   (primary key excluded). Without `Set` columns it returns the current row and calls neither
    ///   the hooks nor the validation; otherwise it runs `before_save` and the validation, then
    ///   sets `modified` unless `before_save` set it. `created` changes only if `before_save` sets
    ///   it.
    ///
    /// The validation sees the values after `before_save`: `Dome::validate`, belongsTo targets
    /// (`invalid_ref`, without any association `finder`), unique groups and string keys. Errors are returned together as
    /// `Validation` and nothing is written. For a caller-chosen primary key on insert, use
    /// `insert`.
    ///
    /// After the write, `after_save` and the observers run. It all runs in one transaction (a
    /// savepoint inside one), so an `Err` from `after_save` or an observer leaves no change. A
    /// failed save inside a transaction rolls back only its savepoint, and the outer transaction
    /// can go on unless it was lost (see `Context::begin`).
    ///
    /// The row lock of an update holds until the transaction ends. SQLite has no row lock: a save
    /// outside a transaction, or in one from `Context::begin_immediate`, waits for another
    /// connection that is writing (up to the busy timeout). In one from `Context::begin` the write
    /// follows the reads, so if another connection writes in between, the save fails at once with
    /// `Db` (`database is locked`). Retry the whole transaction then.
    pub async fn save(&self, am: E::ActiveModel) -> Result<E::Model, RepoError> {
        registered::<D>(self.ctx)?;
        let tx = self.ctx.begin_write().await?;
        let result = self.with_context(&tx).save_without_transaction(am).await;
        tx.finish(result).await
    }

    /// Inserts a row even with a caller-supplied primary key, such as a string one. When the key
    /// is `NotSet`, `new_key` or AUTO_INCREMENT supplies it; without either it is `required`.
    /// String keys must be nonempty (`required`) and fit their declared length (`max_length`).
    /// A string primary key already in use is a `unique` validation error, including a key
    /// supplied by `new_key`. A concurrent insert after the check may still cause `Duplicate`.
    /// Like the insert path of `save`, this runs in one transaction; see `save` for its failures.
    pub async fn insert(&self, am: E::ActiveModel) -> Result<E::Model, RepoError> {
        registered::<D>(self.ctx)?;
        let tx = self.ctx.begin_write().await?;
        let result = self.with_context(&tx).save_row(am, None, true).await;
        tx.finish(result).await
    }

    /// Updates the existing row with this primary key, using the edit checks and hooks of
    /// [`Self::save`]. Returns `NotFound` if the row is missing or outside `row_access(Edit)`.
    ///
    /// Leave the primary key in `changes` unset or supply the same key. A different key,
    /// even an `Unchanged` one, returns `ManagedColumn`. To update only while the row meets a
    /// condition, use [`Self::save_if`].
    pub async fn update(
        &self,
        id: Key<D>,
        mut changes: E::ActiveModel,
    ) -> Result<E::Model, RepoError> {
        let pk = crate::association::primary_column::<D>();
        let key: Value = id.into();
        check_key::<D>(&changes, &key)?;
        if matches!(changes.get(pk), ActiveValue::NotSet) {
            changes.try_set(pk, key)?;
        }
        self.save(changes).await
    }

    /// Updates a row like the update path of [`Self::save`], only if the row meets `condition`.
    ///
    /// `condition` is a SeaORM condition on this Entity's columns, such as
    /// `Column::Version.eq(3)` or `Column::Status.eq("draft")`. It is ANDed to `row_access(Edit)`,
    /// so it never widens what can be updated.
    ///
    /// Updates only: a `NotSet` primary key is a `Db(Custom)` error before the DB is touched; it
    /// never inserts. Order: registration and `ManagedColumn`, `can(Edit)`, then the row is read
    /// under `row_access(Edit)`, soft delete and `before_find` with `SELECT … FOR UPDATE`
    /// (`NotFound` if missing), `can_write` per column (`Forbidden`), then `condition` is
    /// checked against the locked row in the same transaction (`Conflict` if it does not hold),
    /// even when no column changes. The rest is the update path of `save`: `before_save`,
    /// validation, `modified`, `after_save` and observers. A `Conflict` changes nothing and runs
    /// no hook.
    ///
    /// Runs in one transaction as `save`. The row lock holds until that transaction ends, so
    /// another `save_if` of the same row waits for it, then checks its own condition against the
    /// committed row. SQLite has no row lock, but there too the later save waits, except in a
    /// transaction from `Context::begin`: it then fails with `Db` (`database is locked`) instead,
    /// and never overwrites.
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
        registered::<D>(self.ctx)?;
        if matches!(
            am.get(crate::association::primary_column::<D>()),
            ActiveValue::NotSet
        ) {
            return Err(DbErr::Custom("save_if only supports updates".to_string()).into());
        }
        let condition = condition.into_condition();
        let tx = self.ctx.begin_write().await?;
        let result = self
            .with_context(&tx)
            .save_row(am, Some(condition), false)
            .await;
        tx.finish(result).await
    }

    /// Checks only registration and `can(action)`, and marks the request as authorized.
    ///
    /// For operations that read or write no row, such as a "new" form.
    pub async fn check(&self, action: Action) -> Result<(), RepoError> {
        authorize::<D>(self.ctx, action).await?;
        Ok(())
    }

    /// Returns whether `action` is allowed in this Context (`Dome::can`), e.g. to show a button.
    ///
    /// Does not mark the request as authorized. Returns `NotRegistered` if the Dome is not
    /// registered.
    pub async fn can(&self, action: Action) -> Result<bool, RepoError> {
        let dome = registered::<D>(self.ctx)?;
        policy_resolve::can(self.ctx, &*dome, action).await
    }

    /// Returns the readable and writable columns and the per-row hiding conditions
    /// (`Dome::column_access`), without checking `can`.
    ///
    /// Does not mark the request as authorized. Returns `NotRegistered` if the Dome is not
    /// registered.
    pub async fn column_access(&self) -> Result<Arc<ColumnAccess<E>>, RepoError> {
        let dome = registered::<D>(self.ctx)?;
        policy_resolve::column_access(self.ctx, &*dome).await
    }

    /// Converts rows to JSON as the current Identity may see them.
    ///
    /// Always omits `hidden` columns and applies `can_read` and `read_scope`. Contained
    /// associations are nested, with `_label` on target rows (not the top row). Wrap a bare Model
    /// with `Loaded::from`. Returns one value per row, in order.
    ///
    /// The readable virtual fields of each row, also of contained rows and `_joinData`, are
    /// computed one after another and follow the columns; hidden ones are not computed. A `value`
    /// error is returned.
    pub async fn to_json(
        &self,
        rows: &[Loaded<E::Model>],
    ) -> Result<Vec<serde_json::Value>, RepoError> {
        crate::json::loaded_to_json::<D>(self.ctx, rows).await
    }

    /// Converts one row like `to_json`.
    pub async fn to_json_one(
        &self,
        row: &Loaded<E::Model>,
    ) -> Result<serde_json::Value, RepoError> {
        let mut rows =
            crate::json::loaded_to_json::<D>(self.ctx, std::slice::from_ref(row)).await?;
        rows.pop()
            .ok_or_else(|| DbErr::Custom("to_json_one: no result".to_string()).into())
    }

    /// Sets `modified` to now and returns the updated row, so that the parent shows a change after
    /// only its children changed (a `save_if` on the old `modified` then fails).
    ///
    /// Checks `can(Edit)` and reads the row under `row_access(Edit)` (`NotFound` if missing); skips
    /// `can_write` and `validate`. Writes nothing when there is no `modified` column.
    ///
    /// Like `save`, it runs in one transaction (a savepoint inside one) and locks the row until
    /// that transaction ends; see `save` for its failures.
    pub async fn touch(&self, id: Key<D>) -> Result<E::Model, RepoError> {
        registered::<D>(self.ctx)?;
        let tx = self.ctx.begin_write().await?;
        let result = self.with_context(&tx).touch_without_transaction(id).await;
        tx.finish(result).await
    }

    /// Deletes a row, depending on its lifecycle.
    ///
    /// - `Activatable`: never deletes; returns `NotDeletable` before any check or read. Set
    ///   `is_active` to false with `save` instead.
    /// - `SoftDelete`: `can(Delete)`, reads under `row_access(Delete)` and `before_find`
    ///   (`NotFound` if missing), `before_delete` (which may refuse the row with `Forbidden`),
    ///   checks the references, then sets `is_active = FALSE` and `modified`.
    /// - `HardDelete`: the same checks, then deletes the row.
    ///
    /// `after_delete` and the observers run after the delete. Children and join rows are never
    /// changed. If a row of a registered hasMany, hasOne or
    /// many-to-many still refers to this one, it returns `Restricted` with the association name
    /// and deletes nothing. A soft delete counts the rows that are not soft-deleted, inactive
    /// `Activatable` rows included; a hard delete counts soft-deleted rows too. Associations that
    /// share the binding column, the child or join table and its foreign key are checked once,
    /// under the first registered name. Neither `filter`, `finder` nor any permission narrows the
    /// check. To delete or detach those rows first, do it in the same transaction:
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
    /// The row is read with `SELECT … FOR UPDATE` before the references are checked, so an
    /// association operation that adds a child to the row commits before they are read.
    ///
    /// Runs in one transaction (a savepoint inside one), so an `Err` from `after_delete` or an
    /// observer leaves no change. A failed delete inside a transaction rolls back only its
    /// savepoint, and the outer transaction can go on unless it was lost (see
    /// `Context::begin`). On SQLite it waits for another connection, or fails, like `save`.
    pub async fn delete(&self, id: Key<D>) -> Result<(), RepoError> {
        registered::<D>(self.ctx)?;
        let tx = self.ctx.begin_write().await?;
        let result = self
            .with_context(&tx)
            .remove_without_transaction(id, false)
            .await;
        tx.finish(result).await
    }

    /// Physically deletes the row whatever the table lifecycle, including soft-deleted rows and
    /// `Activatable` rows that `delete` refuses.
    ///
    /// Checks run as in `delete` (`can(Delete)`, `row_access(Delete)` and `before_find`, then
    /// `before_delete`), but without the active-flag filter. Like a hard `delete`, it changes no
    /// child or join row and returns `Restricted` while any row refers to this one, soft-deleted
    /// rows included. Delete hooks and observers run with `ChangeKind::Delete`. Runs in one
    /// transaction as `delete`; see `save` for its failures.
    pub async fn purge(&self, id: Key<D>) -> Result<(), RepoError> {
        registered::<D>(self.ctx)?;
        let tx = self.ctx.begin_write().await?;
        let result = self
            .with_context(&tx)
            .remove_without_transaction(id, true)
            .await;
        tx.finish(result).await
    }
}

//! `RepoHandle`, the entry point for reading, saving and deleting rows through the Policy.

use std::any::Any;
use std::marker::PhantomData;
use std::sync::Arc;

use sea_orm::sea_query::IntoCondition;
use sea_orm::{
    ActiveModelTrait, ActiveValue, Condition, DbErr, IdenStatic, IntoActiveModel, QueryFilter,
    Value,
};

use super::before_find::run_before_find;
use super::guard::{authorize, base_condition, registered};
use super::{Find, FindOptions, GuardedRepo, Loaded, RepoEntity, RepoError};
use crate::association::{LoadQuery, Loadable};
use crate::clock;
use crate::context::Context;
use crate::key::Key;
use crate::meta::column_named;
use crate::policy::resolve as policy_resolve;
use crate::policy::{Action, ColumnAccess};

mod checks;
mod delete;
mod notify;
mod save;

/// Reads and writes the rows of Repo `R`'s Entity through its Policy. Created by `ctx.repo::<R>()`.
///
/// - Read: `get`, `get_detail`, `find`, `load`, `load_where`, `to_json`.
/// - Write: `save`, `insert`, `update`, `save_if`, `touch`, `delete`, `purge`.
/// - Associations, each operation chosen by the caller: `has_many`, `has_one`, `belongs_to`,
///   `belongs_to_many`, `edit_relations` and `insert_relations` for several in one edit, and
///   `begin_delete` to release the references to a row before deleting it.
/// - Authorization: `check`, `can`, `columns`.
/// - Modes: `unchecked` skips the Policy; `option` passes a value to `before_find`.
pub struct RepoHandle<'c, R: GuardedRepo> {
    ctx: &'c Context,
    // Ties `R` to the handle. `fn() -> R` keeps `Send`/`Sync` independent of `R`.
    _repo: PhantomData<fn() -> R>,
    unchecked: bool,
    // Set only when saving from request data; `None` skips Warning checks.
    accepted_warnings: Option<Vec<String>>,
    options: FindOptions,
}

impl<'c, R, E> RepoHandle<'c, R>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
{
    pub(crate) fn new(ctx: &'c Context) -> Self {
        Self {
            ctx,
            _repo: PhantomData,
            unchecked: false,
            accepted_warnings: None,
            options: FindOptions::default(),
        }
    }

    /// Passes a value to `before_find`, looked up by type. It reaches `get`, the reads before
    /// updates and deletes, and any `find` made from this handle.
    ///
    /// The reads before updates include the parent row read by `edit_relations`, `begin_delete`,
    /// the association operations and `save_patch`. Associated rows (children, belongsTo targets,
    /// join rows and many-to-many targets) are read through their own Repo without these values.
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

    pub(crate) fn with_context<'t>(&self, ctx: &'t Context) -> RepoHandle<'t, R> {
        RepoHandle {
            ctx,
            _repo: PhantomData,
            unchecked: self.unchecked,
            accepted_warnings: self.accepted_warnings.clone(),
            options: self.options.clone(),
        }
    }

    pub(super) async fn before_find_condition(
        &self,
        ctx: &Context,
        repo: &R,
        action: Action,
    ) -> Result<Condition, RepoError> {
        Ok(run_before_find::<R>(ctx, repo, action, &self.options, true)
            .await?
            .condition)
    }

    pub(crate) fn accepting_warnings(self, accepted: Vec<String>) -> Self {
        Self {
            accepted_warnings: Some(accepted),
            ..self
        }
    }

    /// Returns a handle that skips the Policy checks, for login, seeds and batches.
    ///
    /// Skips `can`, `scope`, `can_write`, `can_add`, `can_edit` and `can_delete`, but still
    /// requires the Repo to be registered (`NotRegistered`) and marks the request as authorized.
    /// Soft-delete conditions, `created`/`modified` handling, `ManagedColumn` checks and the delete
    /// behavior per lifecycle apply as usual. `find()` inherits the mode.
    pub fn unchecked(self) -> Self {
        Self {
            unchecked: true,
            ..self
        }
    }

    /// Returns the Context, so `Loadable::load` can read targets in the same mode as
    /// `is_unchecked`.
    pub fn context(&self) -> &'c Context {
        self.ctx
    }

    /// Returns whether this handle is in `unchecked` mode.
    pub fn is_unchecked(&self) -> bool {
        self.unchecked
    }

    /// Starts a query. The Policy is checked when `all` or `count` runs.
    pub fn find(&self) -> Find<'c, R> {
        Find {
            ctx: self.ctx,
            unchecked: self.unchecked,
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

    /// Returns one row, checking `can(View)` and `scope(View)` (and `is_active = TRUE` for soft
    /// delete).
    ///
    /// Returns `Forbidden` (`Unauthenticated` if not logged in) without permission, and `NotFound`
    /// for a missing, out-of-scope or deleted row.
    pub async fn get(&self, id: Key<R>) -> Result<E::Model, RepoError> {
        let guard = authorize::<R>(self.ctx, Action::View, self.unchecked).await?;
        let condition = base_condition(self.ctx, &guard, Action::View).await?;
        let found = self
            .before_find_condition(self.ctx, &guard.repo, Action::View)
            .await?;
        let model = E::find_by_id(id)
            .filter(condition)
            .filter(found)
            .one(self.ctx.repo_conn().await?.db())
            .await?
            .ok_or(RepoError::NotFound)?;
        Ok(model)
    }

    /// Reads one row like `get` and contains the associations of `default_contain`.
    pub async fn get_detail(&self, id: Key<R>) -> Result<super::Loaded<E::Model>, RepoError> {
        let column = crate::association::primary_column::<R>();
        self.find()
            .filter(sea_orm::ColumnTrait::eq(&column, id))
            .contain_default()
            .all()
            .await?
            .into_iter()
            .next()
            .ok_or(RepoError::NotFound)
    }

    /// Loads an association for `rows`, reading the targets with one `IN` query.
    ///
    /// belongsTo returns target id to model (rows with a null foreign key are skipped); hasMany and
    /// many-to-many return parent id to `Vec` in the target's default order. Targets are read
    /// through their own Repo, so its `can(View)`, scope and soft delete apply (inactive
    /// `Activatable` rows are read). Returns `Forbidden` if `can_contain` is false, and `Db` if the
    /// declaration does not match the registry. Returns an empty map without a query if `rows` is
    /// empty. `unchecked` also applies to the targets. The foreign key's `can_read` is not checked.
    ///
    /// ```text
    /// let orders = ctx.repo::<OrdersRepo>().find().filter(..).all().await?;
    /// let items: HashMap<Key<OrdersRepo>, Vec<order_items::Model>> =
    ///     ctx.repo::<OrdersRepo>().load(&orders, OrdersRepo::ITEMS).await?;
    /// ```
    pub async fn load<A: Loadable<R>>(
        &self,
        rows: &[E::Model],
        association: A,
    ) -> Result<A::Output, RepoError> {
        self.load_where(rows, association, |q| q).await
    }

    /// Like `load`, with conditions and ordering on the targets built by the closure.
    ///
    /// The target's Policy and the `IN` condition cannot be removed; conditions are ANDed. There is
    /// no `limit`. Order is the given ordering, then the target's default.
    ///
    /// - hasMany: orders each parent's children.
    /// - belongsTo: the result is a map, so ordering is ignored.
    /// - many-to-many: the join table gets no conditions. Without ordering, each parent's targets
    ///   follow the join table; with it, the target read order. Targets that do not match are
    ///   omitted.
    ///
    /// ```text
    /// let items = ctx.repo::<OrdersRepo>().load_where(&orders, OrdersRepo::ITEMS, |q| {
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
        A: Loadable<R>,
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
    /// - Insert: `can(Add)`, then `can_write` per column, then `can_add`; `Forbidden` on failure.
    ///   Sets `created`, `modified` and, for soft delete, `is_active`.
    /// - Update: `can(Edit)`, then reads the current row under `scope(Edit)` (`NotFound` if
    ///   missing), then `can_write` per `Set` column (primary key excluded) and `can_edit`.
    ///   Without `Set` columns it writes nothing and returns the current row; otherwise it sets
    ///   `modified`.
    ///
    /// `Repo::validate` runs after `can_add`/`can_edit`, also when `unchecked`, and belongsTo
    /// targets are checked with `invalid_ref` (skipped when `unchecked`). Errors are returned
    /// together as `Validation`. For a caller-chosen primary key on insert, use `insert`.
    ///
    /// Runs in one transaction (a savepoint inside one), so an `Err` from `after_save` or an
    /// observer leaves no change. A failed save inside a transaction rolls back only its
    /// savepoint, and the outer transaction can go on unless it was lost (see `Context::begin`).
    ///
    /// On SQLite the write follows the reads, so if another connection writes in between, the save
    /// fails at once with `Db` (`database is locked`) instead of waiting. Retry it, or the whole
    /// transaction it is in.
    pub async fn save(&self, am: E::ActiveModel) -> Result<E::Model, RepoError> {
        registered::<R>(self.ctx)?;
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
        registered::<R>(self.ctx)?;
        let tx = self.ctx.begin_write().await?;
        let result = self.with_context(&tx).save_row(am, None, true).await;
        tx.finish(result).await
    }

    /// Updates the existing row with this primary key, using the edit checks and hooks of
    /// [`Self::save`]. Returns `NotFound` if the row is missing or outside the edit scope.
    ///
    /// Leave the primary key in `changes` unset or supply the same key. A different key,
    /// even an `Unchanged` one, returns `ManagedColumn`. To update only while the row meets a
    /// condition, use [`Self::save_if`].
    pub async fn update(
        &self,
        id: Key<R>,
        mut changes: E::ActiveModel,
    ) -> Result<E::Model, RepoError> {
        let pk = crate::association::primary_column::<R>();
        let key: Value = id.into();
        match changes.get(pk).into_value() {
            Some(value) if value != key => {
                return Err(RepoError::ManagedColumn(pk.as_str().to_string()));
            }
            None => changes.try_set(pk, key)?,
            Some(_) => {}
        }
        self.save(changes).await
    }

    /// Updates a row like the update path of [`Self::save`], only if the row meets `condition`.
    ///
    /// `condition` is a SeaORM condition on this Entity's columns, such as
    /// `Column::Version.eq(3)` or `Column::Status.eq("draft")`. It is ANDed to the edit scope,
    /// so it never widens what can be updated, and `unchecked` keeps it.
    ///
    /// Updates only: a `NotSet` primary key is a `Db(Custom)` error before the DB is touched; it
    /// never inserts. Order: registration and `ManagedColumn`, `can(Edit)`, then the row is read
    /// under `scope(Edit)`, soft delete and `before_find` with `SELECT … FOR UPDATE` (`NotFound`
    /// if missing), `can_write` per column and `can_edit` (`Forbidden`), then `condition` is
    /// checked against the locked row in the same transaction (`Conflict` if it does not hold),
    /// even when no column changes. The rest is the update path of `save`: rules, validation,
    /// hooks, `modified`, observers and the commit hook. A `Conflict` changes nothing and runs no
    /// hook.
    ///
    /// Runs in one transaction as `save`. The row lock holds until that transaction ends, so on
    /// MySQL and PostgreSQL another `save_if` of the same row waits for it, then checks its own
    /// condition against the committed row. SQLite has no row lock: the later save fails with
    /// `Db` (`database is locked`) instead, and never overwrites.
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
        registered::<R>(self.ctx)?;
        if matches!(
            am.get(crate::association::primary_column::<R>()),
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
    /// For operations that read or write no row, such as a "new" form. Returns `Ok` when
    /// `unchecked`.
    pub async fn check(&self, action: Action) -> Result<(), RepoError> {
        authorize::<R>(self.ctx, action, self.unchecked).await?;
        Ok(())
    }

    /// Returns whether `action` is allowed in this Context (`TablePolicy::can`), e.g. to show a
    /// button.
    ///
    /// Does not mark the request as authorized. Returns true when `unchecked` and `NotRegistered`
    /// if the Repo is not registered.
    pub async fn can(&self, action: Action) -> Result<bool, RepoError> {
        let repo = registered::<R>(self.ctx)?;
        if self.unchecked {
            return Ok(true);
        }
        policy_resolve::can(self.ctx, &*repo, action).await
    }

    /// Returns the readable and writable columns and the per-row hiding conditions
    /// (`TablePolicy::columns`), without checking `can`. All columns when `unchecked`.
    pub async fn columns(&self) -> Result<Arc<ColumnAccess<E>>, RepoError> {
        let repo = registered::<R>(self.ctx)?;
        if self.unchecked {
            return Ok(Arc::new(ColumnAccess::all()));
        }
        policy_resolve::columns(self.ctx, &*repo).await
    }

    /// Converts rows to JSON as the current Identity may see them.
    ///
    /// Always omits `hidden` columns and applies `can_read` and `read_scope`. Contained
    /// associations are nested, with `_label` on target rows (not the top row). Wrap a bare Model
    /// with `Loaded::from`. Output columns follow the Identity even when `unchecked`. Returns one
    /// value per row, in order.
    pub async fn to_json(
        &self,
        rows: &[Loaded<E::Model>],
    ) -> Result<Vec<serde_json::Value>, RepoError> {
        crate::json::loaded_to_json::<R>(self.ctx, rows).await
    }

    /// Converts one row like `to_json`.
    pub async fn to_json_one(
        &self,
        row: &Loaded<E::Model>,
    ) -> Result<serde_json::Value, RepoError> {
        let mut rows =
            crate::json::loaded_to_json::<R>(self.ctx, std::slice::from_ref(row)).await?;
        rows.pop()
            .ok_or_else(|| DbErr::Custom("to_json_one: no result".to_string()).into())
    }

    /// Sets `modified` to now and returns the updated row, so that the parent shows a change after
    /// only its children changed (a `save_if` on the old `modified` then fails).
    ///
    /// Checks `can(Edit)` and reads the row under `scope(Edit)` (`NotFound` if missing); skips
    /// `can_write` and `validate`. Writes nothing when there is no `modified` column.
    pub async fn touch(&self, id: Key<R>) -> Result<E::Model, RepoError> {
        let guard = authorize::<R>(self.ctx, Action::Edit, self.unchecked).await?;
        let modified = self
            .ctx
            .registry()
            .registered_meta::<R>()?
            .modified_column
            .and_then(column_named::<E>);
        let condition = base_condition(self.ctx, &guard, Action::Edit).await?;
        let found = self
            .before_find_condition(self.ctx, &guard.repo, Action::Edit)
            .await?;
        // Keep the read and update together, after the Policy and before_find can call other Repos.
        let conn = self.ctx.repo_conn().await?;
        let before = E::find_by_id(id)
            .filter(condition)
            .filter(found)
            .one(conn.db())
            .await?
            .ok_or(RepoError::NotFound)?;
        let Some(modified) = modified else {
            return Ok(before);
        };
        let mut am = before.into_active_model();
        am.try_set(modified, Value::from(clock::now()))?;
        Ok(am.update(conn.db()).await?)
    }

    /// Deletes a row, depending on its lifecycle.
    ///
    /// - `Activatable`: never deletes; returns `NotDeletable` before any check or read. Set
    ///   `is_active` to false with `save` instead.
    /// - `SoftDelete`: `can(Delete)`, reads under `scope(Delete)` and `before_find` (`NotFound` if
    ///   missing), `can_delete` (`Forbidden`), `before_delete`, then sets `is_active = FALSE` and
    ///   `modified`.
    /// - `HardDelete`: the same checks, then deletes the row.
    ///
    /// Children and join rows are never changed. If a row of a registered hasMany, hasOne or
    /// many-to-many still refers to this one, it returns `Restricted` with the association name
    /// and deletes nothing. A soft delete counts the rows that are not soft-deleted, inactive
    /// `Activatable` rows included; a hard delete counts soft-deleted rows too. Associations that
    /// share the binding column, the child or join table and its foreign key are checked once,
    /// under the first registered name. Neither `filter`, `finder` nor any Policy narrows the
    /// check. To delete or detach those rows first, use `begin_delete`.
    ///
    /// The row is read with `SELECT … FOR UPDATE` before the references are checked, so an edit
    /// that adds a child to the row commits before they are read.
    ///
    /// Runs in one transaction (a savepoint inside one), so an `Err` from `after_delete` or an
    /// observer leaves no change. A failed delete inside a transaction rolls back only its
    /// savepoint, and the outer transaction can go on unless it was lost (see
    /// `Context::begin`). On SQLite it can fail like `save`. Commit hooks run after the outermost
    /// commit.
    pub async fn delete(&self, id: Key<R>) -> Result<(), RepoError> {
        registered::<R>(self.ctx)?;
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
    /// Checks run as in `delete` (`can(Delete)`, `scope(Delete)` and `before_find`, `can_delete`),
    /// but without the active-flag filter. Like a hard `delete`, it changes no child or join row
    /// and returns `Restricted` while any row refers to this one, soft-deleted rows included.
    /// Delete hooks and observers run with `ChangeKind::Delete`. Runs in one transaction as
    /// `delete`; see `save` for its failures.
    pub async fn purge(&self, id: Key<R>) -> Result<(), RepoError> {
        registered::<R>(self.ctx)?;
        let tx = self.ctx.begin_write().await?;
        let result = self
            .with_context(&tx)
            .remove_without_transaction(id, true)
            .await;
        tx.finish(result).await
    }
}

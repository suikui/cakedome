//! `Find`, a query builder that checks the permissions when `all` or `count` runs.

use std::any::Any;
use std::sync::Arc;

use sea_orm::sea_query::{IntoCondition, LockType, SelectStatement};
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DbBackend, EntityTrait, Order, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, QueryTrait, Select,
};

use super::before_find::run_before_find;
use super::guard::{authorize, base_condition};
use super::{FindOptions, RepoEntity, RepoError};
use crate::association::util::ColumnOf;
use crate::association::{
    Arity, Association, HasManyOf, HasOf, Loadable, primary_column, registered,
};
use crate::context::Context;
use crate::dome::Dome;
use crate::key::RowKey;
use crate::policy::Action;

/// A query over a Dome's rows, created by `Repo::find`.
///
/// Nothing is read until `all` or `count`, which check `can(View)` and add `row_access(View)` (and
/// `is_active = TRUE` for soft delete). Callers cannot remove those conditions.
///
/// ```text
/// let rows = ctx.repo::<CustomersDome>()
///     .find()
///     .filter(customers::Column::Name.contains("a"))
///     .order_by_asc(customers::Column::Name)
///     .all()
///     .await?;
/// ```
///
/// `has`, `has_where` and `doesnt_have` keep the rows by the rows of an association:
///
/// ```text
/// let with_items = ctx.repo::<OrdersDome>()
///     .find()
///     .has(OrdersDome::ITEMS)
///     .all()
///     .await?;
/// let with_item_a = ctx.repo::<OrdersDome>()
///     .find()
///     .has_where(OrdersDome::ITEMS, order_items::Column::Name.eq("a"))
///     .count()
///     .await?;
/// let untagged = ctx.repo::<OrdersDome>()
///     .find()
///     .doesnt_have(OrdersDome::TAGS)
///     .all()
///     .await?;
/// ```
///
/// `with_count` and `with_exists` read the number of rows of an association per row:
///
/// ```text
/// let rows = ctx.repo::<OrdersDome>()
///     .find()
///     .with_count(OrdersDome::ITEMS)
///     .all()
///     .await?;
/// let items = rows[0].count(OrdersDome::ITEMS)?;
/// ```
pub struct Find<'c, D: Dome> {
    pub(super) ctx: &'c Context,
    pub(super) condition: Condition,
    pub(super) orders: Vec<(ColumnOf<D>, Order)>,
    pub(super) limit: Option<u64>,
    pub(super) offset: Option<u64>,
    pub(super) options: FindOptions,
    pub(super) primary: bool,
    pub(super) relations: Vec<RelationMatch>,
    /// Associations of `with_count` and `with_exists`, whose `usable` is checked after `authorize`.
    pub(super) aggregated: Vec<Arc<dyn Association>>,
    /// The first lookup error of `has`, `has_where`, `doesnt_have`, `with_count` or `with_exists`,
    /// returned when the query runs.
    pub(super) relation_error: Option<RepoError>,
    /// Set by `Chunks`, whose pages follow the primary key only.
    pub(super) drop_found_orders: bool,
    pub(super) lock: Option<RowLock>,
}

#[derive(Clone, Copy)]
pub(super) enum RowLock {
    // `SELECT … FOR UPDATE` (SeaORM adds nothing on SQLite).
    Exclusive,
    // `shared_lock` of the connection's database.
    Shared,
}

impl RowLock {
    fn on(self, backend: DbBackend) -> Option<LockType> {
        match self {
            Self::Exclusive => Some(LockType::Update),
            Self::Shared => shared_lock(backend),
        }
    }
}

/// The shared row lock for reading a row that another row is about to refer to: as strong as the
/// database's own foreign key check takes. PostgreSQL's `FOR KEY SHARE` lets updates of the other
/// columns go on; MySQL has only `FOR SHARE` (sea-query would write `FOR KEY SHARE` there too,
/// which MySQL does not parse); SQLite has no row lock.
fn shared_lock(backend: DbBackend) -> Option<LockType> {
    match backend {
        DbBackend::Postgres => Some(LockType::KeyShare),
        DbBackend::MySql => Some(LockType::Share),
        _ => None,
    }
}

/// The row lock for reading a row that is about to be updated: as strong as the UPDATE itself
/// takes. PostgreSQL's `FOR NO KEY UPDATE` does not wait for the shared lock (`FOR KEY SHARE`) of a
/// save whose row refers to this one, as `FOR UPDATE` would.
pub(crate) fn update_lock(backend: DbBackend) -> Option<LockType> {
    match backend {
        DbBackend::Postgres => Some(LockType::NoKeyUpdate),
        DbBackend::MySql => Some(LockType::Update),
        _ => None,
    }
}

// Reads the rows of `select` with the shared lock of the connection's database.
pub(crate) async fn all_shared<E: EntityTrait>(
    ctx: &Context,
    mut select: Select<E>,
) -> Result<Vec<E::Model>, RepoError> {
    let conn = ctx.repo_conn().await?;
    if let Some(lock) = shared_lock(conn.db().get_database_backend()) {
        select = select.lock(lock);
    }
    Ok(select.all(conn.db()).await?)
}

#[derive(Clone)]
pub(super) struct RelationMatch {
    association: Arc<dyn Association>,
    condition: Condition,
    exists: bool,
}

impl<'c, D, E> Find<'c, D>
where
    D: Dome<Entity = E>,
    E: RepoEntity,
{
    /// Adds a condition with AND.
    pub fn filter(mut self, condition: impl IntoCondition) -> Self {
        self.condition = self.condition.add(condition.into_condition());
        self
    }

    /// Adds an ordering, in the order added. Anything other than `Desc` is treated as ascending.
    pub fn order_by(mut self, column: E::Column, order: Order) -> Self {
        let order = match order {
            Order::Desc => Order::Desc,
            _ => Order::Asc,
        };
        self.orders.push((column, order));
        self
    }

    /// Adds an ascending ordering.
    pub fn order_by_asc(self, column: E::Column) -> Self {
        self.order_by(column, Order::Asc)
    }

    /// Adds a descending ordering.
    pub fn order_by_desc(self, column: E::Column) -> Self {
        self.order_by(column, Order::Desc)
    }

    /// Passes a value to `before_find`, looked up by type. A value of the same type is replaced.
    pub fn option<T: Any + Send + Sync>(mut self, value: T) -> Self {
        self.options.insert(value);
        self
    }

    /// Marks this as a read of an association target, so `before_find` gets `primary = false`.
    pub fn for_association(mut self) -> Self {
        self.primary = false;
        self
    }

    /// Reads the rows with an exclusive row lock, for checks a service makes before writing them.
    ///
    /// Use it inside a transaction from `Context::begin`, with the `Repo` of that transaction:
    /// outside one, the lock is released when the statement ends. On PostgreSQL and MySQL the
    /// read is `SELECT … FOR UPDATE`, and other transactions that lock or update the rows wait
    /// until this one ends. SQLite has no row lock: nothing is locked, and a write that races
    /// another connection fails at the write with `Db` (`database is locked`). A transaction begun
    /// with `Context::begin_immediate` waits for the other connection instead.
    ///
    /// Only the rows of this Dome that `all` returns are locked, also after `contain`,
    /// `contain_default`, `with_count`, `with_exists` and in each page of `chunk_by_id`. The
    /// contained associations and the counts are read without the lock, and `count` and
    /// `subquery` ignore it.
    ///
    /// ```text
    /// let tx = ctx.begin().await?;
    /// let rows = tx
    ///     .repo::<ProductsDome>()
    ///     .find()
    ///     .filter(products::Column::Id.eq(42))
    ///     .lock_exclusive()
    ///     .all()
    ///     .await?;
    /// // check the rows, then save them through `tx`
    /// tx.commit().await?;
    /// ```
    pub fn lock_exclusive(mut self) -> Self {
        self.lock = Some(RowLock::Exclusive);
        self
    }

    pub(crate) fn lock_shared(mut self) -> Self {
        self.lock = Some(RowLock::Shared);
        self
    }

    /// Limits the number of rows.
    pub fn limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Skips rows, for paging. Used by `all` only, not `count`.
    pub fn offset(mut self, offset: u64) -> Self {
        self.offset = Some(offset);
        self
    }

    /// Keeps the rows that have at least one row of `association`.
    ///
    /// Uses the association registered on this Dome under the same name, which must have the same
    /// type; otherwise `all`, `count` and `subquery` fail with `RepoError::Db`. They fail with
    /// `Forbidden` before reading any row if the association is not `usable`.
    pub fn has<A: Loadable<D> + Association>(self, association: A) -> Self {
        self.matching(association, Condition::all(), true)
    }

    /// Same as `has`, counting only the target rows that meet `condition`, in addition to the
    /// registered association `filter` and `finder`.
    pub fn has_where<A: Loadable<D> + Association>(
        self,
        association: A,
        condition: impl IntoCondition,
    ) -> Self {
        self.matching(association, condition.into_condition(), true)
    }

    /// Keeps the rows that have no row of `association`, with the same checks as `has`.
    ///
    /// A row is kept when its own column or the foreign key of a child row is NULL.
    pub fn doesnt_have<A: Loadable<D> + Association>(self, association: A) -> Self {
        self.matching(association, Condition::all(), false)
    }

    fn matching<A: Association>(
        mut self,
        association: A,
        condition: Condition,
        exists: bool,
    ) -> Self {
        match registered::<D, A>(self.ctx, association.name()) {
            Ok(association) => self.relations.push(RelationMatch {
                association,
                condition,
                exists,
            }),
            Err(error) => {
                self.relation_error.get_or_insert(error);
            }
        }
        self
    }

    /// Returns the matching rows. Fails with `Forbidden` or `Unauthenticated` without `can(View)`.
    pub async fn all(self) -> Result<Vec<E::Model>, RepoError> {
        let ctx = self.ctx;
        let (limit, offset, lock) = (self.limit, self.offset, self.lock);
        let (mut select, orders) = self.select().await?;
        for (column, order) in orders {
            select = select.order_by(column, order);
        }
        let conn = ctx.repo_conn().await?;
        let backend = conn.db().get_database_backend();
        if let Some(limit) = limit {
            select = select.limit(limit);
        } else if offset.is_some() && backend != DbBackend::Postgres {
            // MySQL and SQLite accept no OFFSET without a LIMIT.
            select = select.limit(i64::MAX as u64);
        }
        if let Some(offset) = offset {
            select = select.offset(offset);
        }
        if let Some(lock) = lock.and_then(|lock| lock.on(backend)) {
            select = select.lock(lock);
        }
        let rows = select.all(conn.db()).await;
        if rows.is_err() && lock.is_some() {
            ctx.note_failed_lock().await;
        }
        Ok(rows?)
    }

    /// Reads with `association` contained. Set conditions, ordering and limits before this.
    pub fn contain<A: super::Containable<D>>(self, association: A) -> super::FindWith<'c, D> {
        super::FindWith::new(self).contain(association)
    }

    /// Reads with the associations of `Dome::default_contain` contained; `contain` can add more.
    pub fn contain_default(self) -> super::FindWith<'c, D> {
        super::FindWith::new(self).contain_default()
    }

    /// Reads the rows `size` at a time in ascending primary key order; the same as
    /// `FindWith::chunk_by_id` without `contain`.
    pub fn chunk_by_id(self, size: u64) -> Result<super::Chunks<'c, D>, RepoError> {
        super::FindWith::new(self).chunk_by_id(size)
    }

    /// Copies the query for a page of `Chunks`. `relation_error` is not copied: `chunk_by_id` has
    /// already returned it.
    pub(super) fn duplicate(&self) -> Self {
        Self {
            ctx: self.ctx,
            condition: self.condition.clone(),
            orders: self.orders.clone(),
            limit: self.limit,
            offset: self.offset,
            options: self.options.clone(),
            primary: self.primary,
            relations: self.relations.clone(),
            aggregated: self.aggregated.clone(),
            relation_error: None,
            drop_found_orders: self.drop_found_orders,
            lock: self.lock,
        }
    }

    /// Reads with the number of rows of the hasMany `association` per row, for `Loaded::count`.
    ///
    /// Uses the association registered on this Dome under the same name and type (otherwise
    /// `RepoError::Db`). Before reading any row, `all` fails with `Forbidden` if the association is
    /// not `usable`. The children are counted with their `row_access`, soft delete, `before_find`
    /// and the association `filter` and `finder`, in one statement per association for every
    /// 30,000 rows. A child belongs to a row when the DB finds their key columns equal, as in
    /// `has`.
    /// These statements are apart from that of the rows, so read inside `Context::begin_with` when
    /// both must see the same point in time.
    pub fn with_count<T: Dome, K: RowKey>(
        self,
        association: HasManyOf<D, T, K>,
    ) -> super::FindWith<'c, D> {
        super::FindWith::new(self).with_count(association)
    }

    /// Reads whether each row has a row of the hasMany or hasOne `association`, for
    /// `Loaded::exists`. Checked and read like `with_count`; with both on one association, one
    /// statement serves the two.
    pub fn with_exists<T: Dome, K: RowKey, C: Arity>(
        self,
        association: HasOf<D, T, K, C>,
    ) -> super::FindWith<'c, D> {
        super::FindWith::new(self).with_exists(association)
    }

    /// Counts the matching rows, under the same conditions as `all`.
    pub async fn count(self) -> Result<u64, RepoError> {
        let ctx = self.ctx;
        let (select, _) = self.select().await?;
        Ok(select.count(ctx.repo_conn().await?.db()).await?)
    }

    /// Builds `SELECT column FROM E WHERE row_access AND soft delete AND filter` without running
    /// it.
    ///
    /// Checks `can(View)` like `all`. Ordering, limit and offset are ignored. Used for
    /// `column IN (subquery)` filters across associations.
    pub async fn subquery(self, column: E::Column) -> Result<SelectStatement, RepoError> {
        let (select, _) = self.select().await?;
        Ok(select.select_only().column(column).into_query())
    }

    /// Checks `can(View)` and builds the select with `row_access`, soft delete, `before_find` and
    /// association conditions. Returns it with the orders, the caller's first.
    async fn select(self) -> Result<(Select<E>, Vec<(E::Column, Order)>), RepoError> {
        if let Some(error) = self.relation_error {
            return Err(error);
        }
        let guard = authorize::<D>(self.ctx, Action::View).await?;
        for association in &self.aggregated {
            if !association.usable(self.ctx).await? {
                return Err(RepoError::Forbidden);
            }
        }
        let base = base_condition(self.ctx, &guard, Action::View).await?;
        let found = run_before_find::<D>(
            self.ctx,
            &guard.dome,
            Action::View,
            &self.options,
            self.primary,
        )
        .await?;
        let mut select = E::find()
            .filter(base)
            .filter(self.condition)
            .filter(found.condition);
        for relation in self.relations {
            select = select.filter(Self::relation_condition(self.ctx, relation).await?);
        }
        let found_orders = if self.drop_found_orders {
            Vec::new()
        } else {
            found.orders
        };
        let orders = self.orders.into_iter().chain(found_orders).collect();
        Ok((select, orders))
    }

    async fn relation_condition(
        ctx: &Context,
        relation: RelationMatch,
    ) -> Result<Condition, RepoError> {
        let RelationMatch {
            association,
            condition,
            exists,
        } = relation;
        if !association.usable(ctx).await? {
            return Err(RepoError::Forbidden);
        }
        let matching = association.matching_condition(ctx, condition).await?;
        if exists {
            return Ok(matching);
        }
        // NOT IN over the child's foreign key would drop every row once the subquery yields a
        // NULL, so the matching rows are selected by their own primary key instead.
        let key = primary_column::<D>();
        let matched = E::find()
            .select_only()
            .column(key)
            .filter(matching)
            .into_query();
        Ok(Condition::all().add(key.not_in_subquery(matched)))
    }
}

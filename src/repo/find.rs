//! `Find`, a query builder that checks the permissions when `all` or `count` runs.

use std::any::Any;
use std::sync::Arc;

use sea_orm::sea_query::{IntoCondition, SelectStatement};
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DbBackend, EntityTrait, Order, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, QueryTrait, Select,
};

use super::before_find::run_before_find;
use super::guard::{DeletedRows, Guard, authorize, deleted_flag, scoped_condition};
use super::{FindOptions, RepoError};
use crate::association::{Association, Loadable, registered_association, require_usable};
use crate::context::Context;
use crate::dome::{Dome, DomeEntity};
use crate::policy::Action;
use crate::row::primary_column;

/// A query over a Dome's rows, created by `Repo::find`.
///
/// Nothing is read until `all` or `count`, which check `can(View)` and add `row_access(View)`.
/// Callers cannot remove that condition. For soft delete they also leave out the deleted rows,
/// unless `with_deleted` or `only_deleted` asks for them.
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
///
/// `R` is what `all` returns: Models for `Plain`, and `Loaded` rows for `Contained`, which
/// `contain`, `contain_default`, `with_count` and `with_exists` change it to. The other methods are
/// the same for both, so they can be called before or after those.
pub struct Find<'c, D: Dome, R = Plain> {
    pub(super) query: FindState<'c, D::Entity>,
    /// The first lookup error of `has`, `has_where`, `doesnt_have`, `with_count` or `with_exists`,
    /// returned when the query runs.
    pub(super) error: Option<RepoError>,
    pub(super) read: R,
}

/// `Find::all` returns the Models.
pub struct Plain;

/// What a `Find` reads, whatever `all` returns.
#[derive(Clone)]
pub(super) struct FindState<'c, E: EntityTrait> {
    pub(super) ctx: &'c Context,
    condition: Condition,
    pub(super) orders: Vec<(E::Column, Order)>,
    pub(super) limit: Option<u64>,
    pub(super) offset: Option<u64>,
    options: FindOptions,
    primary: bool,
    relations: Vec<RelationMatch>,
    /// Associations of `with_count` and `with_exists`, whose `usable` is checked after `authorize`.
    pub(super) aggregated: Vec<Arc<dyn Association>>,
    /// Set by `Chunks`, whose pages follow the primary key only.
    pub(super) drop_found_orders: bool,
    lock: bool,
    deleted: DeletedRows,
}

#[derive(Clone)]
struct RelationMatch {
    association: Arc<dyn Association>,
    condition: Condition,
    exists: bool,
}

impl<'c, D, E> Find<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    pub(super) fn new(ctx: &'c Context, options: FindOptions) -> Self {
        Self {
            query: FindState {
                ctx,
                condition: Condition::all(),
                orders: Vec::new(),
                limit: None,
                offset: None,
                options,
                primary: true,
                relations: Vec::new(),
                aggregated: Vec::new(),
                drop_found_orders: false,
                lock: false,
                deleted: DeletedRows::Without,
            },
            error: None,
            read: Plain,
        }
    }

    /// Returns the matching rows. Fails with `Forbidden` without `can(View)`.
    pub async fn all(self) -> Result<Vec<E::Model>, RepoError> {
        let FindState {
            ctx,
            limit,
            offset,
            lock,
            ..
        } = self.query;
        let (mut select, orders) = self.select().await?;
        for (column, order) in orders {
            select = select.order_by(column, order);
        }
        let conn = ctx.repo_conn().await?;
        let backend = conn.get_database_backend();
        if let Some(limit) = limit {
            select = select.limit(limit);
        } else if offset.is_some() && backend != DbBackend::Postgres {
            // MySQL and SQLite accept no OFFSET without a LIMIT.
            select = select.limit(i64::MAX as u64);
        }
        if let Some(offset) = offset {
            select = select.offset(offset);
        }
        if lock {
            select = select.lock_exclusive();
        }
        Ok(select.all(&conn).await?)
    }

    /// Returns the first of the rows `all` would return, or `None` if there is none.
    ///
    /// Reads one row, whatever `limit` is set. Which one is up to the database unless `order_by` or
    /// `before_find` gives an order.
    pub async fn first(self) -> Result<Option<E::Model>, RepoError> {
        Ok(self.limit(1).all().await?.pop())
    }
}

impl<'c, D, E, R> Find<'c, D, R>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    /// Adds a condition with AND.
    pub fn filter(mut self, condition: impl IntoCondition) -> Self {
        self.query.condition = self.query.condition.add(condition.into_condition());
        self
    }

    /// Adds an ordering, in the order added. Anything other than `Desc` is treated as ascending.
    pub fn order_by(mut self, column: E::Column, order: Order) -> Self {
        let order = match order {
            Order::Desc => Order::Desc,
            _ => Order::Asc,
        };
        self.query.orders.push((column, order));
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
        self.query.options.insert(value);
        self
    }

    /// Marks this as a read of an association target, so `before_find` gets `primary = false`.
    pub(crate) fn for_association(mut self) -> Self {
        self.query.primary = false;
        self
    }

    /// Reads the rows with an exclusive row lock, for checks made before writing them.
    ///
    /// Use it inside a transaction from `Context::begin`, with the `Repo` of that transaction:
    /// outside one, the lock is released when the statement ends. On PostgreSQL and MySQL the
    /// read is `SELECT … FOR UPDATE`, and other transactions that lock or update the rows wait
    /// until this one ends. SQLite has no row lock: nothing is locked, and a write that races
    /// another connection fails at the write with `Db` (`database is locked`). A transaction begun
    /// with `Context::begin_immediate` waits for the other connection instead.
    ///
    /// cakedome locks no row on its own; this is how to keep other transactions from changing the
    /// rows. In a hook such as `before_save`, use the `ctx` it is given and go by the rows read
    /// here: its `before` was read earlier, without the lock.
    ///
    /// Only the rows of this Dome that `all` returns are locked, also with `contain`,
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
        self.query.lock = true;
        self
    }

    /// Reads the soft-deleted rows as well.
    ///
    /// Only the soft delete condition is left out: `can(View)`, `row_access(View)` and
    /// `before_find` apply as in any read. It is left out for this table only: contained rows,
    /// counted children and the rows `has` looks for are still those that are not deleted.
    ///
    /// Of `with_deleted` and `only_deleted`, the last call wins. On a Dome without soft delete, the
    /// query fails with `Usage` when it runs, before anything is read.
    ///
    /// ```text
    /// let orders = ctx.repo::<OrdersDome>();
    /// let all = orders.find().with_deleted().all().await?;
    /// let trash = orders.find().only_deleted().all().await?;
    /// ```
    pub fn with_deleted(mut self) -> Self {
        self.query.deleted = DeletedRows::With;
        self
    }

    /// Reads only the soft-deleted rows, which `Repo::restore` can put back. The rest is as in
    /// `with_deleted`.
    pub fn only_deleted(mut self) -> Self {
        self.query.deleted = DeletedRows::Only;
        self
    }

    /// Limits the number of rows.
    pub fn limit(mut self, limit: u64) -> Self {
        self.query.limit = Some(limit);
        self
    }

    /// Skips rows, for paging. Used by `all` and `first`, not `count`.
    pub fn offset(mut self, offset: u64) -> Self {
        self.query.offset = Some(offset);
        self
    }

    /// Keeps the rows that have at least one row of `association`.
    ///
    /// Uses the association registered on this Dome under the same name, which must have the same
    /// type; otherwise `all`, `count` and `subquery` fail with `RepoError::Usage`. They fail with
    /// `Forbidden` before reading any row if the association is not usable (see
    /// `Dome::column_access`).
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
        match registered_association::<D, A>(self.query.ctx, association.name()) {
            Ok(association) => self.query.relations.push(RelationMatch {
                association,
                condition,
                exists,
            }),
            Err(error) => {
                self.error.get_or_insert(error);
            }
        }
        self
    }

    /// Counts the matching rows, under the same conditions as `all`.
    ///
    /// Ordering, `limit`, `offset` and `lock_exclusive` are ignored. After `contain` and the like,
    /// the associations are not read.
    pub async fn count(self) -> Result<u64, RepoError> {
        let ctx = self.query.ctx;
        let (select, _) = self.select().await?;
        Ok(select.count(&ctx.repo_conn().await?).await?)
    }

    /// Builds `SELECT column FROM E WHERE row_access AND soft delete AND filter` without running
    /// it.
    ///
    /// Checks `can(View)` like `all`, and `with_deleted` and `only_deleted` change the soft delete
    /// condition as they do there. Ordering, `limit`, `offset` and `lock_exclusive` are ignored,
    /// and after `contain` and the like, the associations are not read. Used for
    /// `column IN (subquery)` filters across associations.
    pub async fn subquery(self, column: E::Column) -> Result<SelectStatement, RepoError> {
        let (select, _) = self.select().await?;
        Ok(select.select_only().column(column).into_query())
    }

    // `can(View)`, after the mistakes that the calls on this `Find` have shown.
    pub(super) async fn authorize(&mut self) -> Result<Guard<D>, RepoError> {
        if let Some(error) = self.error.take() {
            return Err(error);
        }
        if self.query.deleted != DeletedRows::Without {
            deleted_flag::<D>(self.query.ctx)?;
        }
        authorize::<D>(self.query.ctx, Action::View).await
    }

    /// Checks `can(View)` and builds the select with `row_access`, soft delete, `before_find` and
    /// association conditions. Returns it with the orders, the caller's first.
    async fn select(mut self) -> Result<(Select<E>, Vec<(E::Column, Order)>), RepoError> {
        let guard = self.authorize().await?;
        let query = self.query;
        for association in &query.aggregated {
            require_usable(query.ctx, &**association).await?;
        }
        let base = scoped_condition(query.ctx, &guard, Action::View, query.deleted).await?;
        let found = run_before_find::<D>(
            query.ctx,
            &guard.dome,
            Action::View,
            &query.options,
            query.primary,
        )
        .await?;
        let mut select = E::find()
            .filter(base)
            .filter(query.condition)
            .filter(found.condition);
        for relation in query.relations {
            select = select.filter(Self::relation_condition(query.ctx, relation).await?);
        }
        let found_orders = if query.drop_found_orders {
            Vec::new()
        } else {
            found.orders
        };
        let orders = query.orders.into_iter().chain(found_orders).collect();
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
        require_usable(ctx, &*association).await?;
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

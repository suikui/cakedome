//! `Find`, a query builder that checks the permissions when it runs.

use std::any::Any;
use std::sync::Arc;

use sea_orm::sea_query::{IntoCondition, SelectStatement};
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DbBackend, EntityTrait, Order, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, QueryTrait, Select,
};

use super::before_find::run_before_find;
use super::contain::{ErasedContain, all_declared, attach_contains, require_all_usable};
use super::default_contain::{check_not_contained, default_paths, usable_contains};
use super::guard::{
    DeletedRows, Guard, authorize, deleted_flag, registered_dome, scoped_condition,
};
use super::order::{OrderBy, OrderKey, direction};
use super::path_filter::{FoundFilter, check_count};
use super::{Chunks, FindOptions, Loaded, PathFilter, RepoError};
use crate::association::{Association, Loadable, ToOne, registered_association, require_usable};
use crate::context::Context;
use crate::dome::{Dome, DomeEntity};
use crate::policy::Action;
use crate::registry::DomeOps;
use crate::row::{ColumnOf, ModelOf};

mod attached;

use attached::{Attached, attach_aggregates};

/// A query over a Dome's rows, created by `Repo::find`.
///
/// Nothing is read until `all`, `first`, `count` or a page of `chunk_by_id`. They, `subquery` and
/// `into_select` check `can(View)` and add `row_access(View)`, a condition that callers cannot
/// remove. For soft delete they also leave out the deleted rows, unless `with_deleted` or
/// `only_deleted` asks for them.
///
/// The checks run in this order, and the first to fail is returned: mistakes in the code
/// (`NotRegistered`, `Usage`), a failed transaction (`Db`), `can(View)` of this Dome (`Forbidden`),
/// then whether the associations it reads, filters or orders by, nested ones included, are usable
/// (`Forbidden`), how many conditions `filter_path` has (`TooManyConditions`), and last what
/// `filter_path`, `order_by_path` and `contain_path` name (`UnknownPath`, also for a name that does not
/// exist, and `Usage` for one that `contain_path` shares with `contain`). Only after them do
/// `row_access` and `before_find` run and rows get read.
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
/// All of these must be met. `filter_path` takes a `PathFilter` instead, which joins such conditions with
/// "or" as well and gives the associations and columns by name, for those that a user chooses.
///
/// `order_by_related` orders the rows by a column of a belongsTo or hasOne target. `order_by_path`
/// takes the name of a column instead, for one that a user chooses or that is more than one association
/// away.
///
/// `contain` reads an association along with the rows, for `Loaded::related`. It does not change the
/// type of the `Find`, so what to read can be chosen in an `if`:
///
/// ```text
/// let mut find = ctx.repo::<OrdersDome>().find();
/// if with_items {
///     find = find.contain(OrdersDome::ITEMS);
/// }
/// let rows = find.all().await?;
/// ```
///
/// `contain_path` takes the names of the associations instead, for those that a user chooses.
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
/// The rows are `Loaded`, also when no association is read. A `Loaded` can be used like its Model;
/// `Loaded::into_model` gives the Model itself.
pub struct Find<'c, D: Dome> {
    pub(super) query: FindState<'c>,
    /// The first lookup error of `has`, `has_where`, `doesnt_have`, `order_by_related`, `with_count`
    /// or `with_exists`, returned when the query runs.
    pub(super) error: Option<RepoError>,
    pub(super) attached: Attached<D>,
}

/// Which rows a `Find` reads.
#[derive(Clone)]
pub(super) struct FindState<'c> {
    pub(super) ctx: &'c Context,
    condition: Condition,
    pub(super) orders: Vec<(OrderBy, Order)>,
    pub(super) limit: Option<u64>,
    pub(super) offset: Option<u64>,
    options: FindOptions,
    primary: bool,
    relations: Vec<RelationMatch>,
    /// Those of `filter_path`, their names not looked up yet.
    path_filters: Vec<PathFilter>,
    /// The associations of `relations`, `orders`, `with_count` and `with_exists`, for the check that
    /// they are usable.
    pub(super) used: Vec<Arc<dyn Association>>,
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
                path_filters: Vec::new(),
                used: Vec::new(),
                drop_found_orders: false,
                lock: false,
                deleted: DeletedRows::Without,
            },
            error: None,
            attached: Attached::none(),
        }
    }

    /// Returns the matching rows, each with the associations of `contain`, `contain_path` and
    /// `contain_default` and the counts of `with_count` and `with_exists`. Fails with `Forbidden`
    /// without `can(View)`.
    pub async fn all(self) -> Result<Vec<Loaded<E::Model>>, RepoError> {
        let Find {
            query,
            error,
            attached,
        } = self;
        let ctx = query.ctx;
        let cleared = query.clear(error, &attached).await?;
        let rows = query.rows(&cleared).await?;
        let mut rows: Vec<_> = rows.into_iter().map(Loaded::new).collect();
        if !rows.is_empty() {
            attach_contains(ctx, &cleared.contains, &mut rows).await?;
            attach_aggregates(ctx, &attached.aggregates, &mut rows).await?;
        }
        Ok(rows)
    }

    /// Returns the first of the rows `all` would return, or `None` if there is none.
    ///
    /// Reads one row, whatever `limit` is set, and the associations and counts of that row only.
    /// Which one is up to the database unless `order_by` or `before_find` gives an order.
    pub async fn first(self) -> Result<Option<Loaded<E::Model>>, RepoError> {
        Ok(self.limit(1).all().await?.pop())
    }

    /// Returns the rows of `all` as Models, without what `contain` and the like attach, for the reads
    /// inside cakedome.
    pub(crate) async fn models(self) -> Result<Vec<E::Model>, RepoError> {
        let cleared = self.query.clear::<D>(self.error, &Attached::none()).await?;
        self.query.rows(&cleared).await
    }

    /// `first`, as `models`.
    pub(crate) async fn first_model(self) -> Result<Option<E::Model>, RepoError> {
        Ok(self.limit(1).models().await?.pop())
    }

    /// Reads the rows `size` at a time in ascending primary key order, through `Chunks::next_page`.
    ///
    /// Each page is read like `all` (checks, `contain` and aggregates included) with
    /// `primary key > the last key read` (a key of several columns is compared column by column), the
    /// primary key order and `LIMIT size` added: keyset paging, so deleting rows already read does
    /// not shift the next page. The order `before_find` adds is not used; its conditions are.
    ///
    /// Returns `RepoError::Usage` if `size` is 0 or `order_by`, `limit` or `offset` is set, and the
    /// error of a wrong declaration given to `has`, `with_count` and the like.
    ///
    /// ```text
    /// let mut chunks = ctx.repo::<OrdersDome>()
    ///     .find()
    ///     .contain(OrdersDome::ITEMS)
    ///     .chunk_by_id(100)?;
    /// while let Some(page) = chunks.next_page().await? {
    ///     for order in &page {
    ///         // ...
    ///     }
    /// }
    /// ```
    pub fn chunk_by_id(self, size: u64) -> Result<Chunks<'c, D>, RepoError> {
        Chunks::new(self, size)
    }

    /// Adds a condition with AND.
    pub fn filter(mut self, condition: impl IntoCondition) -> Self {
        self.query.condition = self.query.condition.add(condition.into_condition());
        self
    }

    /// Adds an ordering, in the order added. Anything other than `Desc` is treated as ascending.
    pub fn order_by(mut self, column: E::Column, order: Order) -> Self {
        self.add_order(Vec::new(), column, order);
        self
    }

    fn add_order<C: ColumnTrait>(
        &mut self,
        associations: Vec<Arc<dyn Association>>,
        column: C,
        order: Order,
    ) {
        let key = OrderKey {
            associations,
            column: column.into_expr(),
        };
        self.query
            .orders
            .push((OrderBy::Key(key), direction(order)));
    }

    /// Adds an ascending ordering.
    pub fn order_by_asc(self, column: E::Column) -> Self {
        self.order_by(column, Order::Asc)
    }

    /// Adds a descending ordering.
    pub fn order_by_desc(self, column: E::Column) -> Self {
        self.order_by(column, Order::Desc)
    }

    /// Adds an ordering by a column of the target of a belongsTo or hasOne, along with those of
    /// `order_by` in the order added. Anything other than `Desc` is treated as ascending.
    ///
    /// ```text
    /// let rows = ctx.repo::<OrdersDome>()
    ///     .find()
    ///     .order_by_related(OrdersDome::CUSTOMER, customers::Column::Name, Order::Asc)
    ///     .order_by_desc(orders::Column::Id)
    ///     .all()
    ///     .await?;
    /// ```
    ///
    /// No row is dropped or repeated. A row without a target, or whose target is left out by its
    /// `row_access`, soft delete or `before_find` or by the association `filter` or `finder`, is
    /// ordered as NULL: in ascending order, last on PostgreSQL and first on MySQL and SQLite. Of
    /// several targets, the one that `contain` gives counts. The order of rows with the same value
    /// is up to the database unless an `order_by` after this one settles it.
    ///
    /// The association is checked as in `has`, with the same `Usage` and `Forbidden`, also by
    /// `count` and `subquery`, which ignore the order. A column that `Dome::column_access` hides is
    /// not refused: as in `has_where`, the code that calls this chooses the column.
    pub fn order_by_related<A: ToOne<D>>(
        mut self,
        association: A,
        column: ColumnOf<A::Target>,
        order: Order,
    ) -> Self {
        match registered_association::<D, A>(self.query.ctx, association.name()) {
            Ok(association) => {
                self.query.used.push(Arc::clone(&association));
                self.add_order(vec![association], column, order);
            }
            Err(error) => {
                self.error.get_or_insert(error);
            }
        }
        self
    }

    /// Adds an ordering by the column that `path` names, along with those of `order_by` and
    /// `order_by_related` in the order added. For a column that is only known while the program runs,
    /// such as one that a user chooses, and for one more than one association away. Anything other
    /// than `Desc` is treated as ascending.
    ///
    /// ```text
    /// let rows = ctx.repo::<OrderItemsDome>()
    ///     .find()
    ///     .order_by_path("order.customer.name", Order::Asc)
    ///     .order_by_path("name", Order::Asc)
    ///     .all()
    ///     .await?;
    /// ```
    ///
    /// The last name is that of the column in the JSON of a row, the same as in the `fields` of
    /// `Repo::schema`. The names before it are those of belongsTo and hasOne declarations, each on the
    /// Dome that the one before leads to, joined with `.`. Without any, the column is one of this Dome.
    ///
    /// **A column whose name has a `.` in it cannot be given**, such as one with
    /// `#[serde(rename = "owner.number")]`. The name is read as an association and its column: if there
    /// are such, the rows are ordered by that column, without an error. Use `order_by` for it.
    ///
    /// As in `order_by_related`, no row is dropped or repeated, and a row counts as NULL if, at any of
    /// the associations, it has no target or the target is left out.
    ///
    /// The path is looked up after `can(View)` of this Dome and before any row is read, also by `count`
    /// and `subquery`, which ignore the order. The query fails with `UnknownPath` if
    ///
    /// - a name is empty or does not exist, or the last one is that of an association or a virtual
    ///   field,
    /// - an association is a hasMany or many-to-many, which gives a row several targets, or is not
    ///   usable (see `Dome::column_access`),
    /// - the column is `DomeConfig::hidden`, or `Dome::column_access` hides it, or
    /// - there are more than 10 associations.
    ///
    /// `order_by_related` does not refuse a column that this user may not see. Here the user may have
    /// chosen the name, and the order of the rows would tell the values of the column. One that only
    /// `#[serde(skip_serializing)]` leaves out of the JSON is not refused: make a column whose values
    /// must not be known `hidden`.
    ///
    /// **Keep a list of the names that a user may choose in the application.** The database looks up a
    /// target for each association of the path, for all the rows that meet the conditions, whatever
    /// the `limit`.
    pub fn order_by_path(mut self, path: &str, order: Order) -> Self {
        self.query
            .orders
            .push((OrderBy::Path(path.to_string()), direction(order)));
        self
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
    /// here: its `before` was read earlier, without the lock. There too, the lock lasts until the save
    /// has ended only if the application began a transaction around the save.
    ///
    /// Only rows of this Dome are locked, also with `contain`, `contain_path`, `contain_default`,
    /// `with_count`, `with_exists` and in each page of `chunk_by_id`. The contained associations and
    /// the counts are read without the lock, and `count` and `subquery` ignore it.
    ///
    /// Rows that are not returned can be locked as well. PostgreSQL also locks those that `offset`
    /// skips. MySQL locks the rows that it reads to find the result: without an index for the order,
    /// also those that `limit` and `offset` leave out. In REPEATABLE READ, its default, these are also
    /// the ones that `offset` skips in the order of an index and, without an index for the conditions,
    /// those that a condition leaves out, `row_access` included. When you know the row, filter by its
    /// primary key.
    ///
    /// ```text
    /// let tx = ctx.begin().await?;
    /// let rows = tx
    ///     .repo::<ProductsDome>()
    ///     .find()
    ///     .filter(products::Column::Id.eq(42_i64))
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
    ///
    /// Two calls can be met by two different target rows. For a condition on a target of the target, or
    /// an "or" with other associations, use `filter_path`.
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

    /// Keeps the rows that meet `filter`, whose conditions are on columns and associations given by
    /// name, joined with "and" or "or". `PathFilter` tells what they mean, which names are refused and
    /// how many conditions a query takes.
    ///
    /// ```text
    /// // The orders without an item, and those of a customer called Yamada.
    /// let filter = PathFilter::any()
    ///     .doesnt_have("items", PathFilter::all())
    ///     .column("customer.name", |name| name.eq("Yamada"));
    /// let rows = ctx.repo::<OrdersDome>()
    ///     .find()
    ///     .filter_path(filter)
    ///     .all()
    ///     .await?;
    /// ```
    ///
    /// The other conditions of the query, a second `filter_path` too, must be met as well: an "or" in
    /// `filter` does not widen them. Too many conditions, those of all the `filter_path` together, fail
    /// with `TooManyConditions`, and a name that does not exist, or that this user may not use or see,
    /// with `UnknownPath`, both after `can(View)` of this Dome and before any row is read.
    pub fn filter_path(mut self, filter: PathFilter) -> Self {
        self.query.path_filters.push(filter);
        self
    }

    fn matching<A: Association>(
        mut self,
        association: A,
        condition: Condition,
        exists: bool,
    ) -> Self {
        match registered_association::<D, A>(self.query.ctx, association.name()) {
            Ok(association) => {
                self.query.used.push(Arc::clone(&association));
                self.query.relations.push(RelationMatch {
                    association,
                    condition,
                    exists,
                });
            }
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
        let select = self.into_select().await?;
        Ok(select.count(&ctx.repo_conn()?).await?)
    }

    /// Builds `SELECT column FROM E WHERE row_access AND soft delete AND filter` without running
    /// it.
    ///
    /// Checks `can(View)` like `all`, and `with_deleted` and `only_deleted` change the soft delete
    /// condition as they do there. Ordering, `limit`, `offset` and `lock_exclusive` are ignored,
    /// and after `contain` and the like, the associations are not read. Used for
    /// `column IN (subquery)` filters across associations.
    pub async fn subquery(self, column: E::Column) -> Result<SelectStatement, RepoError> {
        let select = self.into_select().await?;
        Ok(select.select_only().column(column).into_query())
    }

    /// Returns the matching rows as a `Select` of SeaORM, under the same conditions as `all`, for
    /// what `Find` does not do: sums and groups, a part of the columns, pages with a total.
    ///
    /// Checks `can(View)` like `all`. A `filter` added to the `Select` narrows the rows further and
    /// cannot widen them. Ordering, `limit`, `offset` and `lock_exclusive` are left out, as a
    /// `GROUP BY` takes no other order: write them on the `Select`. After `contain` and the like,
    /// the associations are not read.
    ///
    /// From here on, SeaORM runs the query. **The rows of a table you join are not narrowed by its
    /// Dome**: add the `Repo::scope` of that Dome, or for a table joined under another name, such as to
    /// itself, a condition on its primary key with `subquery`. `Dome::column_access` does not apply,
    /// as for the rows that `all` returns.
    ///
    /// ```text
    /// let per_customer: Vec<(i64, i64)> = orders
    ///     .find()
    ///     .into_select()
    ///     .await?
    ///     .select_only()
    ///     .column(orders::Column::CustomerId)
    ///     .column_as(orders::Column::Id.count(), "orders")
    ///     .group_by(orders::Column::CustomerId)
    ///     .into_tuple()
    ///     .all(&ctx.conn())
    ///     .await?;
    /// ```
    pub async fn into_select(self) -> Result<Select<E>, RepoError> {
        let cleared = self.query.clear::<D>(self.error, &Attached::none()).await?;
        Ok(self.query.select(&cleared).await?.0)
    }
}

/// Proof that the checks of a read have passed, which building its SQL takes. Only
/// `FindState::clear` makes one.
pub(super) struct Cleared<D: Dome> {
    guard: Guard<D>,
    /// What to attach to the rows: the associations of `contain`, then those of `contain_path` and
    /// the usable ones of `contain_default`.
    contains: Vec<Arc<dyn ErasedContain<D>>>,
    path_filters: Vec<FoundFilter>,
    /// The orders of the `Find`, those of `order_by_path` looked up.
    orders: Vec<(OrderKey, Order)>,
}

impl FindState<'_> {
    /// Makes the checks that come before `row_access`, in the order `Find` describes. `error` is
    /// that of the `Find`.
    pub(super) async fn clear<D: Dome>(
        &self,
        error: Option<RepoError>,
        attached: &Attached<D>,
    ) -> Result<Cleared<D>, RepoError> {
        let ctx = self.ctx;
        let defaults = self.declared(error, attached)?;
        let guard = authorize::<D>(ctx, Action::View).await?;
        for association in &self.used {
            require_usable(ctx, &**association).await?;
        }
        let mut contains = attached.contains.clone();
        require_all_usable(ctx, &contains).await?;
        check_count(&self.path_filters)?;
        let mut path_filters = Vec::with_capacity(self.path_filters.len());
        for filter in &self.path_filters {
            path_filters.push(filter.look_up::<D>(ctx).await?);
        }
        let mut orders = Vec::with_capacity(self.orders.len());
        for (by, order) in &self.orders {
            orders.push((by.key::<D>(ctx).await?, order.clone()));
        }
        for path in &attached.paths {
            check_not_contained(path, &attached.contains)?;
        }
        contains.extend(usable_contains(ctx, &attached.paths, &defaults).await?);
        Ok(Cleared {
            guard,
            contains,
            path_filters,
            orders,
        })
    }

    /// Returns the first mistake in the code, found without the DB and the permission methods.
    /// Without one, returns the paths of `Dome::default_contain`, if they are to be read. What is wrong
    /// with a name of `filter_path`, `order_by_path` or `contain_path` is left to `clear`: before the
    /// permissions, it would tell which names exist.
    fn declared<D: Dome>(
        &self,
        error: Option<RepoError>,
        attached: &Attached<D>,
    ) -> Result<Vec<&'static str>, RepoError> {
        if let Some(error) = error {
            return Err(error);
        }
        if self.deleted != DeletedRows::Without {
            deleted_flag::<D>(self.ctx)?;
        }
        registered_dome::<D>(self.ctx)?;
        let contains = &attached.contains;
        all_declared(self.ctx, contains)?;
        if attached.defaults {
            default_paths(self.ctx, contains)
        } else {
            Ok(Vec::new())
        }
    }

    /// Reads the rows that `all` returns.
    pub(super) async fn rows<D: Dome>(
        self,
        cleared: &Cleared<D>,
    ) -> Result<Vec<ModelOf<D>>, RepoError> {
        let FindState {
            ctx,
            limit,
            offset,
            lock,
            ..
        } = self;
        let (mut select, found_orders) = self.select(cleared).await?;
        for (key, order) in &cleared.orders {
            select = select.order_by(key.expr::<D>(ctx).await?, order.clone());
        }
        for (column, order) in found_orders {
            select = select.order_by(column, order);
        }
        let conn = ctx.repo_conn()?;
        let backend = conn.get_database_backend();
        // SQLite and PostgreSQL take signed integers, and sea-query-sqlx panics on a larger one.
        const MAX: u64 = i64::MAX as u64;
        if let Some(limit) = limit {
            select = select.limit(limit.min(MAX));
        } else if offset.is_some() && backend != DbBackend::Postgres {
            // MySQL and SQLite accept no OFFSET without a LIMIT.
            select = select.limit(MAX);
        }
        if let Some(offset) = offset {
            select = select.offset(offset.min(MAX));
        }
        if lock {
            select = select.lock_exclusive();
        }
        Ok(select.all(&conn).await?)
    }

    /// Builds the select with `row_access`, soft delete, `before_find` and association conditions.
    /// Returns it with the orders of `before_find`, which follow those of the caller.
    async fn select<D: Dome>(
        self,
        cleared: &Cleared<D>,
    ) -> Result<(Select<D::Entity>, Vec<(ColumnOf<D>, Order)>), RepoError> {
        let guard = &cleared.guard;
        let base = scoped_condition(self.ctx, guard, Action::View, self.deleted).await?;
        let found = run_before_find::<D>(
            self.ctx,
            &guard.dome,
            Action::View,
            &self.options,
            self.primary,
        )
        .await?;
        let mut select = D::Entity::find()
            .filter(base)
            .filter(self.condition)
            .filter(found.condition);
        for relation in self.relations {
            select = select.filter(relation.into_condition(self.ctx, &*guard.dome).await?);
        }
        for filter in &cleared.path_filters {
            select = select.filter(filter.condition(self.ctx).await?);
        }
        let found_orders = if self.drop_found_orders {
            Vec::new()
        } else {
            found.orders
        };
        Ok((select, found_orders))
    }
}

impl RelationMatch {
    async fn into_condition(
        self,
        ctx: &Context,
        dome: &dyn DomeOps,
    ) -> Result<Condition, RepoError> {
        let matching = self
            .association
            .matching_condition(ctx, self.condition)
            .await?;
        Ok(if self.exists {
            matching
        } else {
            dome.not_matching(matching)
        })
    }
}

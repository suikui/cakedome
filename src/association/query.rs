//! The queries on the target of an association: `LoadQuery`, what the declaration adds to it, and
//! the subqueries.

use sea_orm::sea_query::{Alias, Expr, ExprTrait, IntoCondition, Query, SelectStatement};
use sea_orm::{ColumnTrait, Condition, EntityName, Order};

use super::{Finder, SortOrder};
use crate::context::Context;
use crate::dome::Dome;
use crate::meta::default_order;
use crate::repo::RepoError;
use crate::row::ColumnOf;

/// Builds the conditions and order for the target `T` of a `load_where` closure.
///
/// The target's permissions and the `IN` condition are always applied and cannot be removed.
/// There is no `limit`, since in a contain it would apply to the whole result rather than per
/// parent. Orders are applied in the order added, followed by the target's default order.
pub struct LoadQuery<T: Dome> {
    condition: Condition,
    pub(super) orders: Vec<(ColumnOf<T>, Order)>,
}

impl<T: Dome> LoadQuery<T> {
    pub(crate) fn new() -> Self {
        Self {
            condition: Condition::all(),
            orders: Vec::new(),
        }
    }

    /// Adds a condition with AND.
    pub fn filter(mut self, condition: impl IntoCondition) -> Self {
        self.condition = self.condition.add(condition.into_condition());
        self
    }

    /// Returns the condition and order as they are, for the query that reads the target.
    pub(super) fn into_parts(self) -> (Condition, Vec<(ColumnOf<T>, Order)>) {
        (self.condition, self.orders)
    }

    /// Adds an ascending order.
    pub fn order_by_asc(mut self, column: ColumnOf<T>) -> Self {
        self.orders.push((column, Order::Asc));
        self
    }

    /// Adds a descending order.
    pub fn order_by_desc(mut self, column: ColumnOf<T>) -> Self {
        self.orders.push((column, Order::Desc));
        self
    }

    pub(crate) fn merge(mut self, other: Self) -> Self {
        self.condition = Condition::all().add(self.condition).add(other.condition);
        self.orders.extend(other.orders);
        self
    }
}

impl<T: Dome> Clone for LoadQuery<T> {
    fn clone(&self) -> Self {
        Self {
            condition: self.condition.clone(),
            orders: self.orders.clone(),
        }
    }
}

impl<T: Dome> Default for LoadQuery<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// The condition and order that the `filter`, `finder` and `sort` of a declaration put on the
/// target.
pub(crate) struct AssociationQuery<T: Dome> {
    // `None` without a `filter` and a `finder`.
    pub(crate) condition: Option<Condition>,
    pub(crate) orders: Vec<(ColumnOf<T>, Order)>,
}

impl<T: Dome> AssociationQuery<T> {
    /// Builds the query from `filter` and `finder` (run with an empty `LoadQuery`). A `finder`
    /// error is returned.
    pub(super) async fn new(
        ctx: &Context,
        filter: Option<fn() -> Condition>,
        finder: Option<Finder<T>>,
    ) -> Result<Self, RepoError> {
        let mut condition = filter.map(|f| f());
        let mut orders = Vec::new();
        if let Some(finder) = finder {
            let (found, found_orders) = finder(ctx, LoadQuery::<T>::new()).await?.into_parts();
            condition = Some(match condition {
                Some(a) => Condition::all().add(a).add(found),
                None => found,
            });
            orders = found_orders;
        }
        Ok(Self { condition, orders })
    }

    /// Adds `sort` after the `finder` order: the order targets are read in, ahead of the target's
    /// default order.
    pub(super) fn sorted(mut self, sort: &[(ColumnOf<T>, SortOrder)]) -> Self {
        self.orders
            .extend(sort.iter().map(|(column, order)| (*column, order.order())));
        self
    }

    // `target` narrowed by the condition of the association's `filter` and `finder`.
    pub(super) fn narrow(self, target: Condition) -> Condition {
        let condition = Condition::all().add(target);
        match self.condition {
            Some(filter) => condition.add(filter),
            None => condition,
        }
    }

    /// Merges the association condition and order into the `load_where` `query`.
    /// Condition: association AND `query`. Order: `query`, then the association order (`finder`,
    /// then `sort`; the target's default order follows).
    pub(super) fn merge_into(self, mut query: LoadQuery<T>) -> LoadQuery<T> {
        if let Some(condition) = self.condition {
            query.condition = Condition::all().add(condition).add(query.condition);
        }
        query.orders.extend(self.orders);
        query
    }
}

/// Builds the subquery `SELECT column FROM target WHERE condition` without running it.
/// The target's `Repo::find()` adds its `row_access` and soft delete (`for_association`).
pub(super) async fn column_subquery<T: Dome>(
    ctx: &Context,
    column: ColumnOf<T>,
    condition: Condition,
) -> Result<SelectStatement, RepoError> {
    ctx.repo::<T>()
        .find()
        .for_association()
        .filter(condition)
        .subquery(column)
        .await
}

/// Builds the scalar subquery for `value` of the target whose `key` equals the column `own` of `S`,
/// for use in a query on `S`. NULL without a target; of several, the one read first for a `contain`.
pub(super) async fn target_value_subquery<S: Dome, T: Dome>(
    ctx: &Context,
    query: AssociationQuery<T>,
    key: ColumnOf<T>,
    own: ColumnOf<S>,
    value: ColumnOf<T>,
) -> Result<Expr, RepoError> {
    let AssociationQuery {
        condition,
        mut orders,
    } = query;
    orders.extend(default_order::<T::Entity>(
        ctx.registry().registered_meta::<T>()?,
    ));
    let condition = condition.unwrap_or_else(Condition::all);
    let mut targets = column_subquery::<T>(ctx, key, condition).await?;

    // `S` and `T` can be the same table, so the targets are selected under names of their own, which
    // leaves `own` to mean the outer query. Its table can have any name, and SQLite ignores the case.
    let taken = S::Entity::default()
        .table_name()
        .eq_ignore_ascii_case("cakedome_target");
    let target = Alias::new(if taken {
        "cakedome_related"
    } else {
        "cakedome_target"
    });
    let key_name = Alias::new("cakedome_key");
    let value_name = Alias::new("cakedome_value");
    targets
        .clear_selects()
        .expr_as(key.into_expr(), key_name.clone())
        .expr_as(value.into_expr(), value_name.clone());
    let mut first = Query::select();
    first
        .column((target.clone(), value_name))
        .and_where(Expr::col((target.clone(), key_name)).eq(own.into_expr()))
        .limit(1);
    for (i, (column, order)) in orders.into_iter().enumerate() {
        let name = Alias::new(format!("cakedome_order_{i}"));
        targets.expr_as(column.into_expr(), name.clone());
        first.order_by((target.clone(), name), order);
    }
    first.from_subquery(targets, target);
    Ok(first.into())
}

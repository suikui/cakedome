//! The queries on the target of an association: `LoadQuery`, what the declaration adds to it, and
//! the subqueries.

use std::sync::Arc;

use sea_orm::sea_query::{Expr, ExprTrait, IntoCondition, Query, SelectStatement};
use sea_orm::{ColumnTrait, Condition, Order};

use super::{Association, Finder, SortOrder};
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

/// The names under which `TargetRows` selects the column that the association joins by and the value.
const KEY: &str = "cakedome_key";
const VALUE: &str = "cakedome_value";

fn order_name(index: usize) -> String {
    format!("cakedome_order_{index}")
}

/// The rows of the target of an association, for `target_value`. `pub` for the hidden methods of
/// `Association`; the module is private.
pub struct TargetRows {
    /// The column of the own table that equals the `KEY` of the target.
    own: Expr,
    /// Selects `KEY`, `VALUE` and what the targets are ordered by.
    rows: SelectStatement,
    /// The direction of each `order_name`.
    directions: Vec<Order>,
}

impl TargetRows {
    /// `value` is an expression on the table of `T`, whose `key` equals the column `own` of `S`. The
    /// targets and their order are those of a `contain`.
    pub(super) async fn new<S: Dome, T: Dome>(
        ctx: &Context,
        query: AssociationQuery<T>,
        key: ColumnOf<T>,
        own: ColumnOf<S>,
        value: Expr,
    ) -> Result<Self, RepoError> {
        let AssociationQuery {
            condition,
            mut orders,
        } = query;
        orders.extend(default_order::<T::Entity>(
            ctx.registry().registered_meta::<T>()?,
        ));
        let condition = condition.unwrap_or_else(Condition::all);
        let mut rows = column_subquery::<T>(ctx, key, condition).await?;
        rows.clear_selects()
            .expr_as(key.into_expr(), KEY)
            .expr_as(value, VALUE);
        let mut directions = Vec::with_capacity(orders.len());
        for (i, (column, direction)) in orders.into_iter().enumerate() {
            rows.expr_as(column.into_expr(), order_name(i));
            directions.push(direction);
        }
        Ok(Self {
            own: own.into_expr(),
            rows,
            directions,
        })
    }
}

/// Builds the scalar subquery for `column` of the target that `associations` lead to, each from the
/// target of the one before, for use in a query on the table `own_table`. NULL without a target; of
/// several, the one read first for a `contain`. Without associations, `column` itself.
///
/// The subquery for the next association is beside the derived table of a target, not among its
/// columns: MySQL cannot merge a derived table with a subquery there into the query around it, and
/// reads it whole, for all the rows of its table. So the derived table selects the column that the next
/// association joins by.
pub(crate) async fn target_value(
    ctx: &Context,
    own_table: &str,
    associations: &[Arc<dyn Association>],
    column: Expr,
) -> Result<Expr, RepoError> {
    let Some(last) = associations.len().checked_sub(1) else {
        return Ok(column);
    };
    // One table can be on both sides of an association, so the targets have names of their own, which
    // leaves a column of the query around them to mean that query. It is on `own_table`, which can have
    // any name, and SQLite ignores the case, or on the targets of the association before, so two names
    // in turn are enough.
    let mut names = ["cakedome_target", "cakedome_related"];
    if own_table.eq_ignore_ascii_case(names[0]) {
        names.reverse();
    }
    let name = |level: usize| names[level % 2];

    let mut selected = column;
    let mut value = Expr::col((name(last), VALUE));
    for (level, association) in associations.iter().enumerate().rev() {
        let TargetRows {
            own,
            rows,
            directions,
        } = association
            .target_rows(ctx, selected)
            .await?
            .ok_or_else(|| several_targets(&**association))?;
        let joined = match level.checked_sub(1) {
            Some(before) => Expr::col((name(before), VALUE)),
            None => own.clone(),
        };
        let target = name(level);
        let mut first = Query::select();
        first
            .expr(value)
            .from_subquery(rows, target)
            .and_where(Expr::col((target, KEY)).eq(joined))
            .limit(1);
        for (i, direction) in directions.into_iter().enumerate() {
            first.order_by((target, order_name(i)), direction);
        }
        value = first.into();
        selected = own;
    }
    Ok(value)
}

fn several_targets(association: &dyn Association) -> RepoError {
    RepoError::usage(format!(
        "association {} can have several targets per row, so rows cannot be ordered by it",
        association.name()
    ))
}

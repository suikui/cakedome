//! The queries on the target of an association: `LoadQuery`, what the declaration adds to it, and
//! the subqueries.

use sea_orm::sea_query::{IntoCondition, SelectStatement};
use sea_orm::{Condition, IdenStatic, Order};

use super::{Finder, SortOrder};
use crate::context::Context;
use crate::dome::Dome;
use crate::meta::column_named;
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
    pub fn into_parts(self) -> (Condition, Vec<(ColumnOf<T>, Order)>) {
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
}

impl<T: Dome> LoadQuery<T> {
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
    /// default order. Loading and `Association::read_order` both take it from here.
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

    pub(super) fn order_names(self) -> Vec<(&'static str, Order)> {
        self.orders
            .into_iter()
            .map(|(column, order)| (column.as_str(), order))
            .collect()
    }
}

/// Builds the subquery `SELECT column FROM target WHERE condition` without running it.
/// The target's `Repo::find()` adds its `row_access` and soft delete (`for_association`).
pub async fn target_subquery<T: Dome>(
    ctx: &Context,
    column: &str,
    condition: Condition,
) -> Result<SelectStatement, RepoError> {
    let column = column_named::<T::Entity>(column).ok_or_else(|| {
        RepoError::custom(format!(
            "{}: column {column} does not exist",
            <T as Dome>::dome_name()
        ))
    })?;
    column_subquery::<T>(ctx, column, condition).await
}

// `target_subquery` of a typed column.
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

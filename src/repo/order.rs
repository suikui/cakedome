//! What a `Find` orders its rows by: an own column, or a column of a target that belongsTo and hasOne
//! associations lead to.

use std::sync::Arc;

use sea_orm::sea_query::Expr;
use sea_orm::{EntityName, Order};

use super::RepoError;
use super::path::{Place, column_path};
use crate::association::{Association, RelationKind, target_value};
use crate::context::Context;
use crate::dome::Dome;

/// Anything other than `Desc` is ascending.
pub(super) fn direction(order: Order) -> Order {
    match order {
        Order::Desc => Order::Desc,
        _ => Order::Asc,
    }
}

/// What to order by, as given to `Find`.
#[derive(Clone)]
pub(super) enum OrderBy {
    Key(OrderKey),
    /// The path of `order_by_path`, not looked up yet.
    Path(String),
}

impl OrderBy {
    /// Looks up the path, from `D` on. `UnknownPath` if it does not lead to a column that the viewer
    /// may know, so call it only after `can(View)`.
    pub(super) async fn key<D: Dome>(&self, ctx: &Context) -> Result<OrderKey, RepoError> {
        match self {
            OrderBy::Key(key) => Ok(key.clone()),
            OrderBy::Path(path) => {
                let from = Place::own::<D>(ctx)?;
                let (associations, column) =
                    column_path(ctx, from, path, RelationKind::is_single).await?;
                Ok(OrderKey {
                    associations,
                    column,
                })
            }
        }
    }
}

/// A column of the table that the associations, each from the target of the one before, lead to; an
/// own column without any.
#[derive(Clone)]
pub(super) struct OrderKey {
    pub(super) associations: Vec<Arc<dyn Association>>,
    /// An expression for a query on the table of the column.
    pub(super) column: Expr,
}

impl OrderKey {
    /// The value of a row, as an expression for the query on `D` that reads it. Runs the `row_access`
    /// and `before_find` of the targets, so call it only to read rows.
    pub(super) async fn expr<D: Dome>(&self, ctx: &Context) -> Result<Expr, RepoError> {
        let own_table = D::Entity::default().table_name();
        target_value(ctx, own_table, &self.associations, self.column.clone()).await
    }
}

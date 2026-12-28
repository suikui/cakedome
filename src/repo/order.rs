//! What a `Find` orders its rows by: an own column, or a column of a belongsTo or hasOne target.

use std::marker::PhantomData;
use std::sync::Arc;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, Order};

use super::RepoError;
use crate::association::{ToOne, registered_declaration};
use crate::context::Context;
use crate::dome::Dome;
use crate::row::ColumnOf;

/// Anything other than `Desc` is ascending.
pub(super) fn direction(order: Order) -> Order {
    match order {
        Order::Desc => Order::Desc,
        _ => Order::Asc,
    }
}

#[derive(Clone)]
pub(super) enum OrderKey<C> {
    Own(C),
    Related(Arc<dyn RelatedKey>),
}

impl<C: ColumnTrait> OrderKey<C> {
    /// Runs the `row_access` and `before_find` of a target, so call it only to read rows.
    pub(super) async fn into_expr(self, ctx: &Context) -> Result<Expr, RepoError> {
        match self {
            OrderKey::Own(column) => Ok(column.into_expr()),
            OrderKey::Related(key) => key.expr(ctx).await,
        }
    }
}

/// A `RelatedColumn` with its types erased.
#[async_trait]
pub(super) trait RelatedKey: Send + Sync {
    async fn expr(&self, ctx: &Context) -> Result<Expr, RepoError>;
}

/// A column of the target of the association `A` registered on `D` as `name`.
pub(super) struct RelatedColumn<D: Dome, A: ToOne<D>> {
    name: &'static str,
    column: ColumnOf<A::Target>,
    _types: PhantomData<fn() -> (D, A)>,
}

impl<D: Dome, A: ToOne<D>> RelatedColumn<D, A> {
    pub(super) fn new(name: &'static str, column: ColumnOf<A::Target>) -> Self {
        Self {
            name,
            column,
            _types: PhantomData,
        }
    }
}

#[async_trait]
impl<D: Dome, A: ToOne<D>> RelatedKey for RelatedColumn<D, A> {
    async fn expr(&self, ctx: &Context) -> Result<Expr, RepoError> {
        registered_declaration::<D, A>(ctx, self.name)?
            .target_value(ctx, self.column)
            .await
    }
}

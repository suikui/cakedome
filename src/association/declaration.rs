//! What the typed declarations (`BelongsToOf`, `HasManyOf`, `HasOneOf`, `ManyToManyOf`) share.
//! Declare each as a const on its Dome and list it with `DomeConfig::association`; foreign keys are
//! typed `Column`s, so mixing them up does not compile.

use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, EntityTrait, Order};

use super::{Association, LoadQuery, Loadable};
use crate::context::Context;
use crate::dome::Dome;
use crate::repo::RepoError;
use crate::row::ColumnOf;

pub(super) type Marker<X> = PhantomData<fn() -> X>;

/// An association of the Entity `E`, which `DomeConfig::association` accepts.
///
/// Each kind implements it for the Entity of its `S`, so a declaration of another Entity does not
/// compile. Sealed: cannot be implemented outside cakedome.
pub trait Declaration<E: EntityTrait>: Association {}

/// An association with one target per row, a belongsTo or a hasOne, which `Find::order_by_related`
/// accepts. Sealed: cannot be implemented outside cakedome.
///
/// A hasMany does not compile:
///
/// ```compile_fail,E0277
/// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/doctest/domes.rs"));
/// # fn main() {}
/// const ORDERS: HasManyOf<CustomersDome, OrdersDome> =
///     HasManyOf::new("orders", orders::Column::CustomerId);
///
/// fn by_order(ctx: &Context) -> Find<'_, CustomersDome> {
///     ctx.repo::<CustomersDome>()
///         .find()
///         .order_by_related(ORDERS, orders::Column::Id, sea_orm::Order::Asc)
/// }
/// ```
#[async_trait]
pub trait ToOne<S: Dome>: Association + Loadable<S> {
    /// The value of `column` of the target of a row, as an expression for a query on the table of
    /// `S`; NULL for a row without a target. Called on the registered declaration.
    #[doc(hidden)]
    async fn target_value(
        &self,
        ctx: &Context,
        column: ColumnOf<Self::Target>,
    ) -> Result<Expr, RepoError>;
}

/// Sort direction of an association; a `Copy` enum so it can live in a const array.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortOrder {
    Asc,
    Desc,
}

impl SortOrder {
    pub(crate) fn order(self) -> Order {
        match self {
            SortOrder::Asc => Order::Asc,
            SortOrder::Desc => Order::Desc,
        }
    }
}

pub(super) fn sort_names<C: ColumnTrait>(
    sort: &[(C, SortOrder)],
) -> Vec<(&'static str, SortOrder)> {
    sort.iter()
        .map(|(column, order)| (column.as_str(), *order))
        .collect()
}

/// Future returned by a `Finder`.
pub type FinderFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<LoadQuery<T>, RepoError>> + Send + 'a>>;

/// Type of an association `finder`: an async function that adds conditions and order to the
/// target `LoadQuery`.
pub type Finder<T> = for<'a> fn(&'a Context, LoadQuery<T>) -> FinderFuture<'a, T>;

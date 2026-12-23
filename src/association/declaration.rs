//! What the typed declarations (`BelongsToOf`, `HasManyOf`, `HasOneOf`, `ManyToManyOf`) share.
//! Declare each as a const on its Dome and list it with `DomeConfig::association`; foreign keys are
//! typed `Column`s, so mixing them up does not compile.

use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;

use sea_orm::{ColumnTrait, EntityTrait, Order};

use super::{Association, LoadQuery};
use crate::context::Context;
use crate::repo::RepoError;

pub(super) type Marker<X> = PhantomData<fn() -> X>;

/// An association of the Entity `E`, which `DomeConfig::association` accepts.
///
/// The built-in kinds implement it for the Entity of their `S`, so a declaration of another Entity
/// does not compile. For a kind of your own, name the Entity in an empty `impl`:
///
/// ```text
/// impl Declaration<orders::Entity> for LegacyCustomer {}
/// ```
pub trait Declaration<E: EntityTrait>: Association {}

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

//! Loading of typed associations: the `Loadable` trait and the reads of the target rows.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, Condition, Order};

use super::LoadQuery;
use super::sealed::Sealed;
use crate::context::Context;
use crate::dome::Dome;
use crate::key::RowKey;
use crate::meta::default_order;
use crate::repo::{Repo, RepoError};
use crate::row::{ColumnOf, IN_LIST_MAX, ModelOf, row_key};

/// Loads one typed association for `Repo::load` and `load_where`. Sealed: cannot be implemented
/// outside cakedome.
#[async_trait]
pub trait Loadable<S: Dome>: Sealed + Send + Sync {
    /// Result type, decided by the kind of declaration.
    type Output: Send;

    /// The target Dome (the type of `LoadQuery`).
    type Target: Dome;

    /// Loads the association for `rows`. `query` adds conditions and order on the target.
    async fn load(
        self,
        handle: &Repo<'_, S>,
        rows: &[ModelOf<S>],
        query: LoadQuery<Self::Target>,
    ) -> Result<Self::Output, RepoError>;
}

// `in_parts` allows several queries, which keep the order only among the rows of one id.
pub(super) async fn read_target<T: Dome, K: RowKey>(
    ctx: &Context,
    column: ColumnOf<T>,
    ids: &[K],
    query: LoadQuery<T>,
    in_parts: bool,
) -> Result<Vec<ModelOf<T>>, RepoError> {
    let (condition, mut orders) = query.into_parts();
    orders.extend(default_order::<T::Entity>(
        ctx.registry().registered_meta::<T>()?,
    ));
    if in_parts {
        read_in_parts::<T, _>(ctx, column, ids, Some(condition), orders).await
    } else {
        read_in::<T, _>(ctx, column, ids, Some(condition), &orders).await
    }
}

/// Like `read_in`, but with one query for every `IN_LIST_MAX` ids. The rows of one id come from one
/// query, so they are in `orders` order; the order between rows of different ids is undefined when
/// there are several queries.
pub(super) async fn read_in_parts<D: Dome, K: RowKey>(
    ctx: &Context,
    column: ColumnOf<D>,
    ids: &[K],
    condition: Option<Condition>,
    orders: Vec<(ColumnOf<D>, Order)>,
) -> Result<Vec<ModelOf<D>>, RepoError> {
    let mut rows = Vec::new();
    for ids in ids.chunks(IN_LIST_MAX) {
        rows.extend(read_in::<D, K>(ctx, column, ids, condition.clone(), &orders).await?);
    }
    if ids.len() > IN_LIST_MAX {
        // Two queries can return one row: the database may find ids equal that differ in Rust, such
        // as `a` and `A` in many collations of MySQL.
        let mut seen = HashSet::new();
        rows.retain(|row| row_key::<D>(row).is_none_or(|key| seen.insert(key)));
    }
    Ok(rows)
}

/// Reads the rows of `D` with `column IN ids AND condition`, in `orders` order, with one query. It
/// fails if `ids` holds more values than the database takes in a statement.
///
/// `D`'s `can(View)`, `row_access` and soft delete apply. Reads nothing for empty `ids`. The
/// caller supplies the complete order; no default order is added.
async fn read_in<D: Dome, K: RowKey>(
    ctx: &Context,
    column: ColumnOf<D>,
    ids: &[K],
    condition: Option<Condition>,
    orders: &[(ColumnOf<D>, Order)],
) -> Result<Vec<ModelOf<D>>, RepoError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut find = ctx
        .repo::<D>()
        .find()
        .for_association()
        .filter(column.is_in(ids.iter().cloned()));
    if let Some(condition) = condition {
        find = find.filter(condition);
    }
    for (order_column, order) in orders {
        find = find.order_by(*order_column, order.clone());
    }
    find.all().await
}

// Maps each key to the first of `rows` that has it.
pub(super) fn first_by_key<K: Eq + Hash, M>(
    rows: Vec<M>,
    key_of: impl Fn(&M) -> Option<K>,
) -> HashMap<K, M> {
    let mut out = HashMap::new();
    for row in rows {
        if let Some(key) = key_of(&row) {
            out.entry(key).or_insert(row);
        }
    }
    out
}

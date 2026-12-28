//! Loading of typed associations: the `Loadable` trait, the `Targets` it reads and the reads of the
//! target rows.

use std::collections::{HashMap, HashSet};

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, Condition, Order};

use super::LoadQuery;
use super::sealed::Sealed;
use crate::context::Context;
use crate::dome::Dome;
use crate::key::ColumnKey;
use crate::meta::default_order;
use crate::repo::{JoinRow, Loaded, RepoError};
use crate::row::{ColumnOf, IN_LIST_MAX, ModelOf, row_key};

/// Loads one typed association for `Repo::load` and `load_where`. Sealed: cannot be implemented
/// outside cakedome.
#[async_trait]
pub trait Loadable<S: Dome>: Sealed + Send + Sync {
    /// Result type, decided by the kind of declaration.
    type Output: Send;

    /// The target Dome (the type of `LoadQuery`).
    type Target: Dome;

    /// The value type of the own column that points at the targets, or that they point at.
    #[doc(hidden)]
    type Key: ColumnKey;

    /// Fails with `Usage` if the declaration does not match the registration. Calls no permission
    /// method.
    #[doc(hidden)]
    fn declared(&self, ctx: &Context) -> Result<(), RepoError>;

    /// Fails with `Forbidden` if the viewer may not use the association. Called after `declared`,
    /// before any row is read.
    #[doc(hidden)]
    async fn require_usable(&self, ctx: &Context) -> Result<(), RepoError>;

    /// Reads the targets of `rows`, after both checks. `query` adds conditions and order on the
    /// target.
    #[doc(hidden)]
    async fn read(
        &self,
        ctx: &Context,
        rows: &[&ModelOf<S>],
        query: LoadQuery<Self::Target>,
    ) -> Result<Targets<Self::Key, ModelOf<Self::Target>>, RepoError>;

    /// The shape `Repo::load` returns.
    #[doc(hidden)]
    fn output(targets: Targets<Self::Key, ModelOf<Self::Target>>) -> Self::Output;
}

/// The targets an association read for some rows, before `load` and `contain` give them their shape.
/// `pub` for the hidden methods of `Loadable`; the module is private.
pub struct Targets<K, M> {
    /// The value of the own column of each row, in the order of the rows; `None` for a NULL.
    pub(super) keys: Vec<Option<K>>,
    /// The targets of each value, in read order. A value can be one that no row has in Rust, as the
    /// database may find values equal that differ in Rust.
    pub(super) by_key: HashMap<K, Vec<Linked<M>>>,
}

/// A target and, for a many-to-many, the join table row it was read through.
#[derive(Clone)]
pub struct Linked<M> {
    pub(super) target: M,
    pub(super) join: Option<JoinRow>,
}

impl<K: ColumnKey, M> Targets<K, M> {
    pub(super) fn empty() -> Self {
        Self {
            keys: Vec::new(),
            by_key: HashMap::new(),
        }
    }

    /// Groups the targets `found` by the value `key_of` gives; one without a value is dropped.
    pub(super) fn new(
        keys: Vec<Option<K>>,
        found: Vec<M>,
        key_of: impl Fn(&M) -> Option<K>,
    ) -> Self {
        let mut by_key: HashMap<K, Vec<Linked<M>>> = HashMap::new();
        for target in found {
            if let Some(key) = key_of(&target) {
                let linked = Linked { target, join: None };
                by_key.entry(key).or_default().push(linked);
            }
        }
        Self { keys, by_key }
    }

    /// Keeps the first target of each value.
    pub(super) fn first_only(mut self) -> Self {
        for found in self.by_key.values_mut() {
            found.truncate(1);
        }
        self
    }

    /// The targets of each row, in the order of the rows; none for a NULL.
    pub(crate) fn per_row(&self) -> Vec<Vec<Loaded<M>>>
    where
        M: Clone,
    {
        self.keys
            .iter()
            .map(|key| {
                let found = key.as_ref().and_then(|key| self.by_key.get(key));
                found
                    .into_iter()
                    .flatten()
                    .map(|l| Loaded::new(l.target.clone()).with_join(l.join.clone()))
                    .collect()
            })
            .collect()
    }
}

// `in_parts` allows several queries, which keep the order only among the rows of one id.
pub(super) async fn read_target<T: Dome, K: ColumnKey>(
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
pub(super) async fn read_in_parts<D: Dome, K: ColumnKey>(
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
async fn read_in<D: Dome, K: ColumnKey>(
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
    find.models().await
}

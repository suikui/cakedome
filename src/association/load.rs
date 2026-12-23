//! Loading of typed associations: `LoadQuery`, the `Loadable` trait and the lookup of the registered
//! declaration that a load runs with.

use std::collections::HashMap;
use std::sync::Arc;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::IntoCondition;
use sea_orm::{Condition, DbErr, EntityTrait, IdenStatic, Order};

use super::belongs_to::foreign_key_readable;
use super::typed::{BelongsToOf, Finder, HasOf, ManyToManyOf};
use super::util::{ColumnOf, ModelOf, first_by_key, key_value, link_order, read_in, read_in_parts};
use super::{Arity, Association, SortOrder, unique};
use crate::context::Context;
use crate::dome::Dome;
use crate::key::RowKey;
use crate::meta::{column_named, default_order};
use crate::repo::{Repo, RepoError};

/// Builds the conditions and order for the target `T` of a `load_where` closure.
///
/// The target's permissions and the `IN` condition are always applied and cannot be removed.
/// There is no `limit`, since in a contain it would apply to the whole result rather than per
/// parent. Orders are applied in the order added, followed by the target's default order.
pub struct LoadQuery<T: Dome> {
    condition: Condition,
    orders: Vec<(ColumnOf<T>, Order)>,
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

/// Loads one typed association for `Repo::load` and `load_where`.
#[async_trait]
pub trait Loadable<S: Dome>: Send + Sync {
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

#[async_trait]
impl<S: Dome, T: Dome, K: RowKey> Loadable<S> for BelongsToOf<S, T, K>
where
    <S::Entity as EntityTrait>::Column: Send + Sync,
{
    type Output = HashMap<K, ModelOf<T>>;
    type Target = T;

    async fn load(
        self,
        handle: &Repo<'_, S>,
        rows: &[ModelOf<S>],
        query: LoadQuery<T>,
    ) -> Result<Self::Output, RepoError> {
        let ctx = handle.context();
        let registered = resolve::<S, BelongsToOf<S, T, K>>(ctx, self.name)?;
        let foreign_key = registered.foreign_key().as_str();
        let target_column = registered.binding_column();
        if rows.is_empty() {
            return Ok(HashMap::new());
        }
        if !foreign_key_readable::<S>(ctx, foreign_key).await? {
            return Err(RepoError::Forbidden);
        }

        let column = fk_column::<S>(self.name, foreign_key)?;
        let (condition, orders) = registered.association_query(ctx).await?;
        let query = with_association::<T>(condition, orders, query);
        let keys: Vec<Option<K>> = rows.iter().map(|r| key_value(r, column)).collect();
        let found = read_target::<T, _>(ctx, target_column, &unique(&keys), query, true).await?;
        // With several targets for one value, the first in read order is used.
        Ok(first_by_key(found, |m| key_value::<K, _>(m, target_column)))
    }
}

#[async_trait]
impl<S: Dome, T: Dome, K: RowKey, C: Arity> Loadable<S> for HasOf<S, T, K, C>
where
    <T::Entity as EntityTrait>::Column: Send + Sync,
{
    type Output = C::Grouped<K, ModelOf<T>>;
    type Target = T;

    async fn load(
        self,
        handle: &Repo<'_, S>,
        rows: &[ModelOf<S>],
        query: LoadQuery<T>,
    ) -> Result<Self::Output, RepoError> {
        let ctx = handle.context();
        let registered = resolve::<S, HasOf<S, T, K, C>>(ctx, self.name)?;
        let (foreign_key, parent_column) = (
            registered.foreign_key().as_str(),
            registered.binding_column(),
        );
        if rows.is_empty() {
            return Ok(C::group(&[], Vec::new(), |_: &ModelOf<T>| None));
        }

        let column = fk_column::<T>(self.name, foreign_key)?;
        let (condition, orders) = registered.read_query(ctx).await?;
        let query = with_association::<T>(condition, orders, query);
        let parents: Vec<K> = rows
            .iter()
            .filter_map(|r| key_value::<K, _>(r, parent_column))
            .collect();
        let children = read_target::<T, _>(ctx, column, &unique_ids(&parents), query, true).await?;
        Ok(C::group(&parents, children, |m| {
            key_value::<K, _>(m, column)
        }))
    }
}

#[async_trait]
impl<S: Dome, J: Dome, T: Dome, K: RowKey, TK: RowKey> Loadable<S> for ManyToManyOf<S, J, T, K, TK>
where
    <J::Entity as EntityTrait>::Column: Send + Sync,
{
    type Output = HashMap<K, Vec<ModelOf<T>>>;
    type Target = T;

    async fn load(
        self,
        handle: &Repo<'_, S>,
        rows: &[ModelOf<S>],
        query: LoadQuery<T>,
    ) -> Result<Self::Output, RepoError> {
        Ok(self
            .load_linked(handle, rows, query)
            .await?
            .into_iter()
            .map(|(parent, pairs)| (parent, pairs.into_iter().map(|(t, _)| t).collect()))
            .collect())
    }
}

pub(crate) type Linked<T, J> = (ModelOf<T>, ModelOf<J>);

impl<S: Dome, J: Dome, T: Dome, K: RowKey, TK: RowKey> ManyToManyOf<S, J, T, K, TK>
where
    <J::Entity as EntityTrait>::Column: Send + Sync,
{
    /// Loads like `load` but returns each target with the join table row of its pair with that
    /// parent (`_joinData`). A target shared by several parents appears once per parent.
    pub(crate) async fn load_linked(
        self,
        handle: &Repo<'_, S>,
        rows: &[ModelOf<S>],
        query: LoadQuery<T>,
    ) -> Result<HashMap<K, Vec<Linked<T, J>>>, RepoError> {
        let ctx = handle.context();
        let registered = resolve::<S, ManyToManyOf<S, J, T, K, TK>>(ctx, self.name)?;
        let (foreign_key, target_foreign_key) = (
            registered.foreign_key().as_str(),
            registered.target_foreign_key().as_str(),
        );
        let (own_column, pk) = (
            registered.binding_column(),
            registered.target_binding_column(),
        );
        if rows.is_empty() {
            return Ok(HashMap::new());
        }

        let parent_column = fk_column::<J>(self.name, foreign_key)?;
        let target_column = fk_column::<J>(self.name, target_foreign_key)?;
        let (condition, orders) = registered.read_query(ctx).await?;
        let query = with_association::<T>(condition, orders, query);
        let parents: Vec<K> = rows
            .iter()
            .filter_map(|r| key_value::<K, _>(r, own_column))
            .collect();
        let links = read_in_parts::<J, _>(
            ctx,
            parent_column,
            &unique_ids(&parents),
            None,
            default_order::<J::Entity>(ctx.registry().registered_meta::<J>()?),
        )
        .await?;
        let pairs: Vec<(K, TK)> = links
            .iter()
            .filter_map(|link| {
                Some((
                    key_value(link, parent_column)?,
                    key_value(link, target_column)?,
                ))
            })
            .collect();
        let target_ids = unique(
            &pairs
                .iter()
                .map(|(_, t)| Some(t.clone()))
                .collect::<Vec<_>>(),
        );
        let mut links_by_parent: HashMap<K, Vec<TK>> = HashMap::new();
        for (parent, target) in pairs {
            links_by_parent.entry(parent).or_default().push(target);
        }
        // Pair to join table row; the first row wins if a pair is duplicated.
        let link_of = first_by_key(links, |link| {
            Some((
                key_value::<K, _>(link, parent_column)?,
                key_value::<TK, _>(link, target_column)?,
            ))
        });
        let ordered = !query.orders.is_empty();
        // An explicit order compares the targets with each other, so they are read in one query.
        let read = read_target::<T, _>(ctx, pk, &target_ids, query, !ordered).await?;
        let position: HashMap<TK, usize> = read
            .iter()
            .enumerate()
            .filter_map(|(i, m)| key_value(m, pk).map(|id| (id, i)))
            .collect();
        let found = first_by_key(read, |m| key_value::<TK, _>(m, pk));
        // With an explicit order, targets follow the target-side order; otherwise the join table order.
        let position = ordered.then_some(&position);
        let grouped: HashMap<K, Vec<Linked<T, J>>> = parents
            .iter()
            .map(|parent| {
                let ids = link_order(
                    &links_by_parent,
                    parent,
                    |id| found.contains_key(id),
                    position,
                );
                let models = ids
                    .iter()
                    .filter_map(|id| {
                        let target = found.get(id)?.clone();
                        let link = link_of.get(&(parent.clone(), id.clone()))?.clone();
                        Some((target, link))
                    })
                    .collect();
                (parent.clone(), models)
            })
            .collect();
        Ok(grouped)
    }
}

pub(crate) type QueryParts<T> = (Option<Condition>, Vec<(ColumnOf<T>, Order)>);

// `target` narrowed by the condition of the association's `filter` and `finder`.
pub(super) fn narrowed<T: Dome>(target: Condition, (filter, _): QueryParts<T>) -> Condition {
    let condition = Condition::all().add(target);
    match filter {
        Some(filter) => condition.add(filter),
        None => condition,
    }
}

/// Builds the association condition and order from `filter` and `finder` (run with an empty
/// `LoadQuery`). A `finder` error is returned.
pub(crate) async fn query_of<T: Dome>(
    ctx: &Context,
    filter: Option<fn() -> Condition>,
    finder: Option<Finder<T>>,
) -> Result<QueryParts<T>, RepoError> {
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
    Ok((condition, orders))
}

/// `query_of` with `sort` after the `finder` order: the order targets are read in, ahead of the
/// target's default order. Loading and `Association::read_order` both take it from here.
pub(super) async fn read_query_of<T: Dome>(
    ctx: &Context,
    filter: Option<fn() -> Condition>,
    finder: Option<Finder<T>>,
    sort: &[(ColumnOf<T>, SortOrder)],
) -> Result<QueryParts<T>, RepoError> {
    let (condition, mut orders) = query_of::<T>(ctx, filter, finder).await?;
    orders.extend(sort.iter().map(|(column, order)| (*column, order.order())));
    Ok((condition, orders))
}

/// Merges the registered association condition and order into the `load_where` `query`.
/// Condition: association AND `query`. Order: `query`, then the association order (`finder`, then
/// `sort`; the target's default order follows). Uses the registered association rather than the
/// const.
fn with_association<T: Dome>(
    condition: Option<Condition>,
    orders: Vec<(ColumnOf<T>, Order)>,
    mut query: LoadQuery<T>,
) -> LoadQuery<T> {
    if let Some(condition) = condition {
        query.condition = Condition::all().add(condition).add(query.condition);
    }
    query.orders.extend(orders);
    query
}

pub(crate) fn resolve<'c, S: Dome, A: Association>(
    ctx: &'c Context,
    name: &str,
) -> Result<&'c A, RepoError> {
    declared::<S>(ctx, name)?
        .as_any()
        .downcast_ref::<A>()
        .ok_or_else(|| mismatch::<S>(name, "the kind or type differs"))
}

/// Same checks as `resolve`, returning the registered association itself.
pub(crate) fn registered<S: Dome, A: Association>(
    ctx: &Context,
    name: &str,
) -> Result<Arc<dyn Association>, RepoError> {
    let association = declared::<S>(ctx, name)?;
    if association.as_any().is::<A>() {
        Ok(Arc::clone(association))
    } else {
        Err(mismatch::<S>(name, "the kind or type differs"))
    }
}

fn mismatch<S: Dome>(name: &str, reason: &str) -> RepoError {
    RepoError::Db(DbErr::Custom(format!(
        "{}: the declaration of association {name} does not match the registration ({reason})",
        <S as Dome>::dome_name()
    )))
}

fn declared<'c, S: Dome>(
    ctx: &'c Context,
    name: &str,
) -> Result<&'c Arc<dyn Association>, RepoError> {
    let relations = ctx
        .registry()
        .relations_of::<S::Entity>()
        .ok_or_else(|| RepoError::NotRegistered(<S as Dome>::dome_name().to_string()))?;
    relations
        .iter()
        .find(|a| a.name() == name)
        .ok_or_else(|| mismatch::<S>(name, "no association with that name is registered"))
}

pub(crate) fn fk_column<D: Dome>(name: &str, column: &str) -> Result<ColumnOf<D>, RepoError> {
    column_named::<D::Entity>(column).ok_or_else(|| {
        RepoError::Db(DbErr::Custom(format!(
            "{}: association {name}: column {column} does not exist",
            <D as Dome>::dome_name()
        )))
    })
}

fn unique_ids<K: RowKey>(ids: &[K]) -> Vec<K> {
    unique(&ids.iter().map(|id| Some(id.clone())).collect::<Vec<_>>())
}

// `in_parts` allows several queries, which keep the order only among the rows of one id.
async fn read_target<T: Dome, K: RowKey>(
    ctx: &Context,
    column: ColumnOf<T>,
    ids: &[K],
    query: LoadQuery<T>,
    in_parts: bool,
) -> Result<Vec<ModelOf<T>>, RepoError> {
    let LoadQuery {
        condition,
        mut orders,
    } = query;
    orders.extend(default_order::<T::Entity>(
        ctx.registry().registered_meta::<T>()?,
    ));
    if in_parts {
        read_in_parts::<T, _>(ctx, column, ids, Some(condition), orders).await
    } else {
        read_in::<T, _>(ctx, column, ids, Some(condition), &orders).await
    }
}

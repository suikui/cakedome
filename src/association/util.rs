//! Helpers shared by typed loading and by the hasMany and many-to-many writers.

use crate::messages::{Messages, params};
use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use sea_orm::Value;
use sea_orm::sea_query::{SelectStatement, ValueType};
use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, Condition, DbErr, EntityTrait, IdenStatic,
    Iterable, ModelTrait, Order, PrimaryKeyToColumn,
};
use serde_json::Value as Json;

use crate::context::Context;
use crate::dome::Dome;
use crate::key::{Key, RowId, RowKey};
use crate::marshal::FieldErrors;
use crate::meta::column_named;
use crate::policy::{Action, resolve};
use crate::repo::{RepoError, typed_decl_of};

use super::Association;

pub(crate) type ModelOf<D> = <<D as Dome>::Entity as EntityTrait>::Model;
pub(crate) type ColumnOf<D> = <<D as Dome>::Entity as EntityTrait>::Column;
pub(crate) type ActiveModelOf<D> = <<D as Dome>::Entity as EntityTrait>::ActiveModel;

/// Returns the primary key column of `D`.
pub fn primary_column<D: Dome>() -> ColumnOf<D> {
    <<D::Entity as EntityTrait>::PrimaryKey as Iterable>::iter()
        .next()
        .expect("the entity has a primary key")
        .into_column()
}

pub(crate) fn key_value<K: RowKey, M: ModelTrait>(
    model: &M,
    column: <M::Entity as EntityTrait>::Column,
) -> Option<K> {
    <Option<K> as ValueType>::try_from(model.get(column))
        .ok()
        .flatten()
}

/// Add a branch here when adding a primary key type.
pub(crate) fn row_id_of<M: ModelTrait>(
    model: &M,
    column: <M::Entity as EntityTrait>::Column,
) -> Option<RowId> {
    row_id_of_value(model.get(column))
}

pub(crate) fn row_id_of_value(value: Value) -> Option<RowId> {
    match value {
        Value::BigInt(Some(v)) => Some(RowId::Int(v)),
        Value::Uuid(Some(v)) => Some(RowId::Uuid(v)),
        Value::String(Some(v)) => Some(RowId::Str(v)),
        _ => None,
    }
}

/// Returns the primary key of `model`.
pub fn row_key<D: Dome>(model: &ModelOf<D>) -> Option<Key<D>> {
    key_value(model, primary_column::<D>())
}

// Found just before a row is written: a hook of an earlier row moved it out of the association.
pub(crate) fn left_the_association(dome: &str, name: &str) -> RepoError {
    RepoError::Db(DbErr::Custom(format!(
        "{dome}: association {name}: a row left the association before it was written"
    )))
}

/// The most values put in one `IN`. A statement takes 32,766 values on SQLite and 65,535 on
/// PostgreSQL and MySQL; the rest is left for the values of the other conditions.
pub(crate) const IN_LIST_MAX: usize = 30_000;

/// Reads the rows of `D` with `column IN ids AND condition`, in `orders` order.
///
/// `D`'s `can(View)`, `row_access` and soft delete apply. Reads nothing for empty `ids`. The
/// caller supplies the complete order; no default order is added. Each row is returned once.
///
/// With `orders` it is one query, which fails if `ids` holds more values than the database takes
/// in a statement. Without, it is one query for every 30,000 ids.
pub async fn read_in<D: Dome, K: RowKey>(
    ctx: &Context,
    column: ColumnOf<D>,
    ids: &[K],
    condition: Option<Condition>,
    orders: Vec<(ColumnOf<D>, Order)>,
) -> Result<Vec<ModelOf<D>>, RepoError> {
    if orders.is_empty() || ids.is_empty() {
        return read_in_parts::<D, K>(ctx, column, ids, condition, orders).await;
    }
    read_part::<D, K>(ctx, column, ids, condition, &orders).await
}

/// Like `read_in`, but with one query for every `IN_LIST_MAX` ids also with `orders`. The rows of
/// one id come from one query, so they are in `orders` order; the order between rows of different
/// ids is undefined when there are several queries.
pub(crate) async fn read_in_parts<D: Dome, K: RowKey>(
    ctx: &Context,
    column: ColumnOf<D>,
    ids: &[K],
    condition: Option<Condition>,
    orders: Vec<(ColumnOf<D>, Order)>,
) -> Result<Vec<ModelOf<D>>, RepoError> {
    let mut rows = Vec::new();
    for ids in ids.chunks(IN_LIST_MAX) {
        rows.extend(read_part::<D, K>(ctx, column, ids, condition.clone(), &orders).await?);
    }
    if ids.len() > IN_LIST_MAX {
        // Two queries can return one row: the database may find ids equal that differ in Rust, such
        // as `a` and `A` in many collations of MySQL.
        let mut seen = HashSet::new();
        rows.retain(|row| row_key::<D>(row).is_none_or(|key| seen.insert(key)));
    }
    Ok(rows)
}

async fn read_part<D: Dome, K: RowKey>(
    ctx: &Context,
    column: ColumnOf<D>,
    ids: &[K],
    condition: Option<Condition>,
    orders: &[(ColumnOf<D>, Order)],
) -> Result<Vec<ModelOf<D>>, RepoError> {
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

/// Orders the targets of `parent` for a many-to-many load.
/// - `links`: parent id to target ids in join-table order
/// - `readable`: whether a target may be shown (others are dropped)
/// - `position`: `Some` re-sorts by read order (association order, then default order); `None`
///   keeps the join-table order
pub(crate) fn link_order<P: RowKey, T: RowKey>(
    links: &HashMap<P, Vec<T>>,
    parent: &P,
    readable: impl Fn(&T) -> bool,
    position: Option<&HashMap<T, usize>>,
) -> Vec<T> {
    let mut ids: Vec<T> = links
        .get(parent)
        .map(|ids| ids.iter().filter(|id| readable(id)).cloned().collect())
        .unwrap_or_default();
    if let Some(position) = position {
        ids.sort_by_key(|id| position.get(id).copied());
    }
    ids
}

// Maps each key to the first of `rows` that has it.
pub(crate) fn first_by_key<K: Eq + Hash, M>(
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

/// Builds the subquery `SELECT column FROM target WHERE condition` without running it.
/// The target's `Repo::find()` adds its `row_access` and soft delete (`for_association`).
pub async fn target_subquery<T: Dome>(
    ctx: &Context,
    column: &str,
    condition: Condition,
) -> Result<SelectStatement, RepoError> {
    let column = own_column::<T>(column)?;
    ctx.repo::<T>()
        .find()
        .for_association()
        .filter(condition)
        .subquery(column)
        .await
}

pub(crate) fn own_column<D: Dome>(name: &str) -> Result<ColumnOf<D>, DbErr> {
    column_named::<D::Entity>(name).ok_or_else(|| {
        DbErr::Custom(format!(
            "{}: column {name} does not exist",
            <D as Dome>::dome_name()
        ))
    })
}

pub(crate) async fn can_view<D: Dome>(ctx: &Context) -> Result<bool, RepoError> {
    match ctx.registry().dome::<D>() {
        Some(dome) => resolve::can(ctx, &*dome, Action::View).await,
        None => Ok(false),
    }
}

// `binding` is the parent's column the association joins on.
pub(crate) fn require_parent(
    messages: &Messages,
    parent_id: Option<RowId>,
    name: &str,
    binding: &'static str,
    has_input: bool,
    errors: &mut FieldErrors,
) -> Option<RowId> {
    if parent_id.is_none() && has_input {
        let params = params([("key", binding.into())]);
        errors.add_with_params(
            name,
            "invalid",
            &messages.text_params("invalid.parent_key", &params),
            params,
        );
    }
    parent_id
}

pub(crate) fn strip_same_values<D: Dome>(am: &mut ActiveModelOf<D>, now: &ModelOf<D>) -> bool {
    let pk = primary_column::<D>();
    for c in ColumnOf::<D>::iter() {
        if c.as_str() == pk.as_str() {
            continue;
        }
        if let ActiveValue::Set(v) = am.get(c)
            && v == now.get(c)
        {
            am.not_set(c);
        }
    }
    ColumnOf::<D>::iter()
        .any(|c| c.as_str() != pk.as_str() && matches!(am.get(c), ActiveValue::Set(_)))
}

// A row is updated under the key the caller named, so another key in `am` is refused.
pub(crate) fn check_key<D: Dome>(am: &ActiveModelOf<D>, key: &Value) -> Result<(), RepoError> {
    let pk = primary_column::<D>();
    if am.get(pk).into_value().is_some_and(|value| &value != key) {
        return Err(RepoError::ManagedColumn(pk.as_str().to_string()));
    }
    Ok(())
}

/// Reads a JSON value as the target primary key of the association `relation` of `S`.
/// `None` if the association is not typed or the value cannot be read.
pub fn target_id_from_json<S: Dome>(relation: &dyn Association, value: &Json) -> Option<RowId> {
    typed_decl_of::<S>(relation)?.target_id_from_json(value)
}

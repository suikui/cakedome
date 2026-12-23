//! The columns and rows of a Dome's Entity: their types, the primary key and the values of a row.

use std::collections::HashSet;

use sea_orm::sea_query::ValueType;
use sea_orm::{
    ActiveModelTrait, ActiveValue, EntityTrait, IdenStatic, Iterable, ModelTrait,
    PrimaryKeyToColumn, Value,
};

use crate::dome::Dome;
use crate::key::{Key, RowId, RowKey};
use crate::repo::RepoError;

pub(crate) type ModelOf<D> = <<D as Dome>::Entity as EntityTrait>::Model;
pub(crate) type ColumnOf<D> = <<D as Dome>::Entity as EntityTrait>::Column;
pub(crate) type ActiveModelOf<D> = <<D as Dome>::Entity as EntityTrait>::ActiveModel;

/// Returns the primary key column of `D`.
pub(crate) fn primary_column<D: Dome>() -> ColumnOf<D> {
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
pub(crate) fn row_key<D: Dome>(model: &ModelOf<D>) -> Option<Key<D>> {
    key_value(model, primary_column::<D>())
}

/// The most values put in one `IN`. A statement takes 32,766 values on SQLite and 65,535 on
/// PostgreSQL and MySQL; the rest is left for the values of the other conditions.
pub(crate) const IN_LIST_MAX: usize = 30_000;

// In first-seen order.
pub(crate) fn unique<K: RowKey>(keys: impl IntoIterator<Item = K>) -> Vec<K> {
    let mut seen = HashSet::new();
    keys.into_iter()
        .filter(|key| seen.insert(key.clone()))
        .collect()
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

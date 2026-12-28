//! The columns and rows of a Dome's Entity: their types, the primary key and the values of a row.

use std::collections::HashSet;

use sea_orm::sea_query::{Expr, ExprTrait, ValueType};
use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, Condition, DbErr, EntityTrait, IntoActiveModel,
    Iterable, ModelTrait, PrimaryKeyToColumn, Value,
};

use crate::dome::Dome;
use crate::key::{ColumnKey, Key, KeyColumns, RowId, RowKey};

pub(crate) type ModelOf<D> = <<D as Dome>::Entity as EntityTrait>::Model;
pub(crate) type ColumnOf<D> = <<D as Dome>::Entity as EntityTrait>::Column;
pub(crate) type ActiveModelOf<D> = <<D as Dome>::Entity as EntityTrait>::ActiveModel;

/// Returns the primary key columns of `D`, in the order of the key.
pub(crate) fn primary_columns<D: Dome>() -> impl Iterator<Item = ColumnOf<D>> {
    <<D::Entity as EntityTrait>::PrimaryKey as Iterable>::iter()
        .map(PrimaryKeyToColumn::into_column)
}

/// Returns the one primary key column of `D`, for an association that refers to it.
pub(crate) fn primary_column<D: Dome>() -> ColumnOf<D> {
    primary_columns::<D>()
        .next()
        .expect("the entity has a primary key")
}

/// Whether `column` is one of the primary key columns of `D`.
pub(crate) fn is_primary<D: Dome>(column: ColumnOf<D>) -> bool {
    primary_columns::<D>().any(|c| same_column(c, column))
}

/// Whether `a` and `b` are the same column of an Entity, whose column type need not be `PartialEq`.
pub(crate) fn same_column<C: ColumnTrait>(a: C, b: C) -> bool {
    a.as_str() == b.as_str()
}

/// Returns the primary key columns of `D`, each with its value in `key`.
pub(crate) fn key_values<D: Dome>(key: Key<D>) -> impl Iterator<Item = (ColumnOf<D>, Value)> {
    primary_columns::<D>().zip(key.into_values())
}

pub(crate) fn key_value<K: ColumnKey, M: ModelTrait>(
    model: &M,
    column: <M::Entity as EntityTrait>::Column,
) -> Option<K> {
    <Option<K> as ValueType>::try_from(model.get(column))
        .ok()
        .flatten()
}

/// Add a branch here when adding a type of key column.
pub(crate) fn row_id_of<M: ModelTrait>(
    model: &M,
    column: <M::Entity as EntityTrait>::Column,
) -> Option<RowId> {
    row_id_of_value(model.get(column))
}

pub(crate) fn row_id_of_value(value: Value) -> Option<RowId> {
    match value {
        Value::BigInt(Some(v)) => Some(RowId::Int(v)),
        Value::Int(Some(v)) => Some(RowId::Int32(v)),
        Value::BigUnsigned(Some(v)) => Some(RowId::Uint(v)),
        Value::Unsigned(Some(v)) => Some(RowId::Uint32(v)),
        Value::Uuid(Some(v)) => Some(RowId::Uuid(v)),
        Value::String(Some(v)) => Some(RowId::Str(v)),
        _ => None,
    }
}

/// Returns the primary key of `model`.
pub(crate) fn row_key<D: Dome>(model: &ModelOf<D>) -> Option<Key<D>> {
    let values = primary_columns::<D>().map(|column| model.get(column));
    Key::<D>::from_values(values.collect())
}

/// The most values put in one `IN`. A statement takes 32,766 values on SQLite and 65,535 on
/// PostgreSQL and MySQL; the rest is left for the values of the other conditions.
pub(crate) const IN_LIST_MAX: usize = 30_000;

/// The most keys of several columns put in one condition. Each adds an `OR`, and SQLite takes no
/// expression deeper than 1,000.
const OR_LIST_MAX: usize = 300;

/// The condition of the row with the primary key `key`.
pub(crate) fn has_key<D: Dome>(key: Key<D>) -> Condition {
    key_values::<D>(key).fold(Condition::all(), |all, (column, value)| {
        all.add(column.eq(value))
    })
}

/// The conditions of the rows with one of `keys`, each for as many keys as a statement takes.
/// `expr` is a primary key column as the query names it.
///
/// Keys of several columns are not put in one `IN`, as SQLite takes no list of row values.
pub(crate) fn has_one_of<D: Dome>(
    keys: &[Key<D>],
    expr: impl Fn(ColumnOf<D>) -> Expr,
) -> impl Iterator<Item = Condition> {
    let single = Key::<D>::kinds().len() == 1;
    let at_once = if single { IN_LIST_MAX } else { OR_LIST_MAX };
    keys.chunks(at_once).map(move |keys| {
        if single {
            let column = primary_column::<D>();
            let values = keys.iter().cloned().flat_map(KeyColumns::into_values);
            let values = values.map(|value| column.save_as(Expr::val(value)));
            return Condition::all().add(expr(column).is_in(values));
        }
        keys.iter().cloned().fold(Condition::any(), |any, key| {
            let row = key_values::<D>(key).fold(Condition::all(), |all, (column, value)| {
                all.add(expr(column).eq(column.save_as(Expr::val(value))))
            });
            any.add(row)
        })
    })
}

// In first-seen order.
pub(crate) fn unique<K: RowKey>(keys: impl IntoIterator<Item = K>) -> Vec<K> {
    let mut seen = HashSet::new();
    keys.into_iter()
        .filter(|key| seen.insert(key.clone()))
        .collect()
}

// The row `now` with the values of `am` that differ from it `Set` and every other column `Unchanged`.
// `None` if none differ; the primary key is not compared. `Err` if the type of a column does not take
// the value back: a NaN in a json column is null by then.
pub(crate) fn changes_from<D: Dome>(
    now: &ModelOf<D>,
    am: &ActiveModelOf<D>,
) -> Result<Option<ActiveModelOf<D>>, DbErr> {
    let mut changes = now.clone().into_active_model();
    let mut any = false;
    for c in ColumnOf::<D>::iter().filter(|c| !is_primary::<D>(*c)) {
        if let ActiveValue::Set(v) = am.get(c)
            && v != now.get(c)
        {
            changes.try_set(c, v)?;
            any = true;
        }
    }
    Ok(any.then_some(changes))
}

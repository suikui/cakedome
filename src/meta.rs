//! Column and table information: `FieldMeta` built from column definitions, `VirtualFieldMeta` and
//! `Lifecycle`. The Dome names the managed columns in `Dome::initialize`: cakedome guesses nothing
//! from table or column names.

use chrono::{DateTime, Utc};
use sea_orm::sea_query::{ArrayType, SimpleExpr};
use sea_orm::{
    ColumnTrait, ColumnType, EntityTrait, IdenStatic, Iterable, ModelTrait, Order,
    PrimaryKeyToColumn,
};
use serde_json::Value;

use crate::clock;
use crate::dome::DomeEntity;
use crate::key::KeyKind;
use crate::marshal::field_names;
use crate::registry::EntityMeta;
use crate::repo::RepoError;

/// Returns the column of `E` named `name`, or `None`.
pub(crate) fn column_named<E: EntityTrait>(name: &str) -> Option<E::Column> {
    E::Column::iter().find(|c| c.as_str() == name)
}

/// The soft-delete flag of a table and how it marks a deleted row.
pub(crate) struct SoftDeleteFlag<C> {
    pub(crate) column: C,
    mark: Mark,
}

enum Mark {
    /// The value in a deleted row. A row with NULL is neither active nor deleted.
    Boolean(bool),
    /// The time of the delete, in a column of this Rust type; NULL in an active row.
    Time(ArrayType),
}

impl<C: ColumnTrait> SoftDeleteFlag<C> {
    pub(crate) fn is_active(&self) -> SimpleExpr {
        match self.mark {
            Mark::Boolean(deleted) => self.column.eq(!deleted),
            Mark::Time(_) => self.column.is_null(),
        }
    }

    pub(crate) fn is_deleted(&self) -> SimpleExpr {
        match self.mark {
            Mark::Boolean(deleted) => self.column.eq(deleted),
            Mark::Time(_) => self.column.is_not_null(),
        }
    }

    pub(crate) fn active_value(&self) -> sea_orm::Value {
        match &self.mark {
            Mark::Boolean(deleted) => (!deleted).into(),
            // A NULL of another type is not equal to the one of the column.
            Mark::Time(rust_type) => clock::value_for(rust_type, DateTime::UNIX_EPOCH).as_null(),
        }
    }

    pub(crate) fn deleted_value(&self, now: DateTime<Utc>) -> sea_orm::Value {
        match &self.mark {
            Mark::Boolean(deleted) => (*deleted).into(),
            Mark::Time(rust_type) => clock::value_for(rust_type, now),
        }
    }
}

/// Returns the soft-delete flag of `meta` with its column of `E`, or `None` for `HardDelete`.
///
/// Fails when the flag names no column of `E`, so a table whose settings do not fit `E` is neither
/// read without the flag nor deleted physically.
pub(crate) fn soft_delete_flag<E: EntityTrait>(
    meta: &EntityMeta,
) -> Result<Option<SoftDeleteFlag<E::Column>>, RepoError> {
    let named = |name: &str| {
        column_named::<E>(name).ok_or_else(|| {
            RepoError::usage(format!(
                "{}: the flag column {name} does not exist",
                meta.name
            ))
        })
    };
    let (column, mark) = match meta.lifecycle {
        Lifecycle::HardDelete => return Ok(None),
        Lifecycle::SoftDelete { column, deleted } => (named(column)?, Mark::Boolean(deleted)),
        Lifecycle::SoftDeletedAt { column } => {
            let column = named(column)?;
            (column, Mark::Time(E::Model::get_value_type(column)))
        }
    };
    Ok(Some(SoftDeleteFlag { column, mark }))
}

/// Resolves the `uniques` groups to columns of `E`.
pub(crate) fn resolve_uniques<E: EntityTrait>(groups: &[Vec<&'static str>]) -> Vec<Vec<E::Column>> {
    let column = |name: &&str| column_named::<E>(name).expect("the column is in fields_of");
    groups
        .iter()
        .map(|group| group.iter().map(column).collect())
        .collect()
}

/// How a table deletes rows, set by `DomeConfig::hard_delete`, `soft_deleted_when_false`,
/// `soft_deleted_when_true` and `soft_deleted_at`.
///
/// The column is the one the Dome names; nothing is guessed from column names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lifecycle {
    /// No flag; delete is physical. The default.
    HardDelete,
    /// `column` is a soft-delete flag managed by the Repo: set to `deleted` on a delete and to the
    /// opposite on an add or a restore. Reads leave out the deleted rows, unless
    /// `Find::with_deleted` or `only_deleted` asks for them.
    ///
    /// Make the column NOT NULL: a row with NULL counts neither as active nor as deleted.
    SoftDelete {
        column: &'static str,
        /// The value of the flag in a deleted row.
        deleted: bool,
    },
    /// `column` holds the time of the delete, and NULL while the row is not deleted. The Repo manages
    /// it: a delete sets it to the current time, and an add or a restore to NULL. Reads leave out
    /// the deleted rows as with `SoftDelete`.
    SoftDeletedAt { column: &'static str },
}

impl Lifecycle {
    pub(crate) fn flag_column(self) -> Option<&'static str> {
        match self {
            Lifecycle::HardDelete => None,
            Lifecycle::SoftDelete { column, .. } | Lifecycle::SoftDeletedAt { column } => {
                Some(column)
            }
        }
    }
}

/// Information about one column (field), built from its definition at registration; `DomeConfig`
/// sets `default` etc.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldMeta {
    /// The name of the column in the database.
    pub name: &'static str,
    /// The key of the column in the JSON of a row and in the input of `Repo::patch`: the name of
    /// the field in the Model, or the one that serde gives it (`serde(rename)`,
    /// `serde(rename_all)`).
    pub json_key: &'static str,
    /// The type in the column definition of the Entity.
    pub column_type: ColumnType,
    /// Whether the column definition of the Entity allows NULL.
    pub nullable: bool,
    pub primary_key: bool,
    /// `read_only` on input: the created/modified columns, which cakedome sets unless the
    /// application gives a value, and the soft-delete column.
    pub managed: bool,
    /// Left out of output and schema for every user, and `unknown` on input. The code of the
    /// application still reads and writes it (`DomeConfig::hidden`).
    pub hidden: bool,
    /// The default for an add that omits the column (JSON).
    pub default: Option<Value>,
    /// What SeaORM calls the Rust type. An array has that of its elements.
    pub(crate) value_type: ArrayType,
    /// Whether the `Deserialize` of the Model reads the column.
    pub(crate) deserialized: bool,
    /// Whether the column definition of the Entity has a default, which the database sets.
    pub(crate) database_default: bool,
    /// The value of `DomeConfig::json_example`.
    pub(crate) example: Option<Value>,
}

impl FieldMeta {
    /// Whether the Rust type is one of `types`, and not an array of it.
    pub(crate) fn is_one_of(&self, types: &[ArrayType]) -> bool {
        !matches!(self.column_type, ColumnType::Array(_)) && types.contains(&self.value_type)
    }

    /// The kind of key the column can be: a primary key, a foreign key or the column one refers to.
    pub(crate) fn key_kind(&self) -> Option<KeyKind> {
        if matches!(self.column_type, ColumnType::Array(_)) {
            return None;
        }
        match self.value_type {
            ArrayType::BigInt => Some(KeyKind::BigInteger),
            ArrayType::Int => Some(KeyKind::Integer),
            ArrayType::BigUnsigned => Some(KeyKind::BigUnsigned),
            ArrayType::Unsigned => Some(KeyKind::Unsigned),
            ArrayType::Uuid => Some(KeyKind::Uuid),
            ArrayType::String => {
                let is_string = matches!(
                    self.column_type,
                    ColumnType::String(_) | ColumnType::Char(_)
                );
                is_string.then_some(KeyKind::String)
            }
            _ => None,
        }
    }

    /// The name of the type in a message about keys.
    pub(crate) fn key_type_name(&self) -> String {
        match self.key_kind() {
            Some(kind) => kind.as_str().to_string(),
            None => format!("{:?}", self.column_type),
        }
    }
}

/// A virtual field registered with `DomeConfig::virtual_field`: a value computed per row, shown
/// read-only beside the columns and never written.
#[derive(Clone, Debug, PartialEq)]
pub struct VirtualFieldMeta {
    /// The name, also the JSON key.
    pub name: &'static str,
    /// The type SeaORM gives the Rust value type: a string has no length, and a decimal no digits.
    pub column_type: ColumnType,
    /// Whether the value type is an `Option`.
    pub nullable: bool,
}

/// Builds the `FieldMeta` of every column of `E` in definition order.
///
/// What `DomeConfig` sets at registration (`managed`, `hidden`, `default`, `example`)
/// is left out.
pub(crate) fn fields_of<E: DomeEntity>() -> Vec<FieldMeta> {
    let deserialized = field_names::<E::Model>().unwrap_or_default();
    let primary: Vec<&'static str> = E::PrimaryKey::iter()
        .map(|k| k.into_column().as_str())
        .collect();
    E::Column::iter()
        .map(|column| {
            let name = column.as_str();
            let json_key = column.json_key();
            let def = column.def();
            FieldMeta {
                name,
                json_key,
                column_type: def.get_column_type().clone(),
                nullable: def.is_null(),
                primary_key: primary.contains(&name),
                managed: false,
                hidden: false,
                default: None,
                value_type: E::Model::get_value_type(column),
                deserialized: deserialized.contains(&json_key),
                database_default: def.get_column_default().is_some(),
                example: None,
            }
        })
        .collect()
}

/// Returns the default order of `E`: `meta.order_column` (ascending) then the columns of the primary
/// key, or those alone.
pub(crate) fn default_order<E: EntityTrait>(meta: &EntityMeta) -> Vec<(E::Column, Order)> {
    let order = meta.order_column.and_then(column_named::<E>);
    let key = E::PrimaryKey::iter().map(PrimaryKeyToColumn::into_column);
    order
        .into_iter()
        .chain(key)
        .map(|column| (column, Order::Asc))
        .collect()
}

// The condition that leaves out the soft-deleted rows, if the table has soft delete.
pub(crate) fn not_deleted<E: EntityTrait>(
    meta: &EntityMeta,
) -> Result<Option<SimpleExpr>, RepoError> {
    Ok(soft_delete_flag::<E>(meta)?.map(|flag| flag.is_active()))
}

#[cfg(test)]
mod tests {
    use sea_orm::prelude::async_trait::async_trait;

    use super::*;
    use crate::context::Context;
    use crate::dome::Dome;
    use crate::policy::Action;
    use crate::registry::Registry;
    use crate::repo::RepoError;

    mod items {
        use sea_orm::entity::prelude::*;
        use serde::{Deserialize, Serialize};

        #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
        #[sea_orm(table_name = "items")]
        pub struct Model {
            #[sea_orm(primary_key)]
            pub id: i64,
            pub position: i32,
        }

        #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
        pub enum Relation {}

        impl ActiveModelBehavior for ActiveModel {}
    }

    struct Items;

    #[async_trait]
    impl Dome for Items {
        type Entity = items::Entity;

        async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
            Ok(true)
        }
    }

    #[test]
    fn column_named_finds_a_column_by_its_name() {
        let found = |name| column_named::<items::Entity>(name).map(|c| c.as_str());

        assert_eq!(found("position"), Some("position"));
        assert_eq!(found("no_such_column"), None);
    }

    #[test]
    fn the_default_order_is_the_order_column_then_the_primary_key() {
        let order = |registry: &Registry| -> Vec<(&str, Order)> {
            default_order::<items::Entity>(registry.meta_of::<items::Entity>().unwrap())
                .into_iter()
                .map(|(column, order)| (column.as_str(), order))
                .collect()
        };
        let mut plain = Registry::new();
        plain.add(Items);
        let mut ordered = Registry::new();
        ordered.add(Items).order_column(items::Column::Position);

        assert_eq!(order(&plain), [("id", Order::Asc)]);
        assert_eq!(
            order(&ordered),
            [("position", Order::Asc), ("id", Order::Asc)]
        );
    }
}

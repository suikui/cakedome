//! Column and table information: `FieldMeta` built from column definitions, `VirtualFieldMeta` and
//! `Lifecycle`. The Dome names the managed columns in `Dome::initialize`: cakedome guesses nothing
//! from table or column names.

pub use crate::field_kind::FieldKind;

use sea_orm::sea_query::SimpleExpr;
use sea_orm::{
    ColumnTrait, ColumnType, EntityTrait, IdenStatic, Iterable, Order, PrimaryKeyToColumn,
};
use serde_json::Value;

use crate::field_kind::{kind_of, sample_of};
use crate::registry::EntityMeta;
use crate::repo::RepoError;

/// Returns the column of `E` named `name`, or `None`.
pub(crate) fn column_named<E: EntityTrait>(name: &str) -> Option<E::Column> {
    E::Column::iter().find(|c| c.as_str() == name)
}

/// The soft-delete flag of a table and which of its values marks a deleted row. A row with NULL is
/// neither active nor deleted.
#[derive(Clone, Copy)]
pub(crate) struct SoftDeleteFlag<C> {
    pub(crate) column: C,
    deleted: bool,
}

impl<C: ColumnTrait> SoftDeleteFlag<C> {
    pub(crate) fn is_active(self) -> SimpleExpr {
        self.column.eq(self.active_value())
    }

    pub(crate) fn is_deleted(self) -> SimpleExpr {
        self.column.eq(self.deleted_value())
    }

    pub(crate) fn active_value(self) -> sea_orm::Value {
        (!self.deleted).into()
    }

    pub(crate) fn deleted_value(self) -> sea_orm::Value {
        self.deleted.into()
    }
}

/// Returns the soft-delete flag of `meta` with its column of `E`, or `None` for `HardDelete`.
///
/// Fails when the flag names no column of `E`, so a table whose settings do not fit `E` is neither
/// read without the flag nor deleted physically.
pub(crate) fn soft_delete_flag<E: EntityTrait>(
    meta: &EntityMeta,
) -> Result<Option<SoftDeleteFlag<E::Column>>, RepoError> {
    let Lifecycle::SoftDelete {
        column: name,
        deleted,
    } = meta.lifecycle
    else {
        return Ok(None);
    };
    let column = column_named::<E>(name).ok_or_else(|| {
        RepoError::usage(format!(
            "{}: the flag column {name} does not exist",
            meta.name
        ))
    })?;
    Ok(Some(SoftDeleteFlag { column, deleted }))
}

/// Resolves the `uniques` groups to columns of `E`.
pub(crate) fn resolve_uniques<E: EntityTrait>(groups: &[Vec<&'static str>]) -> Vec<Vec<E::Column>> {
    let column = |name: &&str| column_named::<E>(name).expect("the column is in fields_of");
    groups
        .iter()
        .map(|group| group.iter().map(column).collect())
        .collect()
}

/// How a table deletes rows, set by `DomeConfig::hard_delete`, `soft_deleted_when_false` and
/// `soft_deleted_when_true`.
///
/// The flag column is the one the Dome names; nothing is guessed from column names.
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
}

impl Lifecycle {
    pub(crate) fn flag_column(self) -> Option<&'static str> {
        match self {
            Lifecycle::HardDelete => None,
            Lifecycle::SoftDelete { column, .. } => Some(column),
        }
    }
}

/// Information about one column (field), built from its definition at registration; `DomeConfig`
/// sets `default` etc.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldMeta {
    /// The column name, also the JSON key.
    pub name: &'static str,
    /// The type in the column definition of the Entity.
    pub column_type: ColumnType,
    /// How cakedome converts the values, decided by `column_type`.
    pub kind: FieldKind,
    /// Whether NULL is allowed.
    pub nullable: bool,
    pub primary_key: bool,
    /// `read_only` on input: the created/modified columns, which cakedome sets unless the
    /// application gives a value, and the soft-delete flag.
    pub managed: bool,
    /// The soft-delete flag: left out of output, schema and initial values, and `read_only` on
    /// input.
    pub internal: bool,
    /// Never shown or written; treated as nonexistent by the API.
    pub hidden: bool,
    /// The default for an add that omits the column (JSON).
    pub default: Option<Value>,
}

/// A virtual field registered with `DomeConfig::virtual_field`: a value computed per row, shown
/// read-only beside the columns and never written.
#[derive(Clone, Debug, PartialEq)]
pub struct VirtualFieldMeta {
    /// The name, also the JSON key.
    pub name: &'static str,
    /// The type SeaORM gives the Rust value type: a string has no length, and a decimal has the
    /// digits given to `VirtualFieldConfig::decimal`.
    pub column_type: ColumnType,
    /// Whether the value type is an `Option`.
    pub nullable: bool,
}

/// Builds the `FieldMeta` of every column of `E` in definition order.
///
/// `managed` and `internal` are false and `default` is `None`; registration sets them from
/// `DomeConfig`. Panics for a column type that has no `FieldKind`.
pub(crate) fn fields_of<E: EntityTrait>() -> Vec<FieldMeta> {
    let table = E::default().table_name().to_string();
    let primary: Vec<&'static str> = E::PrimaryKey::iter()
        .map(|k| k.into_column().as_str())
        .collect();
    E::Column::iter()
        .map(|column| {
            let name = column.as_str();
            let def = column.def();
            let column_type = def.get_column_type();
            let kind = kind_of(column_type).unwrap_or_else(|| match column_type {
                ColumnType::Decimal(None) => panic!(
                    "{table}.{name}: decimal precision and scale are missing; add column_type = \"Decimal(Some((10, 2)))\" to the entity column"
                ),
                other => panic!("{table}.{name}: unsupported column type: {other:?}"),
            });
            FieldMeta {
                name,
                column_type: column_type.clone(),
                kind,
                nullable: def.is_null(),
                primary_key: primary.contains(&name),
                managed: false,
                internal: false,
                hidden: false,
                default: None,
            }
        })
        .collect()
}

/// Returns the default order of `E`: `meta.order_column` (ascending) then the primary key, or the
/// primary key alone.
pub(crate) fn default_order<E: EntityTrait>(meta: &EntityMeta) -> Vec<(E::Column, Order)> {
    let pk = E::PrimaryKey::iter()
        .next()
        .expect("the entity has a primary key")
        .into_column();
    match meta.order_column.and_then(column_named::<E>) {
        Some(order) => vec![(order, Order::Asc), (pk, Order::Asc)],
        None => vec![(pk, Order::Asc)],
    }
}

// The condition that leaves out the soft-deleted rows, if the table is `SoftDelete`.
pub(crate) fn not_deleted<E: EntityTrait>(
    meta: &EntityMeta,
) -> Result<Option<SimpleExpr>, RepoError> {
    Ok(soft_delete_flag::<E>(meta)?.map(SoftDeleteFlag::is_active))
}

/// Run at registration because SeaORM's `ActiveModel::set` panics on a type mismatch at runtime.
pub(crate) fn check_value_types<E: EntityTrait>(table: &str, fields: &[FieldMeta]) {
    use sea_orm::ActiveModelTrait;

    for field in fields {
        let Some(column) = column_named::<E>(field.name) else {
            continue;
        };
        let (sample, rust_type) = sample_of(field.kind);
        let mut am = <E::ActiveModel as ActiveModelTrait>::default();
        if let Err(e) = am.try_set(column, sample) {
            let option = if field.nullable {
                format!("(nullable, so Option<{rust_type}>)")
            } else {
                String::new()
            };
            panic!(
                "{table}.{}: the Rust type does not match the value type cakedome writes (use {rust_type} for a {} column) {option}: {e}",
                field.name,
                field.kind.as_str()
            );
        }
    }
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

        #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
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

//! Column and table information: `column_named`, `Lifecycle`, `FieldMeta` built from column
//! definitions (`fields_of`) and the default order. The Dome names the managed columns in
//! `Dome::initialize`: cakedome guesses nothing from table or column names.

use sea_orm::sea_query::{SimpleExpr, StringLen};
use sea_orm::{
    ColumnTrait, ColumnType, DbErr, EntityTrait, IdenStatic, Iterable, Order, PrimaryKeyToColumn,
};
use serde_json::Value;

use crate::registry::EntityMeta;

/// Returns the column of `E` named `name`, or `None`.
pub fn column_named<E: EntityTrait>(name: &str) -> Option<E::Column> {
    E::Column::iter().find(|c| c.as_str() == name)
}

/// Returns the flag column of `meta` as a column of `E`, or `None` for `HardDelete`.
///
/// Fails when the flag names no column of `E`, so a table whose settings do not fit `E` is neither
/// read without the flag nor deleted physically.
pub(crate) fn flag_column<E: EntityTrait>(meta: &EntityMeta) -> Result<Option<E::Column>, DbErr> {
    let Some(name) = meta.lifecycle.flag_column() else {
        return Ok(None);
    };
    column_named::<E>(name).map(Some).ok_or_else(|| {
        DbErr::Custom(format!(
            "{}: the flag column {name} does not exist",
            meta.name
        ))
    })
}

/// Returns the soft-delete flag column of `meta` as a column of `E`, or `None` unless the table is
/// `SoftDelete`.
pub(crate) fn soft_delete_column<E: EntityTrait>(
    meta: &EntityMeta,
) -> Result<Option<E::Column>, DbErr> {
    match meta.lifecycle {
        Lifecycle::SoftDelete(_) => flag_column::<E>(meta),
        Lifecycle::HardDelete | Lifecycle::Activatable(_) => Ok(None),
    }
}

/// Resolves the `uniques` or `warn_duplicates` groups (`role` is `unique` or `warn_duplicates`) to
/// columns of `E`.
///
/// Fails on a name that is not a column of `E` or an empty group, so a misconfigured group stops
/// saves instead of being skipped.
pub(crate) fn resolve_groups<E: EntityTrait>(
    groups: &[Vec<&'static str>],
    role: &str,
) -> Result<Vec<Vec<E::Column>>, DbErr> {
    let table = E::default().table_name();
    groups
        .iter()
        .map(|group| {
            if group.is_empty() {
                return Err(DbErr::Custom(format!("{table}: empty {role} group")));
            }
            group
                .iter()
                .map(|name| {
                    column_named::<E>(name).ok_or_else(|| {
                        DbErr::Custom(format!("{table}: {role} column {name} does not exist"))
                    })
                })
                .collect()
        })
        .collect()
}

/// How a table deletes rows, set by `DomeConfig::hard_delete`, `soft_delete` and `activatable`.
///
/// The flag column is the one the Dome names; nothing is guessed from column names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lifecycle {
    /// No flag; delete is physical. The default.
    HardDelete,
    /// The flag column is a soft-delete flag managed by the Repo: set to true on an add and to
    /// false on a delete. Reads and lists target active rows only.
    SoftDelete(&'static str),
    /// The flag column means "usable": inactive rows are still found, got and saved, and it is a
    /// normal writable column, set to true on an add that leaves it unset. Nothing is deleted.
    Activatable(&'static str),
}

impl Lifecycle {
    pub(crate) fn flag_column(self) -> Option<&'static str> {
        match self {
            Lifecycle::HardDelete => None,
            Lifecycle::SoftDelete(column) | Lifecycle::Activatable(column) => Some(column),
        }
    }
}

/// The type of a field, decided by the DB column type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FieldKind {
    /// A string with a length limit (VARCHAR(n)).
    String {
        max_length: u32,
    },
    /// A long string (TEXT), at most 65,535 bytes.
    Text,
    /// A 32-bit integer.
    Integer,
    /// A 64-bit integer.
    BigInteger,
    /// UUID (BINARY(16)); JSON is a lowercase hyphenated string.
    Uuid,
    Boolean,
    /// A date (`YYYY-MM-DD`).
    Date,
    /// A UTC datetime with microseconds.
    DateTime,
    /// A double (f64); JSON is a number.
    Double,
    /// A JSON object or array.
    Json,
    /// DECIMAL(precision, scale); JSON is a string padded to `scale` digits.
    Decimal {
        precision: u32,
        scale: u32,
    },
}

impl FieldKind {
    /// Returns a lowercase name of the kind, used in cakedome's messages. An application may use it
    /// in its own JSON.
    pub fn as_str(&self) -> &'static str {
        match self {
            FieldKind::String { .. } => "string",
            FieldKind::Text => "text",
            FieldKind::Integer => "integer",
            FieldKind::BigInteger => "big_integer",
            FieldKind::Uuid => "uuid",
            FieldKind::Boolean => "boolean",
            FieldKind::Date => "date",
            FieldKind::DateTime => "datetime",
            FieldKind::Double => "double",
            FieldKind::Json => "json",
            FieldKind::Decimal { .. } => "decimal",
        }
    }
}

/// Information about one column (field), built by `fields_of`; registration sets `label` etc.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldMeta {
    /// The column name, also the JSON key.
    pub name: &'static str,
    /// The display name; defaults to the column name.
    pub label: String,
    pub kind: FieldKind,
    /// Whether NULL is allowed.
    pub nullable: bool,
    pub primary_key: bool,
    /// Not written by the caller: the created/modified columns, which `before_save` may set, and
    /// the soft-delete flag.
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
    /// The display name: the `label` of the registration, else the label dictionary given to
    /// `Registry::new` (looked up by the name), else the name.
    pub label: String,
    pub kind: VirtualKind,
    /// Whether the value type is an `Option`.
    pub nullable: bool,
}

/// The type of a virtual field, decided by its Rust value type.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum VirtualKind {
    String,
    /// `i32`.
    Integer,
    /// `i64`.
    BigInteger,
    Boolean,
    /// A date (`YYYY-MM-DD`).
    Date,
    /// A UTC datetime with microseconds.
    DateTime,
    /// A decimal with the digits given to `VirtualFieldConfig::decimal`; JSON is a string padded
    /// to `scale` digits.
    Decimal {
        precision: u32,
        scale: u32,
    },
}

impl VirtualKind {
    /// Returns a lowercase name of the kind (one of the names of `FieldKind::as_str`), used in
    /// cakedome's messages. An application may use it in its own JSON.
    pub fn as_str(&self) -> &'static str {
        match self {
            VirtualKind::String => "string",
            VirtualKind::Integer => "integer",
            VirtualKind::BigInteger => "big_integer",
            VirtualKind::Boolean => "boolean",
            VirtualKind::Date => "date",
            VirtualKind::DateTime => "datetime",
            VirtualKind::Decimal { .. } => "decimal",
        }
    }
}

/// Builds the `FieldMeta` of every column of `E` in definition order.
///
/// The kind comes from the column type: `String(N)` or `Char(Some(n))` to `String`, `Text`,
/// `Integer`, `BigInteger`, `Uuid`, `Boolean`, `Date`, `TimestampWithTimeZone` to `DateTime`,
/// `Double`, `Json` or `JsonBinary` to `Json`, `Decimal(Some((p, s)))` to `Decimal`. `managed` and
/// `internal` are false and `default` is `None`; registration sets them from `DomeConfig`.
///
/// Panics naming `table.column` for an unsupported type, a string without a length or a
/// `Decimal(None)`, so a misconfiguration surfaces at startup. Use `column_type =
/// "String(StringLen::N(n))"` or `"Decimal(Some((10, 2)))"` on the entity column.
pub fn fields_of<E: EntityTrait>() -> Vec<FieldMeta> {
    let table = E::default().table_name().to_string();
    let primary: Vec<&'static str> = E::PrimaryKey::iter()
        .map(|k| k.into_column().as_str())
        .collect();
    E::Column::iter()
        .map(|column| {
            let name = column.as_str();
            let def = column.def();
            let kind = match def.get_column_type() {
                ColumnType::String(StringLen::N(n)) => FieldKind::String { max_length: *n },
                ColumnType::Char(Some(n)) => FieldKind::String { max_length: *n },
                ColumnType::Uuid => FieldKind::Uuid,
                ColumnType::Text => FieldKind::Text,
                ColumnType::Integer => FieldKind::Integer,
                ColumnType::BigInteger => FieldKind::BigInteger,
                ColumnType::Boolean => FieldKind::Boolean,
                ColumnType::Date => FieldKind::Date,
                ColumnType::TimestampWithTimeZone => FieldKind::DateTime,
                ColumnType::Double => FieldKind::Double,
                ColumnType::Json | ColumnType::JsonBinary => FieldKind::Json,
                ColumnType::Decimal(Some((p, s))) => FieldKind::Decimal {
                    precision: *p,
                    scale: *s,
                },
                ColumnType::Decimal(None) => panic!(
                    "{table}.{name}: decimal precision and scale are missing; add column_type = \"Decimal(Some((10, 2)))\" to the entity column"
                ),
                other => panic!("{table}.{name}: unsupported column type: {other:?}"),
            };
            FieldMeta {
                name,
                label: name.to_string(),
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
pub fn default_order<E: EntityTrait>(meta: &EntityMeta) -> Vec<(E::Column, Order)> {
    let pk = E::PrimaryKey::iter()
        .next()
        .expect("the entity has a primary key")
        .into_column();
    match meta.order_column.and_then(column_named::<E>) {
        Some(order) => vec![(order, Order::Asc), (pk, Order::Asc)],
        None => vec![(pk, Order::Asc)],
    }
}

pub(crate) fn active_filter<E: EntityTrait>(meta: &EntityMeta) -> Option<SimpleExpr> {
    match meta.lifecycle {
        Lifecycle::Activatable(flag) => column_named::<E>(flag).map(|c| c.eq(true)),
        Lifecycle::HardDelete | Lifecycle::SoftDelete(_) => None,
    }
}

/// A sample non-null value of the Rust type cakedome writes for each kind, and the name of the Rust
/// type the column must use. SeaORM's `Value` does not change kind on null.
fn sample_of(kind: FieldKind) -> (sea_orm::Value, &'static str) {
    use chrono::{DateTime, NaiveDate, Utc};
    match kind {
        FieldKind::String { .. } | FieldKind::Text => (String::new().into(), "String"),
        FieldKind::Integer => (0_i32.into(), "i32"),
        FieldKind::BigInteger => (0_i64.into(), "i64"),
        FieldKind::Uuid => (uuid::Uuid::nil().into(), "Uuid"),
        FieldKind::Boolean => (false.into(), "bool"),
        FieldKind::Date => (NaiveDate::default().into(), "NaiveDate"),
        FieldKind::DateTime => (DateTime::<Utc>::default().into(), "DateTime<Utc>"),
        FieldKind::Double => (0.0_f64.into(), "f64"),
        FieldKind::Json => (serde_json::Value::Null.into(), "Json"),
        FieldKind::Decimal { .. } => (sea_orm::prelude::Decimal::ZERO.into(), "Decimal"),
    }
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

//! `FieldKind` and everything that differs by kind: the name, the column types, the Rust value and
//! its conversion from and to JSON. A new kind is added in this file alone.

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, SubsecRound, Timelike, Utc};
use sea_orm::prelude::Decimal;
use sea_orm::sea_query::{StringLen, ValueType};
use sea_orm::{ColumnType, DbBackend, Value};
use serde_json::{Map, Value as Json};
use uuid::Uuid;

use crate::messages::{Messages, params};

/// The most bytes of a `Text` column on MySQL.
const MYSQL_TEXT_MAX_BYTES: usize = 65_535;
/// The other text types of MySQL, which an Entity names with `custom(..)`, and their most bytes.
const CUSTOM_TEXT_TYPES: [(&str, usize); 3] = [
    ("TINYTEXT", 255),
    ("MEDIUMTEXT", 16_777_215),
    ("LONGTEXT", 4_294_967_295),
];
const DATETIME_FORMAT: &str = "%Y-%m-%dT%H:%M:%S%.6fZ";
const NAIVE_DATETIME_FORMAT: &str = "%Y-%m-%dT%H:%M:%S%.6f";

/// The type of a field, decided by the column type of the Entity.
///
/// `String(N)` and `Char(Some(n))` are `String`, `TimestampWithTimeZone` and `Timestamp` are
/// `DateTime`, the column type `DateTime` is `NaiveDateTime`, `JsonBinary` is `Json` and
/// `Decimal(Some((p, s)))` is `Decimal`; the others have the name of their column type. The text
/// types of MySQL, `custom("TINYTEXT")`, `custom("MEDIUMTEXT")` and `custom("LONGTEXT")` in any
/// case, are `Text`.
///
/// `Registry::add` panics, naming `table.column`, for any other column type, a string without a
/// length and a `Decimal(None)`. Use `column_type = "String(StringLen::N(n))"` or
/// `"Decimal(Some((10, 2)))"` on the entity column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FieldKind {
    /// A string with a length limit (VARCHAR(n)).
    String {
        max_length: u32,
    },
    /// A long string. The column type sets the most bytes `Repo::patch` accepts: 65,535 for `Text`
    /// on MySQL and no limit on another database, and on every database 255 for `TINYTEXT`,
    /// 16,777,215 for `MEDIUMTEXT` and 4,294,967,295 for `LONGTEXT`.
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
    /// A UTC datetime with microseconds (`DateTime<Utc>`); JSON ends in `Z`. A `TIMESTAMP` of
    /// PostgreSQL cannot be read as one: use `NaiveDateTime`.
    DateTime,
    /// A datetime with microseconds and no offset (`NaiveDateTime`), as in a `DATETIME` of MySQL or
    /// a `TIMESTAMP` of PostgreSQL; JSON has no offset either. cakedome does not decide which
    /// offset the time is in, but a creation or update time that it sets is the UTC time.
    NaiveDateTime,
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
            FieldKind::NaiveDateTime => "naive_datetime",
            FieldKind::Double => "double",
            FieldKind::Json => "json",
            FieldKind::Decimal { .. } => "decimal",
        }
    }
}

/// Returns the kind of a column type, or `None` for an unsupported type, a string without a length
/// or a decimal without digits.
pub(crate) fn kind_of(column_type: &ColumnType) -> Option<FieldKind> {
    Some(match column_type {
        ColumnType::String(StringLen::N(n)) => FieldKind::String { max_length: *n },
        ColumnType::Char(Some(n)) => FieldKind::String { max_length: *n },
        ColumnType::Uuid => FieldKind::Uuid,
        ColumnType::Text => FieldKind::Text,
        ColumnType::Custom(name) if custom_text_max_bytes(&name.to_string()).is_some() => {
            FieldKind::Text
        }
        ColumnType::Integer => FieldKind::Integer,
        ColumnType::BigInteger => FieldKind::BigInteger,
        ColumnType::Boolean => FieldKind::Boolean,
        ColumnType::Date => FieldKind::Date,
        ColumnType::TimestampWithTimeZone | ColumnType::Timestamp => FieldKind::DateTime,
        ColumnType::DateTime => FieldKind::NaiveDateTime,
        ColumnType::Double => FieldKind::Double,
        ColumnType::Json | ColumnType::JsonBinary => FieldKind::Json,
        ColumnType::Decimal(Some((p, s))) => FieldKind::Decimal {
            precision: *p,
            scale: *s,
        },
        _ => return None,
    })
}

fn custom_text_max_bytes(name: &str) -> Option<usize> {
    CUSTOM_TEXT_TYPES
        .iter()
        .find(|(text_type, _)| text_type.eq_ignore_ascii_case(name))
        .map(|(_, max)| *max)
}

/// The most bytes of a `FieldKind::Text` column, if it has a limit.
fn text_max_bytes(column_type: &ColumnType, backend: Option<DbBackend>) -> Option<usize> {
    match column_type {
        ColumnType::Custom(name) => custom_text_max_bytes(&name.to_string()),
        _ => (backend == Some(DbBackend::MySql)).then_some(MYSQL_TEXT_MAX_BYTES),
    }
}

/// A sample non-null value of the Rust type cakedome writes for each kind, and the name of the Rust
/// type the column must use. SeaORM's `Value` does not change kind on null.
pub(crate) fn sample_of(kind: FieldKind) -> (Value, &'static str) {
    match kind {
        FieldKind::String { .. } | FieldKind::Text => (String::new().into(), "String"),
        FieldKind::Integer => (0_i32.into(), "i32"),
        FieldKind::BigInteger => (0_i64.into(), "i64"),
        FieldKind::Uuid => (Uuid::nil().into(), "Uuid"),
        FieldKind::Boolean => (false.into(), "bool"),
        FieldKind::Date => (NaiveDate::default().into(), "NaiveDate"),
        FieldKind::DateTime => (DateTime::<Utc>::default().into(), "DateTime<Utc>"),
        FieldKind::NaiveDateTime => (NaiveDateTime::default().into(), "NaiveDateTime"),
        FieldKind::Double => (0.0_f64.into(), "f64"),
        FieldKind::Json => (Json::Null.into(), "Json"),
        FieldKind::Decimal { .. } => (Decimal::ZERO.into(), "Decimal"),
    }
}

pub(crate) fn null_value(kind: FieldKind) -> Value {
    sample_of(kind).0.as_null()
}

pub(crate) fn is_text(kind: FieldKind) -> bool {
    matches!(kind, FieldKind::String { .. } | FieldKind::Text)
}

pub(crate) fn value_to_json(kind: FieldKind, value: Value) -> Json {
    fn opt<T>(v: Value) -> Option<T>
    where
        Option<T>: ValueType,
    {
        <Option<T> as ValueType>::try_from(v).ok().flatten()
    }
    match kind {
        FieldKind::String { .. } | FieldKind::Text => opt::<String>(value).into(),
        FieldKind::Integer => opt::<i32>(value).into(),
        FieldKind::BigInteger => opt::<i64>(value).into(),
        FieldKind::Uuid => opt::<Uuid>(value).map(|u| u.to_string()).into(),
        FieldKind::Boolean => opt::<bool>(value).into(),
        FieldKind::Date => opt::<NaiveDate>(value)
            .map(|d| d.format("%Y-%m-%d").to_string())
            .into(),
        FieldKind::DateTime => opt::<DateTime<Utc>>(value)
            .map(|t| t.format(DATETIME_FORMAT).to_string())
            .into(),
        FieldKind::NaiveDateTime => opt::<NaiveDateTime>(value)
            .map(|t| t.format(NAIVE_DATETIME_FORMAT).to_string())
            .into(),
        FieldKind::Double => opt::<f64>(value).into(),
        FieldKind::Json => opt::<Json>(value).unwrap_or(Json::Null),
        FieldKind::Decimal { scale, .. } => opt::<Decimal>(value)
            .map(|mut d| {
                d.rescale(scale);
                d.to_string()
            })
            .into(),
    }
}

/// A failed conversion: error code, message, and the values used in the message.
pub(crate) type Rejected = (&'static str, String, Map<String, Json>);

/// What a conversion from JSON depends on besides the field.
#[derive(Clone, Copy)]
pub(crate) struct Conversion<'a> {
    pub(crate) messages: &'a Messages,
    /// `None` when not connected.
    pub(crate) backend: Option<DbBackend>,
}

/// Converts a value that is not null, under the rules of `Repo::patch`.
pub(crate) fn value_from_json(
    kind: FieldKind,
    column_type: &ColumnType,
    value: &Json,
    Conversion { messages, backend }: Conversion<'_>,
) -> Result<Value, Rejected> {
    let invalid = || ("type", messages.text("type"), Map::new());

    match kind {
        FieldKind::String { max_length } => {
            let s = value.as_str().ok_or_else(invalid)?;
            if let Some(too_long) = too_long(s, max_length, messages) {
                return Err(too_long);
            }
            Ok(Value::from(s))
        }
        FieldKind::Text => {
            let s = value.as_str().ok_or_else(invalid)?;
            if let Some(max) = text_max_bytes(column_type, backend)
                && s.len() > max
            {
                return Err(rejected(
                    messages,
                    "max_length",
                    "max_length.bytes",
                    params([("max", max.into()), ("unit", "bytes".into())]),
                ));
            }
            Ok(Value::from(s))
        }
        FieldKind::Integer => {
            let n = value.as_i64().ok_or_else(invalid)?;
            let n = <i32 as TryFrom<i64>>::try_from(n).map_err(|_| invalid())?;
            Ok(Value::from(n))
        }
        FieldKind::BigInteger => {
            let n = value.as_i64().ok_or_else(invalid)?;
            Ok(Value::from(n))
        }
        FieldKind::Uuid => {
            let s = value.as_str().ok_or_else(invalid)?;
            // `try_parse` also takes the braced and the `urn:uuid:` form.
            if s.len() != 36 && s.len() != 32 {
                return Err(invalid());
            }
            let u = Uuid::try_parse(s).map_err(|_| invalid())?;
            Ok(Value::from(u))
        }
        FieldKind::Boolean => {
            let b = value.as_bool().ok_or_else(invalid)?;
            Ok(Value::from(b))
        }
        FieldKind::Date => {
            let s = value.as_str().ok_or_else(invalid)?;
            let d = NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| invalid())?;
            if !storable_year(&d) || d.format("%Y-%m-%d").to_string() != s {
                return Err(invalid());
            }
            Ok(Value::from(d))
        }
        FieldKind::DateTime => {
            let s = value.as_str().ok_or_else(invalid)?;
            let t = utc_time(s).ok_or_else(invalid)?;
            Ok(Value::from(t))
        }
        FieldKind::NaiveDateTime => {
            let s = value.as_str().ok_or_else(invalid)?;
            // A value that already has an offset does not parse with a second one.
            let t = utc_time(&format!("{s}Z")).ok_or_else(invalid)?;
            Ok(Value::from(t.naive_utc()))
        }
        FieldKind::Json => {
            if !(value.is_object() || value.is_array()) {
                return Err(invalid());
            }
            Ok(Value::from(value.clone()))
        }
        FieldKind::Double => {
            let n = value.as_f64().ok_or_else(invalid)?;
            Ok(Value::from(n))
        }
        FieldKind::Decimal { precision, scale } => {
            let s = decimal_text(value).ok_or_else(invalid)?;
            let (int_digits, frac_digits) = decimal_digits(&s);
            if frac_digits > scale as usize {
                return Err(rejected(
                    messages,
                    "decimal_places",
                    "decimal_places",
                    params([("scale", scale.into())]),
                ));
            }
            let max_int = precision.saturating_sub(scale);
            if int_digits > max_int as usize {
                return Err(rejected(
                    messages,
                    "max_digits",
                    "max_digits",
                    params([("digits", max_int.into())]),
                ));
            }
            // `parse` rounds a value with more digits than `Decimal` holds.
            let d = Decimal::from_str_exact(without_trailing_zeros(&s)).map_err(|_| invalid())?;
            Ok(Value::from(d))
        }
    }
}

/// The `max_length` error of a string column, if `s` has more than `max_length` characters.
fn too_long(s: &str, max_length: u32, messages: &Messages) -> Option<Rejected> {
    (s.chars().count() > max_length as usize).then(|| {
        rejected(
            messages,
            "max_length",
            "max_length",
            params([("max", max_length.into()), ("unit", "chars".into())]),
        )
    })
}

fn rejected(
    messages: &Messages,
    code: &'static str,
    key: &str,
    params: Map<String, Json>,
) -> Rejected {
    (code, messages.text_params(key, &params), params)
}

fn decimal_text(value: &Json) -> Option<String> {
    let s = match value {
        Json::String(s) => s.clone(),
        Json::Number(n) => n.to_string(),
        _ => return None,
    };
    let body = s.strip_prefix('-').unwrap_or(&s);
    let (int, frac) = match body.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (body, None),
    };
    let digits = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit());
    (digits(int) && frac.is_none_or(digits)).then_some(s)
}

/// Returns the integer digits (without leading zeros) and fraction digits (without trailing zeros).
fn decimal_digits(s: &str) -> (usize, usize) {
    let body = s.strip_prefix('-').unwrap_or(s);
    let (int, frac) = body.split_once('.').unwrap_or((body, ""));
    (
        int.trim_start_matches('0').len(),
        frac.trim_end_matches('0').len(),
    )
}

fn without_trailing_zeros(s: &str) -> &str {
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.')
    } else {
        s
    }
}

/// Reads an RFC 3339 time, truncated to microseconds; `None` if it cannot be stored.
fn utc_time(s: &str) -> Option<DateTime<Utc>> {
    let t = DateTime::parse_from_rfc3339(s).ok()?;
    let t = t.with_timezone(&Utc).trunc_subsecs(6);
    (storable_year(&t) && !is_leap_second(&t)).then_some(t)
}

// MySQL's DATE and DATETIME end at 9999, and a negative year breaks the connection of sqlx-mysql,
// which cannot encode it.
fn storable_year(date: &impl Datelike) -> bool {
    (1..=9999).contains(&date.year())
}

// chrono reads the second 60 as the second 59 with a fraction over 1. MySQL refuses it, and
// PostgreSQL stores the next minute.
fn is_leap_second(time: &impl Timelike) -> bool {
    time.nanosecond() >= 1_000_000_000
}

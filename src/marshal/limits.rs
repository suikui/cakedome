//! The checks of a value that the `Deserialize` of the Model has read: what no database stores, or
//! not every one, and the limits in the column type.

use std::ops::RangeInclusive;
use std::str::FromStr;

use chrono::{Datelike, Local, NaiveDate, NaiveDateTime, SubsecRound, Timelike};
use sea_orm::prelude::Decimal;
use sea_orm::sea_query::StringLen;
use sea_orm::{ColumnType, DbBackend, Value};
use serde_json::Value as Json;

use super::errors::Refusal;

/// The most bytes of a `Text` or `Blob` column on MySQL.
const MYSQL_TEXT_MAX_BYTES: usize = 65_535;
/// The other text and byte types of MySQL, which an Entity names with `custom(..)`, and their most
/// bytes.
const CUSTOM_TYPES: [(&str, usize); 6] = [
    ("TINYTEXT", 255),
    ("MEDIUMTEXT", 16_777_215),
    ("LONGTEXT", 4_294_967_295),
    ("TINYBLOB", 255),
    ("MEDIUMBLOB", 16_777_215),
    ("LONGBLOB", 4_294_967_295),
];

/// The first and the last second of a `TIMESTAMP` of MySQL, in microseconds since 1970 in UTC. The last
/// one ends early, as a column without a fraction rounds up.
const MYSQL_TIMESTAMP: RangeInclusive<i64> = 1_000_000..=2_147_483_647_499_999;

/// The most levels of arrays and objects in json. It is the limit of MySQL, and holds on every
/// database.
const JSON_MAX_DEPTH: usize = 100;

/// The type of a column, or of the elements of its array.
#[derive(Clone, Copy)]
pub(super) struct Limits<'a> {
    column_type: &'a ColumnType,
    /// `None` when not connected.
    backend: Option<DbBackend>,
    /// The most levels of arrays and objects in a json value.
    json_depth: usize,
}

impl<'a> Limits<'a> {
    pub(super) fn of(column_type: &'a ColumnType, backend: Option<DbBackend>) -> Self {
        Self {
            column_type,
            backend,
            json_depth: JSON_MAX_DEPTH,
        }
    }

    /// Checks `value`, which was read from `json`. Returns the value to save instead when the
    /// column keeps less of it.
    pub(super) fn check(self, value: Value, json: Option<&Json>) -> Result<Option<Value>, Refusal> {
        let kept = match value {
            Value::Array(of, Some(mut elements)) => {
                let limits = match self.column_type {
                    ColumnType::Array(element) => Limits {
                        column_type: element,
                        ..self
                    },
                    // The column holds the array as one document, whose first level it is.
                    _ => Limits {
                        json_depth: self.json_depth.saturating_sub(1),
                        ..self
                    },
                };
                for (index, element) in elements.iter_mut().enumerate() {
                    let json = json.and_then(|json| json.get(index));
                    let kept = limits.check(element.clone(), json);
                    if let Some(kept) = kept.map_err(|refusal| refusal.at(index))? {
                        *element = kept;
                    }
                }
                Value::Array(of, Some(elements))
            }
            Value::String(Some(text)) => {
                self.check_text(&text)?;
                return Ok(None);
            }
            Value::Bytes(Some(bytes)) => {
                self.check_bytes(bytes.len())?;
                return Ok(None);
            }
            Value::Char(Some('\0')) => return Err(Refusal::new("type")),
            Value::Json(Some(document)) => {
                self.check_json(&document)?;
                if json.is_some_and(|json| loses_number(json, &document)) {
                    return Err(Refusal::new("type"));
                }
                return Ok(None);
            }
            Value::Float(Some(number)) if !number.is_finite() => return Err(Refusal::new("type")),
            Value::Double(Some(number)) if !number.is_finite() => return Err(Refusal::new("type")),
            Value::Decimal(Some(number)) => {
                if json.is_some_and(is_rounded) {
                    return Err(Refusal::new("type"));
                }
                self.check_digits(number)?.into()
            }
            Value::ChronoDate(Some(date)) => {
                check_year(date)?;
                return Ok(None);
            }
            Value::ChronoTime(Some(time)) => {
                check_second(time)?;
                time.trunc_subsecs(6).into()
            }
            Value::ChronoDateTime(Some(time)) => self.check_time(time)?.into(),
            Value::ChronoDateTimeUtc(Some(time)) => {
                self.check_time(time.naive_utc())?.and_utc().into()
            }
            Value::ChronoDateTimeLocal(Some(time)) => self
                .check_time(time.naive_utc())?
                .and_utc()
                .with_timezone(&Local)
                .into(),
            Value::ChronoDateTimeWithTimeZone(Some(time)) => self
                .check_time(time.naive_utc())?
                .and_utc()
                .fixed_offset()
                .into(),
            _ => return Ok(None),
        };
        Ok(Some(kept))
    }

    fn check_text(self, text: &str) -> Result<(), Refusal> {
        // PostgreSQL stores no NUL in text and json.
        if text.contains('\0') {
            return Err(Refusal::new("type"));
        }
        if let ColumnType::String(StringLen::N(max)) | ColumnType::Char(Some(max)) =
            self.column_type
            && text.chars().count() > *max as usize
        {
            let params = [("max", (*max).into()), ("unit", "chars".into())];
            return Err(Refusal::with("max_length", params));
        }
        self.check_bytes(text.len())
    }

    fn check_bytes(self, len: usize) -> Result<(), Refusal> {
        match self.max_bytes() {
            Some(max) if len > max => {
                let params = [("max", max.into()), ("unit", "bytes".into())];
                Err(Refusal::with("max_length", params).message("max_length.bytes"))
            }
            _ => Ok(()),
        }
    }

    /// The most bytes of a text or byte column, if it has a limit in bytes.
    fn max_bytes(self) -> Option<usize> {
        match self.column_type {
            ColumnType::Custom(name) => {
                let name = name.to_string();
                CUSTOM_TYPES
                    .iter()
                    .find(|(custom, _)| custom.eq_ignore_ascii_case(&name))
                    .map(|(_, max)| *max)
            }
            // sea-orm-cli writes a `BLOB` of MySQL as `Binary(255)`, the same as a `BINARY(255)`.
            ColumnType::Text | ColumnType::Blob | ColumnType::Binary(255) => {
                (self.backend == Some(DbBackend::MySql)).then_some(MYSQL_TEXT_MAX_BYTES)
            }
            ColumnType::Binary(max) | ColumnType::VarBinary(StringLen::N(max)) => {
                Some(*max as usize)
            }
            _ => None,
        }
    }

    fn check_json(self, json: &Json) -> Result<(), Refusal> {
        if is_storable(json, self.json_depth) {
            Ok(())
        } else {
            Err(Refusal::new("type"))
        }
    }

    /// Cuts a time in UTC, or without an offset, to microseconds.
    fn check_time(self, time: NaiveDateTime) -> Result<NaiveDateTime, Refusal> {
        check_year(time.date())?;
        check_second(time)?;
        let time = time.trunc_subsecs(6);
        let is_mysql_timestamp = self.backend == Some(DbBackend::MySql)
            && matches!(self.column_type, ColumnType::Timestamp);
        if is_mysql_timestamp && !MYSQL_TIMESTAMP.contains(&time.and_utc().timestamp_micros()) {
            return Err(Refusal::new("type"));
        }
        Ok(time)
    }

    /// Returns the number without trailing zeros, or as it is if the column has no digits.
    fn check_digits(self, number: Decimal) -> Result<Decimal, Refusal> {
        let (ColumnType::Decimal(Some((precision, scale)))
        | ColumnType::Money(Some((precision, scale)))) = self.column_type
        else {
            return Ok(number);
        };
        let number = number.normalize();
        if number.scale() > *scale {
            return Err(Refusal::with(
                "decimal_places",
                [("scale", (*scale).into())],
            ));
        }
        let max = precision.saturating_sub(*scale);
        let whole = number.trunc().abs();
        if !whole.is_zero() && whole.to_string().len() > max as usize {
            return Err(Refusal::with("max_digits", [("digits", max.into())]));
        }
        // A `NUMERIC(2, 4)` of PostgreSQL holds only numbers under 0.01. A limit too small for
        // `Decimal` leaves only 0.
        if precision < scale {
            let limit = Decimal::try_new(1, scale - precision);
            if limit.map_or(!number.is_zero(), |limit| number.abs() >= limit) {
                return Err(Refusal::new("type"));
            }
        }
        Ok(number)
    }
}

/// The names that serde_json gives a `RawValue` and, with `arbitrary_precision`, a number. It reads an
/// object whose first key is one of them as that value, or fails, and sqlx enables `raw_value`.
/// Wherever such a key is, it can be the first after the save: PostgreSQL and MySQL put shorter keys
/// first.
const PRIVATE_KEYS: [&str; 2] = [
    "$serde_json::private::RawValue",
    "$serde_json::private::Number",
];

/// Whether `json` has no NUL, no key that serde_json reads as something else, and at most `levels`
/// arrays and objects in one another.
fn is_storable(json: &Json, levels: usize) -> bool {
    let is_storable = |inner: &Json| is_storable(inner, levels - 1);
    match json {
        Json::Null | Json::Bool(_) | Json::Number(_) => true,
        Json::String(s) => !s.contains('\0'),
        Json::Array(_) | Json::Object(_) if levels == 0 => false,
        Json::Array(items) => items.iter().all(is_storable),
        Json::Object(map) => map.iter().all(|(key, v)| {
            !key.contains('\0') && !PRIVATE_KEYS.contains(&key.as_str()) && is_storable(v)
        }),
    }
}

/// Whether a number of `given` is null in `kept` because it is too large for an `f32`, which makes it
/// infinite, and serde writes that as null.
fn loses_number(given: &Json, kept: &Json) -> bool {
    match (given, kept) {
        (Json::Number(number), Json::Null) => number
            .as_f64()
            .is_none_or(|number| (number as f32).is_infinite()),
        (Json::Array(given), Json::Array(kept)) => {
            given.iter().zip(kept).any(|(g, k)| loses_number(g, k))
        }
        (Json::Object(given), Json::Object(kept)) => given
            .iter()
            .any(|(key, g)| kept.get(key).is_some_and(|k| loses_number(g, k))),
        _ => false,
    }
}

/// Whether `Decimal`, which holds about 28 digits, rounds the number when it is read.
fn is_rounded(json: &Json) -> bool {
    type DecimalError = <Decimal as FromStr>::Err;

    let text = match json {
        Json::String(text) => text.clone(),
        // Not as an `f64`, which has fewer digits than a number that serde_json read with
        // `arbitrary_precision`.
        Json::Number(number) => number.to_string(),
        _ => return false,
    };
    let (digits, exponent) = text.split_once(['e', 'E']).unwrap_or((&text, "0"));
    let digits = if digits.contains('.') {
        digits.trim_end_matches('0')
    } else {
        digits
    };
    // `from_scientific` rounds the digits without an error, but not the decimal places that the
    // exponent adds.
    let exact = Decimal::from_str_exact(digits)
        .and_then(|_| Decimal::from_scientific(&format!("{digits}e{exponent}")));
    matches!(
        exact,
        Err(DecimalError::Underflow | DecimalError::ScaleExceedsMaximumPrecision(_))
    )
}

// MySQL's DATE and DATETIME end at 9999, and a negative year breaks the connection of sqlx-mysql,
// which cannot encode it.
fn check_year(date: NaiveDate) -> Result<(), Refusal> {
    if (1..=9999).contains(&date.year()) {
        Ok(())
    } else {
        Err(Refusal::new("type"))
    }
}

// chrono reads the second 60 as the second 59 with a fraction over 1. MySQL refuses it, and
// PostgreSQL stores the next minute.
fn check_second(time: impl Timelike) -> Result<(), Refusal> {
    if time.nanosecond() < 1_000_000_000 {
        Ok(())
    } else {
        Err(Refusal::new("type"))
    }
}

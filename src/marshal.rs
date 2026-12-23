//! Conversion between JSON and Model / ActiveModel, and the first validation stage (type, required,
//! length, writable columns).
//!
//! Uses no DB. JSON keys are column names; datetimes are UTC RFC 3339 with 6 fractional digits
//! (`2026-10-17T01:02:03.123456Z`) and dates are `YYYY-MM-DD`.

mod errors;

pub use errors::{FieldError, FieldErrors};

use sea_orm::{ActiveModelTrait, DbErr, EntityTrait, ModelTrait, Value};
use serde_json::{Map, Value as Json};

use crate::field_kind::{Rejected, is_text, null_value, value_from_json, value_to_json};
use crate::messages::Messages;
use crate::meta::{FieldKind, FieldMeta, column_named};

/// Whether a write is an add or an edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteMode {
    Add,
    Edit,
}

/// Converts a Model to JSON, leaving out hidden, internal and unreadable columns.
///
/// Datetimes are `2026-10-17T01:02:03.123456Z`, dates `2026-10-01` and NULL is null.
pub fn to_json<E: EntityTrait>(
    fields: &[FieldMeta],
    model: &E::Model,
    readable: impl Fn(&FieldMeta) -> bool,
) -> Map<String, Json> {
    let mut out = Map::new();
    for f in fields {
        if f.hidden || f.internal || !readable(f) {
            continue;
        }
        let Some(column) = column_named::<E>(f.name) else {
            continue;
        };
        out.insert(f.name.to_string(), value_to_json(f.kind, model.get(column)));
    }
    out
}

/// Whether the caller, who may read the column `f`, may also enter it; `writable` is the answer of
/// `column_access`. The conversion refuses other columns with `read_only`, and the schema tells
/// which they are.
pub(crate) fn takes_input(f: &FieldMeta, mode: WriteMode, writable: bool) -> bool {
    // Only a string primary key comes from the caller, on an add; other types come from new_key or
    // the DB.
    let fixed_key =
        f.primary_key && !(mode == WriteMode::Add && matches!(f.kind, FieldKind::String { .. }));
    !fixed_key && !f.managed && writable
}

/// Converts JSON to an ActiveModel (first validation stage), checking every field before returning
/// all errors.
///
/// - Error codes: `unknown` for a missing or hidden column; `read_only` for a primary key (except a
///   string key on add), a managed column or a non-writable one; `required` for null in a NOT NULL
///   column (also an empty string there; for a nullable string it becomes NULL); `type` for a
///   wrong type.
/// - Integers must be JSON integers in range. Dates are `YYYY-MM-DD`; datetimes are RFC 3339 with
///   an offset, converted to UTC and truncated to microseconds. The year of both, in UTC, is 1 to
///   9999. json accepts an object or array only, double any JSON number, decimal
///   `-?[0-9]+(\.[0-9]+)?` as a string or number. A UUID is a string of 36 characters with hyphens or
///   32 without, in any case.
/// - A NUL character in a string, or anywhere in json, is a `type` error.
/// - `decimal_places` if the fraction exceeds `scale`, `max_digits` if the integer part exceeds
///   `precision - scale` (no rounding; trailing zeros do not count). `max_length` if a string
///   exceeds its length, or TEXT exceeds 65,535 bytes.
/// - `Add` fills omitted writable columns with defaults and reports `required` for NOT NULL ones
///   without one, but not for a primary key, which may still come from `Dome::new_key`. Omitted
///   non-writable columns stay `NotSet`, for `before_save` or the DB to fill. `Edit` leaves
///   omitted columns `NotSet`.
///
/// A value that does not match the column's Rust type becomes a `type_mismatch` error under key
/// `""`; use `try_from_json` to keep that apart from input errors.
pub fn from_json<E: EntityTrait>(
    fields: &[FieldMeta],
    input: &Map<String, Json>,
    mode: WriteMode,
    writable: impl Fn(&FieldMeta) -> bool,
) -> Result<E::ActiveModel, FieldErrors> {
    match try_from_json::<E>(fields, input, mode, writable, &Messages::default()) {
        Ok(parsed) => parsed,
        Err(e) => {
            let mut errors = FieldErrors::default();
            errors.add("", "type_mismatch", &e.to_string());
            Err(errors)
        }
    }
}

/// Like `from_json`, but returns a type mismatch (`DbErr`) apart from input errors (`FieldErrors`).
///
/// The outer `Err` is a cakedome bug or misconfiguration; the inner `Err` is an input error.
pub fn try_from_json<E: EntityTrait>(
    fields: &[FieldMeta],
    input: &Map<String, Json>,
    mode: WriteMode,
    writable: impl Fn(&FieldMeta) -> bool,
    messages: &Messages,
) -> Result<Result<E::ActiveModel, FieldErrors>, DbErr> {
    let mut errors = FieldErrors::default();
    let mut am = E::ActiveModel::default();

    for (key, value) in input {
        let Some(f) = fields.iter().find(|f| f.name == key && !f.hidden) else {
            errors.add_code(messages, key, "unknown");
            continue;
        };
        if !takes_input(f, mode, writable(f)) {
            errors.add_code(messages, key, "read_only");
            continue;
        }
        apply::<E>(&mut am, &mut errors, f, value, messages)?;
    }

    if mode == WriteMode::Add {
        for f in fields {
            // A column the user cannot enter is neither filled nor `required`: `before_save` or the
            // DB fills it. Neither is a primary key, which may still come from new_key.
            let entered = !f.hidden && !f.primary_key && takes_input(f, mode, writable(f));
            if !entered || input.contains_key(f.name) {
                continue;
            }
            match &f.default {
                Some(default) => apply::<E>(&mut am, &mut errors, f, default, messages)?,
                None if !f.nullable => errors.add_code(messages, f.name, "required"),
                None => {}
            }
        }
    }

    Ok(if errors.0.is_empty() {
        Ok(am)
    } else {
        Err(errors)
    })
}

fn apply<E: EntityTrait>(
    am: &mut E::ActiveModel,
    errors: &mut FieldErrors,
    f: &FieldMeta,
    value: &Json,
    messages: &Messages,
) -> Result<(), DbErr> {
    match json_to_value(f, value, messages) {
        Ok(v) => {
            if let Some(column) = column_named::<E>(f.name) {
                am.try_set(column, v)?;
            }
        }
        Err((code, message, params)) => errors.add_with_params(f.name, code, &message, params),
    }
    Ok(())
}

// PostgreSQL stores no NUL in text and json.
fn has_nul(value: &Json) -> bool {
    match value {
        Json::String(s) => s.contains('\0'),
        Json::Array(items) => items.iter().any(has_nul),
        Json::Object(map) => map.iter().any(|(key, v)| key.contains('\0') || has_nul(v)),
        Json::Null | Json::Bool(_) | Json::Number(_) => false,
    }
}

/// Converts one value under the rules of `from_json`.
fn json_to_value(f: &FieldMeta, value: &Json, messages: &Messages) -> Result<Value, Rejected> {
    let is_empty_text = is_text(f.kind) && value.as_str() == Some("");
    if value.is_null() || is_empty_text {
        if !f.nullable {
            return Err(("required", messages.text("required", &[]), Map::new()));
        }
        return Ok(null_value(f.kind));
    }
    if has_nul(value) {
        return Err(("type", messages.text("type", &[]), Map::new()));
    }
    value_from_json(f.kind, value, messages)
}

//! Conversion between JSON and Model / ActiveModel for `Repo::to_json` and `Repo::patch`, and the
//! first validation stage (type, required, length, writable columns).
//!
//! Uses no DB. JSON keys are column names; datetimes are UTC RFC 3339 with 6 fractional digits
//! (`2026-10-17T01:02:03.123456Z`), without the `Z` for a column that has no offset, and dates are
//! `YYYY-MM-DD`.

mod errors;

pub use errors::{FieldError, FieldErrors};

use sea_orm::{ActiveModelTrait, DbErr, EntityTrait, ModelTrait, Value};
use serde_json::{Map, Value as Json};

use crate::field_kind::{
    Conversion, Rejected, is_text, null_value, value_from_json, value_to_json,
};
use crate::meta::{FieldKind, FieldMeta, column_named};
use crate::policy::ColumnAccess;

/// Whether a write is an add or an edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteMode {
    Add,
    Edit,
}

/// Converts a Model to JSON, leaving out hidden, internal and unreadable columns.
///
/// Datetimes are `2026-10-17T01:02:03.123456Z`, or `2026-10-17T01:02:03.123456` without an offset,
/// dates `2026-10-01` and NULL is null.
pub(crate) fn to_json<E: EntityTrait>(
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

/// Converts JSON to an ActiveModel under the rules of `Repo::patch`.
///
/// The inner `Err` holds the errors of the input. The outer one is a cakedome bug or a
/// misconfiguration: a value that does not match the Rust type of its column.
pub(crate) fn try_from_json<E: EntityTrait>(
    fields: &[FieldMeta],
    input: &Map<String, Json>,
    mode: WriteMode,
    access: &ColumnAccess<E>,
    conversion: Conversion<'_>,
) -> Result<Result<E::ActiveModel, FieldErrors>, DbErr> {
    let messages = conversion.messages;
    let mut errors = FieldErrors::default();
    let mut am = E::ActiveModel::default();

    for (key, value) in input {
        let Some(f) = fields.iter().find(|f| f.name == key && access.shows(f)) else {
            errors.add_code(messages, key, "unknown");
            continue;
        };
        if !takes_input(f, mode, access.can_write_named(f.name)) {
            errors.add_code(messages, key, "read_only");
            continue;
        }
        apply::<E>(&mut am, &mut errors, f, value, conversion)?;
    }

    if mode == WriteMode::Add {
        for f in fields {
            // A column the user cannot enter is neither filled nor `required`: `before_save` or the
            // DB fills it. Neither is a primary key, which may still come from new_key.
            let entered = access.shows(f)
                && !f.primary_key
                && takes_input(f, mode, access.can_write_named(f.name));
            if !entered || input.contains_key(f.name) {
                continue;
            }
            match &f.default {
                Some(default) => apply::<E>(&mut am, &mut errors, f, default, conversion)?,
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

/// Fills the columns of a new row that are `NotSet` with their defaults, where `writable`. A primary
/// key comes from new_key or the DB instead.
///
/// Returns the errors of defaults that do not fit their column. `Err` is as in `try_from_json`.
pub(crate) fn fill_defaults<E: EntityTrait>(
    fields: &[FieldMeta],
    am: &mut E::ActiveModel,
    writable: impl Fn(&FieldMeta) -> bool,
    conversion: Conversion<'_>,
) -> Result<FieldErrors, DbErr> {
    let mut errors = FieldErrors::default();
    for f in fields.iter().filter(|f| !f.primary_key && !f.managed) {
        if let Some(default) = &f.default
            && column_named::<E>(f.name).is_some_and(|c| am.get(c).is_not_set())
            && writable(f)
        {
            apply::<E>(am, &mut errors, f, default, conversion)?;
        }
    }
    Ok(errors)
}

fn apply<E: EntityTrait>(
    am: &mut E::ActiveModel,
    errors: &mut FieldErrors,
    f: &FieldMeta,
    value: &Json,
    conversion: Conversion<'_>,
) -> Result<(), DbErr> {
    match json_to_value(f, value, conversion) {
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

/// Converts one value under the rules of `Repo::patch`.
fn json_to_value(
    f: &FieldMeta,
    value: &Json,
    conversion: Conversion<'_>,
) -> Result<Value, Rejected> {
    let messages = conversion.messages;
    let is_empty_text = is_text(f.kind) && value.as_str() == Some("");
    if value.is_null() || is_empty_text {
        if !f.nullable {
            return Err(("required", messages.text("required"), Map::new()));
        }
        return Ok(null_value(f.kind));
    }
    if has_nul(value) {
        return Err(("type", messages.text("type"), Map::new()));
    }
    value_from_json(f.kind, &f.column_type, value, conversion)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::messages::Messages;
    use crate::meta::fields_of;

    mod counts {
        use sea_orm::entity::prelude::*;

        #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
        #[sea_orm(table_name = "counts")]
        pub struct Model {
            #[sea_orm(primary_key)]
            pub id: i64,
            pub count: Option<i64>,
        }

        #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
        pub enum Relation {}

        impl ActiveModelBehavior for ActiveModel {}
    }

    #[test]
    fn a_field_that_does_not_match_its_column_is_not_an_input_error() {
        let input = json!({"count": 5});
        let parse = |fields: &[FieldMeta]| {
            let input = input.as_object().unwrap();
            let conversion = Conversion {
                messages: &Messages::default(),
                backend: None,
            };
            let access = ColumnAccess::all();
            try_from_json::<counts::Entity>(fields, input, WriteMode::Edit, &access, conversion)
        };
        let mut fields = fields_of::<counts::Entity>();
        assert!(matches!(parse(&fields), Ok(Ok(_))));

        fields[1].kind = FieldKind::Integer;

        assert!(parse(&fields).is_err());
    }
}

//! Conversion between JSON and Model / ActiveModel for `Repo::to_json` and `Repo::patch`, and the
//! first validation stage (writable columns, required, type, length).
//!
//! The `Serialize` and `Deserialize` of the Model decide the JSON: its keys, the form of the values
//! and what is accepted. cakedome adds the checks of `limits`. Uses no DB.

mod errors;
mod limits;
mod model;
mod noted;
mod samples;

pub use errors::{FieldError, FieldErrors};
pub(crate) use model::field_names;
pub(crate) use samples::Samples;

use std::collections::HashMap;

use sea_orm::sea_query::ArrayType;
use sea_orm::{ActiveModelTrait, DbBackend, IdenStatic, IntoActiveModel, Iterable, Value};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value as Json};

use self::errors::Refusal;
use self::limits::Limits;
use self::model::{Source, read_field};
use self::noted::{Note, Noted};
use crate::dome::{Dome, DomeEntity};
use crate::key::KeyKind;
use crate::messages::Messages;
use crate::meta::{FieldMeta, Lifecycle, column_named};
use crate::policy::ColumnAccess;
use crate::registry::{EntityMeta, Registry};
use crate::repo::RepoError;
use crate::row::ActiveModelOf;

/// Whether a write is an add or an edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteMode {
    Add,
    Edit,
}

/// Converts a Model to JSON, leaving out hidden and unreadable columns, those that the
/// `Serialize` of the Model skips, and what is no column.
pub(crate) fn to_json(
    meta: &EntityMeta,
    model: &impl Serialize,
    readable: impl Fn(&FieldMeta) -> bool,
) -> Result<Map<String, Json>, RepoError> {
    let mut row = row_json(&meta.name, model).map_err(RepoError::usage)?;
    let mut out = Map::new();
    for f in &meta.fields {
        if f.hidden || !readable(f) {
            continue;
        }
        if let Some(value) = row.remove(f.json_key) {
            out.insert(f.json_key.to_string(), value);
        }
    }
    Ok(out)
}

/// `Err` is a message for the developer.
fn row_json(dome: &str, model: &impl Serialize) -> Result<Map<String, Json>, String> {
    match serde_json::to_value(model) {
        Ok(Json::Object(row)) => Ok(row),
        Ok(_) => Err(format!(
            "{dome}: the Model must be serialized as a struct, without a conversion of the whole Model"
        )),
        Err(e) => Err(format!("{dome}: the Model cannot be serialized: {e}")),
    }
}

/// Whether the caller, who may read the column `f`, may also enter it; `writable` is the answer of
/// `column_access`. The conversion refuses other columns with `read_only`, and the schema tells
/// which they are.
pub(crate) fn takes_input(
    meta: &EntityMeta,
    f: &FieldMeta,
    mode: WriteMode,
    writable: bool,
) -> bool {
    // Only a string primary key and one of several columns come from the caller, on an add; others
    // come from new_key or the DB.
    let given_key = meta.key.len() > 1 || f.key_kind() == Some(KeyKind::String);
    let fixed_key = f.primary_key && !(mode == WriteMode::Add && given_key);
    !fixed_key && !f.managed && f.deserialized && writable
}

/// Reads JSON as the values of columns.
pub(crate) struct Reader<'a> {
    pub(crate) meta: &'a EntityMeta,
    samples: &'a Samples,
    messages: &'a Messages,
    /// `None` when not connected.
    backend: Option<DbBackend>,
}

impl<'a> Reader<'a> {
    /// `Usage` if cakedome cannot follow the serde of the Model (see `Registry::verify`).
    pub(crate) fn of<D: Dome>(
        registry: &'a Registry,
        backend: Option<DbBackend>,
    ) -> Result<Self, RepoError> {
        Ok(Self {
            meta: registry.registered_meta::<D>()?,
            samples: registry.samples::<D>()?,
            messages: registry.messages(),
            backend,
        })
    }

    /// Converts JSON to an ActiveModel under the rules of `Repo::patch`. The ActiveModel is of no
    /// use if this adds to `errors`.
    ///
    /// `Err` is a cakedome bug or a misconfiguration, not an error of the input.
    pub(crate) fn input<E: DomeEntity>(
        &self,
        input: &Map<String, Json>,
        mode: WriteMode,
        access: &ColumnAccess<E>,
        errors: &mut FieldErrors,
    ) -> Result<E::ActiveModel, RepoError> {
        let fields = &self.meta.fields;
        let mut given = Vec::new();
        for (key, value) in input {
            let Some(f) = fields.iter().find(|f| f.json_key == key && access.shows(f)) else {
                errors.add_code(self.messages, key, "unknown");
                continue;
            };
            if takes_input(self.meta, f, mode, access.can_write_named(f.name)) {
                given.push((f, value));
            } else {
                errors.add_code(self.messages, key, "read_only");
            }
        }

        if mode == WriteMode::Add {
            for f in fields {
                // A column the user cannot enter is neither filled nor `required`: the insert, which
                // would refuse a value `Set` here, `before_save` or the DB fills it. Neither is a
                // primary key, which may still come from new_key.
                let entered = access.shows(f)
                    && !f.primary_key
                    && takes_input(self.meta, f, mode, access.can_write_named(f.name));
                if !entered || input.contains_key(f.json_key) {
                    continue;
                }
                match &f.default {
                    Some(default) => given.push((f, default)),
                    None if f.database_default || self.samples.is_nullable(f) => {}
                    None => errors.add_code(self.messages, f.json_key, "required"),
                }
            }
        }
        self.read::<E>(&given, errors)
    }

    /// Adds to `errors` what is wrong with the values `given`, and returns the others `Set`.
    fn read<E: DomeEntity>(
        &self,
        given: &[(&FieldMeta, &Json)],
        errors: &mut FieldErrors,
    ) -> Result<E::ActiveModel, RepoError> {
        let mut accepted = HashMap::new();
        for &(field, json) in given {
            match self.check_json::<E::Model>(field, json) {
                Ok(()) => {
                    accepted.insert(field.json_key, json);
                }
                Err(refusal) => errors.add_refusal(self.messages, field.json_key, refusal),
            }
        }
        if accepted.is_empty() {
            return Ok(<E::ActiveModel as ActiveModelTrait>::default());
        }

        let model: E::Model = self.samples.fill(&accepted).map_err(|e| {
            RepoError::usage(format!(
                "{}: the Model cannot be made from the input: {e}",
                self.meta.name
            ))
        })?;
        let mut am = model.into_active_model();
        let mut read_back = <E::ActiveModel as ActiveModelTrait>::default();
        for column in E::Column::iter() {
            let field = self.meta.column(column.as_str());
            let Some(json) = accepted.get(field.json_key) else {
                am.not_set(column);
                continue;
            };
            am.reset(column);
            let Some(value) = am.get(column).into_value() else {
                continue;
            };
            match self.check_value::<E>(column, field, value, json, &mut read_back) {
                Ok(Some(kept)) => am.try_set(column, kept)?,
                Ok(None) => {}
                Err(refusal) => errors.add_refusal(self.messages, field.json_key, refusal),
            }
        }
        Ok(am)
    }

    /// Checks the `value` that `column` got from `json`: the limits of the column, and that its Rust
    /// type reads the value back, for which `read_back` takes it. Returns the value to save instead
    /// when the column keeps less of it.
    fn check_value<E: DomeEntity>(
        &self,
        column: E::Column,
        field: &FieldMeta,
        value: Value,
        json: &Json,
        read_back: &mut E::ActiveModel,
    ) -> Result<Option<Value>, Refusal> {
        let limits = Limits::of(&field.column_type, self.backend);
        let kept = limits.check(value.clone(), Some(json))?;
        // The Rust type of a column may not read what it writes: an infinite `f32` is null in json,
        // and a type around a string may check the text only when it reads the column.
        match kept.as_ref().unwrap_or(&value) {
            Value::Array(ArrayType::Json, Some(documents)) => {
                check_read_back::<E::Model>(field, documents)?;
            }
            // `try_set` panics on an array with an element that is not read back.
            Value::Array(..) => {}
            saved => {
                let read = read_back.try_set(column, saved.clone());
                read.map_err(|_| Refusal::new("type"))?;
            }
        }
        Ok(kept)
    }

    /// Reads one value with the `Deserialize` of the Model.
    fn check_json<M: DeserializeOwned>(
        &self,
        field: &FieldMeta,
        json: &Json,
    ) -> Result<(), Refusal> {
        if json.is_null() && !self.samples.is_nullable(field) {
            return Err(Refusal::new("required"));
        }
        let note = Note::default();
        read_field::<M>(field.json_key, Source::Json(Noted::new(json, &note))).map_err(|error| {
            if json.is_null() {
                return Refusal::new("required");
            }
            let refusal = match note.choices.get() {
                Some(choices) => Refusal::with("invalid_choice", [("choices", choices.into())]),
                None => Refusal::with("type", [("detail", error.to_string().into())]),
            };
            at_noted(refusal, &note)
        })
    }

    /// `Usage` if the Rust type of the column for the time of the delete holds no NULL. An attribute
    /// of the Entity can allow NULL without it.
    pub(crate) fn check_time_of_delete(&self) -> Result<(), RepoError> {
        match self.meta.lifecycle {
            Lifecycle::SoftDeletedAt { column }
                if !self.samples.is_nullable(self.meta.column(column)) =>
            {
                Err(RepoError::usage(format!(
                    "{}: the soft delete column {column} must be an Option in the Model, to hold the NULL of a row that is not deleted",
                    self.meta.name
                )))
            }
            _ => Ok(()),
        }
    }

    /// Reads the default of each column. `Usage` names a column that does not take its default.
    pub(crate) fn check_defaults<E: DomeEntity>(&self) -> Result<(), RepoError> {
        for field in &self.meta.fields {
            let Some(default) = &field.default else {
                continue;
            };
            self.meta
                .check_takes_default(field)
                .map_err(RepoError::usage)?;
            let mut errors = FieldErrors::default();
            self.read::<E>(&[(field, default)], &mut errors)?;
            if let Some(error) = errors.0.values().flatten().next() {
                return Err(RepoError::usage(format!(
                    "{}.{}: the default is refused: {}",
                    self.meta.name, field.name, error.message
                )));
            }
        }
        Ok(())
    }
}

/// Refuses an array of json with an element that its Rust type does not read back from what it
/// writes.
fn check_read_back<M: DeserializeOwned>(
    field: &FieldMeta,
    documents: &[Value],
) -> Result<(), Refusal> {
    let documents = documents.iter().map(|document| match document {
        Value::Json(Some(document)) => Json::clone(document),
        _ => Json::Null,
    });
    let array = Json::Array(documents.collect());
    let note = Note::default();
    read_field::<M>(field.json_key, Source::Saved(Noted::new(&array, &note)))
        .map_err(|_| at_noted(Refusal::new("type"), &note))
}

/// Adds the position of the element that was being read, if any.
fn at_noted(refusal: Refusal, note: &Note) -> Refusal {
    match note.index.get() {
        Some(index) => refusal.at(index),
        None => refusal,
    }
}

/// Fills the columns of a new row that are `NotSet` with their defaults, also those the caller cannot
/// write: check the columns the caller set before this. A primary key comes from new_key or the DB
/// instead.
///
/// `Validation` if a default does not fit its column.
pub(crate) fn fill_defaults<D: Dome>(
    registry: &Registry,
    backend: Option<DbBackend>,
    am: &mut ActiveModelOf<D>,
) -> Result<(), RepoError> {
    let meta = registry.registered_meta::<D>()?;
    let mut columns = Vec::new();
    let mut defaults = Vec::new();
    for field in meta.fields.iter().filter(|f| !f.primary_key && !f.managed) {
        if let Some(default) = &field.default
            && let Some(column) = column_named::<D::Entity>(field.name)
            && am.get(column).is_not_set()
        {
            meta.check_takes_default(field).map_err(RepoError::usage)?;
            columns.push(column);
            defaults.push((field, default));
        }
    }
    if defaults.is_empty() {
        return Ok(());
    }
    let mut errors = FieldErrors::default();
    let filled = Reader::of::<D>(registry, backend)?.read::<D::Entity>(&defaults, &mut errors)?;
    errors.into_result()?;
    for column in columns {
        if let Some(value) = filled.get(column).into_value() {
            am.try_set(column, value)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use sea_orm::prelude::async_trait::async_trait;
    use serde_json::json;

    use super::*;
    use crate::context::Context;
    use crate::policy::Action;

    mod parcels {
        use sea_orm::FromJsonQueryResult;
        use sea_orm::entity::prelude::*;
        use serde::{Deserialize, Serialize};

        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize, FromJsonQueryResult)]
        pub struct Place {
            #[serde(alias = "town")]
            pub city: String,
            pub point: Point,
        }

        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
        pub struct Point(pub f64, pub f64);

        #[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
        #[sea_orm(table_name = "parcels")]
        pub struct Model {
            #[sea_orm(primary_key)]
            pub id: i64,
            #[serde(alias = "label")]
            pub name: String,
            #[sea_orm(column_type = "Json")]
            pub place: Place,
            pub price: Decimal,
            pub hashes: Vec<Vec<u8>>,
            /// Not a column.
            #[sea_orm(ignore)]
            #[serde(alias = "mass")]
            pub weight: i32,
        }

        #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
        pub enum Relation {}

        impl ActiveModelBehavior for ActiveModel {}
    }

    struct Parcels;

    #[async_trait]
    impl Dome for Parcels {
        type Entity = parcels::Entity;

        async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
            Ok(true)
        }
    }

    /// The input of an edit, and its errors as an API returns them.
    fn edit(input: Json) -> (parcels::ActiveModel, Json) {
        let mut registry = Registry::new();
        registry.add(Parcels);
        registry.verify();
        let reader = Reader::of::<Parcels>(&registry, None).unwrap();
        let mut errors = FieldErrors::default();
        let am = reader
            .input::<parcels::Entity>(
                input.as_object().unwrap(),
                WriteMode::Edit,
                &ColumnAccess::all(),
                &mut errors,
            )
            .unwrap();
        (am, json!(errors))
    }

    #[test]
    fn a_model_with_aliases_and_a_field_that_is_no_column_is_read() {
        let place = json!({"town": "Oslo", "point": [1.0, 2.0]});
        let (am, errors) = edit(json!({"name": "A", "place": place}));

        assert_eq!(errors, json!({}));
        assert_eq!(am.name.unwrap(), "A");
        assert_eq!(am.place.unwrap().city, "Oslo");
        assert!(am.price.is_not_set());
        let (_, errors) = edit(json!({"label": "A"}));
        assert_eq!(errors["label"][0]["code"], "unknown");
    }

    #[test]
    fn the_position_of_an_error_is_that_of_the_outer_array() {
        for value in [json!([[0], [1, 2, 256]]), json!([[], "a"])] {
            let (_, errors) = edit(json!({ "hashes": value }));
            let error = &errors["hashes"][0];
            assert_eq!(error["code"], "type");
            assert_eq!(error["params"]["index"], 1, "{value}");
        }
    }

    #[test]
    fn a_decimal_is_refused_only_if_it_would_be_rounded() {
        let digits = "0.1234567890123456789012345678";
        for value in [
            json!(digits),
            json!(format!("{digits}000")),
            json!(".0"),
            json!("7."),
            json!("1.5e3"),
            json!(1.5e20),
            json!(0.1),
        ] {
            let (am, errors) = edit(json!({ "price": value }));
            assert_eq!(errors, json!({}), "{value}");
            assert!(am.price.is_set());
        }
        for value in [
            json!(format!("{digits}9")),
            json!(format!("{digits}9e2")),
            json!(1e-30),
        ] {
            let (_, errors) = edit(json!({ "price": value }));
            assert_eq!(errors["price"][0]["code"], "type", "{value}");
        }
    }
}

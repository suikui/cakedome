//! The errors of an input, per field.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Map, Value as Json};

use crate::messages::{Messages, params};

/// An error on one field: a machine-readable `code`, a `message` for display and the `params` used.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FieldError {
    pub code: &'static str,
    /// Values used to build the message; omitted from JSON when empty.
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub params: Map<String, Json>,
    pub message: String,
}

/// Why cakedome refuses a value, before the message is written.
pub(super) struct Refusal {
    code: &'static str,
    message: &'static str,
    params: Map<String, Json>,
}

impl Refusal {
    pub(super) fn new(code: &'static str) -> Self {
        Self::with(code, [])
    }

    pub(super) fn with<const N: usize>(code: &'static str, values: [(&str, Json); N]) -> Self {
        Self {
            code,
            message: code,
            params: params(values),
        }
    }

    /// Sets the key of the message, when it is not the code.
    pub(super) fn message(mut self, key: &'static str) -> Self {
        self.message = key;
        self
    }

    /// Adds the position of the refused element of an array.
    pub(super) fn at(mut self, index: usize) -> Self {
        self.params.insert("index".to_string(), index.into());
        self
    }
}

/// Errors per field, by the key of the field in the JSON of a row (the column name, unless serde
/// renames it), serialized as `{"name": [{"code": .., "params": {..}, "message": ..}]}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct FieldErrors(pub BTreeMap<String, Vec<FieldError>>);

impl FieldErrors {
    /// Adds an error to `field`; used by `Dome::validate`, the second validation stage. `field` is
    /// the key of the column in the JSON of a row, so that the error is beside those of
    /// `Repo::patch`.
    pub fn add(&mut self, field: &str, code: &'static str, message: &str) {
        self.add_with_params(field, code, message, Map::new());
    }

    /// Like `add`, with the `params` used to build the message.
    pub fn add_with_params(
        &mut self,
        field: &str,
        code: &'static str,
        message: &str,
        params: Map<String, Json>,
    ) {
        self.0
            .entry(field.to_string())
            .or_default()
            .push(FieldError {
                code,
                params,
                message: message.to_string(),
            });
    }

    // Adds the error `code` with the default message of the code.
    pub(crate) fn add_code(&mut self, messages: &Messages, field: &str, code: &'static str) {
        self.add(field, code, &messages.text(code));
    }

    pub(super) fn add_refusal(&mut self, messages: &Messages, field: &str, refusal: Refusal) {
        let message = messages.text_params(refusal.message, &refusal.params);
        self.add_with_params(field, refusal.code, &message, refusal.params);
    }

    /// Returns whether there are no errors.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Adds the errors of `other`, appending to existing keys.
    pub fn merge(&mut self, other: FieldErrors) {
        for (field, list) in other.0 {
            self.0.entry(field).or_default().extend(list);
        }
    }
}

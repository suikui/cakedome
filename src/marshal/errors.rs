//! The errors of an input, per field.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Map, Value as Json};

use crate::messages::Messages;

/// An error on one field: a machine-readable `code`, a `message` for display and the `params` used.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FieldError {
    pub code: &'static str,
    /// Values used to build the message; omitted from JSON when empty.
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub params: Map<String, Json>,
    pub message: String,
}

/// Errors per field name, serialized as `{"name": [{"code": .., "params": {..}, "message": ..}]}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct FieldErrors(pub BTreeMap<String, Vec<FieldError>>);

impl FieldErrors {
    /// Adds an error to `field`; used by `Dome::validate`, the second validation stage.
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
        self.add(field, code, &messages.text(code, &[]));
    }
}

impl FieldErrors {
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

    /// Adds the errors of `other` with `prefix.` before each key (`items.0` and `quantity` give
    /// `items.0.quantity`).
    pub fn merge_prefixed(&mut self, prefix: &str, other: FieldErrors) {
        for (field, list) in other.0 {
            self.0
                .entry(format!("{prefix}.{field}"))
                .or_default()
                .extend(list);
        }
    }
}

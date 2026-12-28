//! The default messages of errors, which `Registry::set_messages` replaces.

use std::collections::HashMap;

use serde_json::{Map, Value};

/// The message templates set through `Registry::set_messages`, by message key.
#[derive(Clone, Debug, Default)]
pub(crate) struct Messages(HashMap<&'static str, &'static str>);

impl Messages {
    pub(crate) fn new(entries: &[(&'static str, &'static str)]) -> Self {
        Messages(entries.iter().copied().collect())
    }

    /// The message of a `key` whose template takes no values.
    pub(crate) fn text(&self, key: &str) -> String {
        self.text_params(key, &Map::new())
    }

    /// The message of `key`, with each `{name}` in the template replaced by the value in `params`.
    pub(crate) fn text_params(&self, key: &str, params: &Map<String, Value>) -> String {
        let template = self.0.get(key).copied();
        let mut text = template.unwrap_or_else(|| default_of(key)).to_string();
        for (name, value) in params {
            let value = match value {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            text = text.replace(&format!("{{{name}}}"), &value);
        }
        text
    }
}

fn default_of(key: &str) -> &str {
    DEFAULTS
        .iter()
        .find(|(k, _)| *k == key)
        .map_or(key, |(_, template)| template)
}

/// Builds a `params` map from name and value pairs.
pub(crate) fn params<const N: usize>(pairs: [(&str, Value); N]) -> Map<String, Value> {
    pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

/// The message keys cakedome uses and their default templates, public so an app can translate all.
pub const DEFAULTS: &[(&str, &str)] = &[
    ("required", "This field is required"),
    ("type", "The value has an invalid format"),
    ("unknown", "This field does not exist"),
    ("read_only", "This field cannot be changed"),
    ("max_length", "Must be at most {max} characters"),
    ("max_length.bytes", "Must be at most {max} bytes"),
    ("decimal_places", "Must have at most {scale} decimal places"),
    (
        "max_digits",
        "Must have at most {digits} digits before the decimal point",
    ),
    ("invalid_choice", "This value is not one of the choices"),
    ("unique", "This value is already in use"),
    ("duplicate", "This is a duplicate"),
    ("invalid_ref", "This value cannot be selected"),
    (
        "invalid.parent_key",
        "Cannot be saved because the parent's {key} is empty",
    ),
];

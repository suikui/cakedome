//! The operation kind `Action` and permission strings used by policies.

use crate::dome::Dome;

/// The kind of operation a policy decides on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// Listing, searching (find) and fetching one row (get).
    View,
    Add,
    Edit,
    Delete,
}

impl Action {
    /// Returns `"view"`, `"add"`, `"edit"` or `"delete"`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Action::View => "view",
            Action::Add => "add",
            Action::Edit => "edit",
            Action::Delete => "delete",
        }
    }
}

/// Returns `entity.<dome name>.<action>`.
pub fn entity_permission<D: Dome>(action: Action) -> String {
    format!("entity.{}.{}", D::dome_name(), action.as_str())
}

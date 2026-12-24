//! Observers called on every save, delete and restore, registered with `Registry::observe`.

use sea_orm::prelude::async_trait::async_trait;
use serde_json::{Map, Value};

use crate::context::Context;
use crate::key::RowId;
use crate::repo::RepoError;

/// The kind of a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Add,
    Edit,
    Delete,
    /// A soft-deleted row was put back (`Repo::restore`).
    Restore,
}

impl ChangeKind {
    /// Returns the lowercase name, such as `"add"`.
    pub fn as_str(&self) -> &'static str {
        match self {
            ChangeKind::Add => "add",
            ChangeKind::Edit => "edit",
            ChangeKind::Delete => "delete",
            ChangeKind::Restore => "restore",
        }
    }
}

/// A change to one row. Values have the format of `Repo::to_json`, without hidden or internal
/// columns: when only a hidden one changes, `before` and `after` are the same. `Dome::after_save`
/// has the rows with every column.
pub struct Change<'a> {
    /// The name of the Dome (`Dome::dome_name`), by default the table name.
    pub table: &'a str,
    pub id: RowId,
    pub kind: ChangeKind,
    /// The row before the change; `None` for an add and a restore.
    pub before: Option<&'a Map<String, Value>>,
    /// The row after the change; `None` for a delete (also a soft delete).
    pub after: Option<&'a Map<String, Value>>,
}

/// An observer called right after a save, delete or restore.
///
/// It runs after `Dome::after_save` / `Dome::after_delete` / `Dome::after_restore`, in the same
/// transaction, in registration order. An `Err` is returned to the caller, rolling back the change,
/// and later observers are skipped. Not called for no-op updates, `touch`, or writes that bypass
/// the Repo (`update_many`, raw SQL, unregistered entities). Writing through a Repo from an
/// observer triggers observers again, so write with SeaORM directly.
#[async_trait]
pub trait ChangeObserver: Send + Sync + 'static {
    /// The observer's name, unique among the registered observers.
    fn name(&self) -> &'static str;

    /// Receives the change of one row, of every registered entity. To leave some out, look at
    /// `change.table` and return `Ok(())`.
    ///
    /// It always runs in a transaction, so ignoring the error of a statement does not let the
    /// change succeed. To go on after one, run it in a savepoint from `Context::begin`.
    async fn on_change(&self, ctx: &Context, change: &Change<'_>) -> Result<(), RepoError>;
}

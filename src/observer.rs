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

/// A change to one row. The rows are in the JSON of `Repo::to_json`, which the `Serialize` of the
/// Model writes, without hidden columns and those that serde skips: when only one of these changes,
/// `before` and `after` are the same. `Dome::after_save` has the rows with every column.
pub struct Change<'a> {
    /// The name of the Dome (`Dome::dome_name`), by default the table name.
    pub dome: &'a str,
    /// The primary key; `RowId::Composite` for one of several columns.
    pub id: RowId,
    pub kind: ChangeKind,
    /// The row before the change; `None` for an add and a restore.
    pub before: Option<&'a Map<String, Value>>,
    /// The row after the change; `None` for a delete (also a soft delete).
    pub after: Option<&'a Map<String, Value>>,
}

/// An observer called right after a save, delete or restore.
///
/// It runs after `Dome::after_save` / `Dome::after_delete` / `Dome::after_restore`, in registration
/// order, and in the transaction of the change if the application began one. An `Err` is returned to
/// the caller, and later observers are skipped. The change and what was written with it are undone
/// only if the application rolls back that transaction; without one they stay. Not called for no-op
/// updates, `touch`, or writes that bypass the Repo (`update_many`, raw SQL, unregistered entities).
/// Writing through a Repo from an observer triggers observers again, so write with SeaORM directly.
#[async_trait]
pub trait ChangeObserver: Send + Sync + 'static {
    /// The observer's name, unique among the registered observers.
    fn name(&self) -> &'static str;

    /// Receives the change of one row, of every registered entity. To leave some out, look at
    /// `change.dome` and return `Ok(())`.
    ///
    /// In a transaction, a statement that fails here fails the change with `Db`, even if its error is
    /// ignored (see `Context::begin`). Do not begin a transaction here: it is an `Err` if the
    /// application has begun one.
    async fn on_change(&self, ctx: &Context, change: &Change<'_>) -> Result<(), RepoError>;
}

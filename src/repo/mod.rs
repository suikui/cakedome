//! `Repo`, the entry point that reads and writes the rows of a Dome's Entity through its
//! permissions, and the queries and results it returns.
//!
//! Supported Entities have a single-column primary key of type `i32`, `i64`, `Uuid` or
//! `String`.

mod aggregate;
mod before_find;
mod chunks;
mod contain;
mod default_contain;
mod entry;
mod find;
mod find_with;
mod guard;
mod loaded;
mod order;
mod relations;

pub use before_find::{FindOptions, FindQuery};
pub use chunks::Chunks;
pub use contain::{Containable, With};
pub(crate) use default_contain::{ContainTree, contain_tree};
pub use entry::Repo;
pub(crate) use entry::{Checked, KnownRefs, Removal};
pub use find::{Find, Plain};
pub use find_with::{Contained, FindWith};
pub(crate) use guard::registered_dome;
pub(crate) use loaded::JoinRow;
pub use loaded::{Is, Loaded, NotLoaded, Related};
pub use relations::{BelongsToHandle, HasManyHandle, HasOneHandle, ManyToManyHandle};

use sea_orm::DbErr;
use serde::Serialize;

use crate::marshal::{FieldError, FieldErrors};
use crate::messages::Messages;

/// Why an operation of a `Repo` failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RepoError {
    /// The permissions of a Dome refuse the operation, a column to write or an association it uses,
    /// or a hook does.
    #[error("forbidden")]
    Forbidden,
    /// The row does not exist, is soft-deleted or is outside `row_access` or `before_find`.
    #[error("not found")]
    NotFound,
    /// The Dome, by its name, is not in the `Registry`: a mistake in the code.
    #[error("entity is not registered: {0}")]
    NotRegistered(String),
    /// The code set a column that only cakedome sets: the soft-delete flag, another primary key on an
    /// update, or a foreign key that an association operation sets.
    #[error("column is managed by the repo and cannot be set: {0}")]
    ManagedColumn(String),
    /// A foreign key constraint of the database stopped a physical delete (`delete`, `purge`).
    /// `Dome::before_delete` can return it as well, to refuse a row that is still in use.
    #[error("the row is still referenced")]
    Restricted,
    /// Input validation failed: `patch` refused columns of its input, or the second stage
    /// (`Dome::validate`) failed.
    #[error("invalid input")]
    Validation(FieldErrors),
    /// Inputs of an association operation that takes several (`attach`, `sync`) failed validation.
    /// Errors of the whole association are a `Validation` instead.
    #[error("invalid input")]
    IndexedValidation {
        /// The name of the association.
        association: &'static str,
        /// The errors, each with the position of its input.
        errors: Vec<IndexedFieldError>,
    },
    /// The row does not meet the condition of `update_if`.
    #[error("conflict with another update")]
    Conflict,
    /// A unique constraint was violated, e.g. by a concurrent insert.
    #[error("value is already in use")]
    Duplicate,
    /// An error of the database, or the use of a transaction in which something has failed (see
    /// `Context::begin`).
    #[error(transparent)]
    Db(DbErr),
    /// The call cannot work until the code, the declarations or the data of the application are
    /// corrected: an association contained twice, a declaration that does not match the registered
    /// one, an association that was not loaded, a hasOne with two rows, and the like. The input of
    /// a user does not cause it.
    #[error("{0}")]
    Usage(String),
    /// An error of the application's own, from a hook, a permission method or an observer
    /// (`RepoError::app`). cakedome never returns one by itself. Like any other `Err`, one returned
    /// during a write undoes the write.
    ///
    /// ```text
    /// // in a hook
    /// let stock = stock_client.reserve(sku, 3).await.map_err(RepoError::app)?;
    ///
    /// // in the caller
    /// match orders.insert(am).await {
    ///     Err(RepoError::App(error)) if error.is::<StockError>() => { /* no stock */ }
    ///     other => { /* ... */ }
    /// }
    /// ```
    #[error(transparent)]
    App(Box<dyn std::error::Error + Send + Sync>),
    /// `before_find` read the same Entity again.
    #[error("before_find read the same entity again: {0}")]
    BeforeFindReentered(String),
}

impl FieldErrors {
    // `Validation` unless there is no error.
    pub(crate) fn into_result(self) -> Result<(), RepoError> {
        if self.is_empty() {
            Ok(())
        } else {
            Err(RepoError::Validation(self))
        }
    }
}

impl RepoError {
    /// Wraps an error of the application's own, or a message, as `RepoError::App`.
    pub fn app(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        RepoError::App(error.into())
    }

    pub(crate) fn usage(message: impl Into<String>) -> Self {
        RepoError::Usage(message.into())
    }

    // A `Validation` of the one error `code` on `field`, with the default message of the code.
    pub(crate) fn invalid(messages: &Messages, field: &str, code: &'static str) -> Self {
        let mut errors = FieldErrors::default();
        errors.add_code(messages, field, code);
        RepoError::Validation(errors)
    }
}

/// An error of one input of `attach` or `sync`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct IndexedFieldError {
    /// The position in the ids the caller passed, from 0; the first one of a repeated id.
    pub index: usize,
    /// The column, for an error of a join row; `None` for an error of the input itself.
    pub field: Option<String>,
    pub error: FieldError,
}

impl From<DbErr> for RepoError {
    fn from(e: DbErr) -> Self {
        if matches!(
            e.sql_err(),
            Some(sea_orm::SqlErr::UniqueConstraintViolation(_))
        ) {
            RepoError::Duplicate
        } else {
            RepoError::Db(e)
        }
    }
}

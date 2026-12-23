//! `Repo`, the entry point that reads and writes the rows of a Dome's Entity through its
//! permissions, and the queries and results it returns.
//!
//! Supported Entities have a single-column primary key of type `i64`, `Uuid` or `String`.

mod aggregate;
mod before_find;
mod chunks;
mod contain;
mod contain_by_name;
mod default_contain;
mod find;
mod find_with;
mod guard;
mod handle;
mod loaded;
mod lock;
mod relations;

pub use before_find::{FindOptions, FindQuery};
pub use chunks::Chunks;
pub use contain::{Containable, With};
pub use contain_by_name::typed_contain;
pub(crate) use contain_by_name::typed_decl_of;
pub use find::Find;
pub use find_with::FindWith;
pub(crate) use guard::registered;
pub use handle::Repo;
pub(crate) use handle::{KnownRefs, Removal, UpdateOptions};
pub(crate) use loaded::JoinJson;
pub use loaded::{Is, Loaded, NotLoaded, Related};
pub(crate) use lock::all_shared;
pub use relations::{BelongsToHandle, HasManyHandle, HasOneHandle, ManyToManyHandle};

use sea_orm::DbErr;
use serde::Serialize;

use crate::marshal::{FieldError, FieldErrors};
use crate::messages::Messages;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RepoError {
    #[error("forbidden")]
    Forbidden,
    #[error("not found")]
    NotFound,
    #[error("entity is not registered: {0}")]
    NotRegistered(String),
    #[error("column is managed by the repo and cannot be set: {0}")]
    ManagedColumn(String),
    #[error("entity cannot be deleted (deactivate it instead)")]
    NotDeletable,
    /// A foreign key constraint of the database stopped a physical delete (`delete`, `purge`).
    /// `Dome::before_delete` can return it as well, to refuse a row that is still in use.
    #[error("the row is still referenced")]
    Restricted,
    /// Second-stage input validation (`Dome::validate`) failed.
    #[error("invalid input")]
    Validation(FieldErrors),
    /// Inputs of an association operation that takes several (`attach`, `detach`, `sync`) failed
    /// validation. Errors of the whole association are a `Validation` instead.
    #[error("invalid input")]
    IndexedValidation {
        association: &'static str,
        errors: Vec<IndexedFieldError>,
    },
    /// The row does not meet the condition of `save_if`.
    #[error("conflict with another update")]
    Conflict,
    /// A unique constraint was violated, e.g. by a concurrent insert.
    #[error("value is already in use")]
    Duplicate,
    #[error(transparent)]
    Db(DbErr),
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
    pub(crate) fn custom(message: impl Into<String>) -> Self {
        RepoError::Db(DbErr::Custom(message.into()))
    }

    // A `Validation` of the one error `code` on `field`, with the default message of the code.
    pub(crate) fn invalid(messages: &Messages, field: &str, code: &'static str) -> Self {
        let mut errors = FieldErrors::default();
        errors.add_code(messages, field, code);
        RepoError::Validation(errors)
    }
}

/// An error of one input of `attach`, `detach` or `sync`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct IndexedFieldError {
    /// The position in the ids the caller passed, from 0.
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

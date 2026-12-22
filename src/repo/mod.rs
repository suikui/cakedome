//! `Repo`, the entry point that reads and writes the rows of a Dome's Entity through its
//! permissions, and the queries and results it returns.
//!
//! Supported Entities have a single-column primary key of type `i64`, `Uuid` or `String`. With
//! string keys, the connection must be one that `Registry::verify_keys` returned.

mod aggregate;
mod before_find;
mod chunks;
mod contain;
pub(crate) mod contain_by_name;
mod find;
mod find_with;
mod guard;
mod handle;
mod loaded;
mod relations;

pub use before_find::{FindOptions, FindQuery};
pub use chunks::Chunks;
pub use contain::{Containable, With};
pub use contain_by_name::typed_contain;
pub(crate) use contain_by_name::{NameTree, load_related};
pub(crate) use contain_by_name::{TypedDecl, typed_decl_of};
pub use find::Find;
pub(crate) use find::{all_shared, update_lock};
pub use find_with::FindWith;
pub(crate) use guard::registered;
pub use handle::Repo;
pub(crate) use loaded::JoinJson;
pub use loaded::{Is, Loaded, NotLoaded, Related};
pub use relations::{BelongsToHandle, HasManyHandle, HasOneHandle, ManyToManyHandle};

use sea_orm::{DbErr, EntityTrait, IntoActiveModel, PrimaryKeyTrait};
use serde::Serialize;

use crate::key::RowKey;
use crate::marshal::{FieldError, FieldErrors};
use crate::messages::Messages;
use crate::validate::Warning;

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RepoError {
    #[error("not authenticated")]
    Unauthenticated,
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
    /// A row of the association still refers to the row to delete (`delete`, `purge`). Holds the
    /// association name.
    #[error("rows of association {0} still reference this row")]
    Restricted(String),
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
    /// There are Warnings the caller has not accepted.
    #[error("there are warnings to accept")]
    Warnings(Vec<Warning>),
    /// The row does not meet the condition of `save_if`.
    #[error("conflict with another update")]
    Conflict,
    /// A unique constraint was violated, e.g. by a concurrent insert.
    #[error("value is already in use")]
    Duplicate,
    #[error(transparent)]
    Db(DbErr),
    /// The registry has string keys, and the connection was not checked by its `verify_keys`.
    #[error(
        "the registry has string keys, so pass the connection returned by its Registry::verify_keys to Context::new"
    )]
    UnverifiedKeys,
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

/// An Entity a Repo can handle: a single-column primary key of type `RowKey`, and a Model and
/// ActiveModel that are `Send + Sync`.
pub trait RepoEntity:
    EntityTrait<
        PrimaryKey: PrimaryKeyTrait<ValueType: RowKey>,
        Model: Send + Sync + IntoActiveModel<<Self as EntityTrait>::ActiveModel>,
        ActiveModel: Send + Sync,
    >
{
}

impl<E> RepoEntity for E
where
    E: EntityTrait,
    E::PrimaryKey: PrimaryKeyTrait<ValueType: RowKey>,
    E::Model: Send + Sync + IntoActiveModel<E::ActiveModel>,
    E::ActiveModel: Send + Sync,
{
}

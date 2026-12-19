//! Single-row JSON conversion and persistence.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{DbErr, EntityTrait};
use serde_json::Value as Json;

use crate::context::Context;
use crate::key::Key;
use crate::marshal::FieldErrors;
use crate::registry::EntityMeta;
use crate::repo::{GuardedRepo, RepoError, RepoHandle};

mod save;

/// The error of `patch` and `save_patch`.
#[derive(Debug)]
#[non_exhaustive]
pub enum PatchError {
    /// A Repo error (permission, not found, DB, ..).
    Repo(RepoError),
    /// Input validation errors, from both stages.
    Invalid(FieldErrors),
    /// Optimistic-lock conflict. `current` is the current row's `data`, in the shape `get` returns.
    Conflict { current: serde_json::Value },
    /// The body has a wrong shape.
    BadRequest(String),
    /// There are Warnings not listed in `acceptWarnings`.
    Warnings(Vec<crate::validate::Warning>),
}

impl From<RepoError> for PatchError {
    /// `Validation` becomes `Invalid`; everything else is wrapped in `Repo`.
    fn from(e: RepoError) -> Self {
        match e {
            RepoError::Validation(errors) => PatchError::Invalid(errors),
            RepoError::Warnings(warnings) => PatchError::Warnings(warnings),
            other => PatchError::Repo(other),
        }
    }
}

impl From<DbErr> for PatchError {
    fn from(e: DbErr) -> Self {
        PatchError::Repo(RepoError::from(e))
    }
}

pub(crate) struct Marshaller<R: GuardedRepo> {
    repo: Arc<R>,
}

impl<R: GuardedRepo> Marshaller<R> {
    pub(crate) fn meta<'a>(&self, ctx: &'a Context) -> Result<&'a EntityMeta, PatchError> {
        Ok(ctx
            .registry()
            .meta_of::<R::Entity>()
            .ok_or_else(|| RepoError::NotRegistered(R::repo_name().to_string()))?)
    }
}

pub(crate) fn marshaller_of<T: GuardedRepo>(ctx: &Context) -> Option<Marshaller<T>> {
    Some(Marshaller {
        repo: ctx.registry().repo::<T>()?,
    })
}

/// A converted body, not yet saved. Change `am` if needed, then pass it to `save_patch`.
///
/// ```text
/// let mut p = repo.patch(Some(id), &body).await?;
/// p.am.note = Set(Some("added in code".into()));
/// repo.save_patch(p).await?;
/// ```
pub struct Patch<R: GuardedRepo> {
    /// The values to write (including the primary key on update). May be changed in code.
    pub am: <R::Entity as EntityTrait>::ActiveModel,
    pub(super) id: Option<Key<R>>,
    pub(super) expected: Option<DateTime<Utc>>,
    pub(super) accepted: Vec<String>,
}

impl<R: GuardedRepo> Patch<R> {
    /// Returns the primary key of the row being updated, or `None` for an insert.
    pub fn id(&self) -> Option<&Key<R>> {
        self.id.as_ref()
    }
}

/// Adds `patch` and `save_patch` to `RepoHandle` (`use cakedome::patch::Patching;`).
///
/// ```text
/// let repo = ctx.repo::<OrdersRepo>();
/// let mut p = repo.patch(Some(id), &body).await?;   // does not save
/// p.am.note = Set(Some("added in code".into()));
/// let saved = repo.save_patch(p).await?;            // writes this row
/// ```
///
/// The checks are the same even for an `unchecked()` handle: the mode is not inherited.
#[async_trait]
pub trait Patching<R: GuardedRepo> {
    /// Converts a single row. Association keys are rejected as unknown fields.
    async fn patch(&self, id: Option<Key<R>>, body: &Json) -> Result<Patch<R>, PatchError>;

    /// Saves a converted body in one transaction, checking the optimistic lock and Warnings.
    /// On a conflict it returns `Conflict` with the current row.
    ///
    /// On update, values equal to the current row are omitted after permission checks,
    /// before the rules run. This includes values set on `Patch::am` in code. With no
    /// changed columns, the rules still run but the row is not
    /// written and the save hooks and observers are skipped.
    async fn save_patch(
        &self,
        patch: Patch<R>,
    ) -> Result<<R::Entity as EntityTrait>::Model, PatchError>;
}

#[async_trait]
impl<'c, R: GuardedRepo> Patching<R> for RepoHandle<'c, R> {
    async fn patch(&self, id: Option<Key<R>>, body: &Json) -> Result<Patch<R>, PatchError> {
        let ctx = self.context();
        let marshaller = marshaller_of::<R>(ctx)
            .ok_or_else(|| RepoError::NotRegistered(R::repo_name().to_string()))?;
        let meta = marshaller.meta(ctx)?;
        ctx.check_usable()?;
        let read = marshaller.read_body(ctx, meta, id.as_ref(), body).await?;
        marshaller.marshal(ctx, meta, id.as_ref(), read).await
    }

    async fn save_patch(
        &self,
        patch: Patch<R>,
    ) -> Result<<R::Entity as EntityTrait>::Model, PatchError> {
        let ctx = self.context();
        let marshaller = marshaller_of::<R>(ctx)
            .ok_or_else(|| RepoError::NotRegistered(R::repo_name().to_string()))?;
        let meta = marshaller.meta(ctx)?;
        ctx.check_usable()?;
        marshaller
            .persist(ctx, meta, self.find_options(), patch)
            .await
    }
}

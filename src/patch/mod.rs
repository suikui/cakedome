//! Single-row JSON conversion and persistence.

use std::sync::Arc;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::IntoCondition;
use sea_orm::{DbErr, EntityTrait};
use serde_json::Value as Json;

use crate::context::Context;
use crate::key::Key;
use crate::marshal::FieldErrors;
use crate::registry::EntityMeta;
use crate::repo::{Repo, RepoError, RepoHandle};

mod save;

/// The error of `patch`, `save_patch` and `save_patch_if`.
#[derive(Debug)]
#[non_exhaustive]
pub enum PatchError {
    /// A Repo error (permission, not found, DB, ..).
    Repo(RepoError),
    /// Input validation errors, from both stages.
    Invalid(FieldErrors),
    /// The condition of `save_patch_if` is false. `current` is the current row's `data`, in the
    /// shape `get` returns.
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

pub(crate) struct Marshaller<R: Repo> {
    repo: Arc<R>,
}

impl<R: Repo> Marshaller<R> {
    pub(crate) fn meta<'a>(&self, ctx: &'a Context) -> Result<&'a EntityMeta, PatchError> {
        Ok(ctx
            .registry()
            .meta_of::<R::Entity>()
            .ok_or_else(|| RepoError::NotRegistered(R::repo_name().to_string()))?)
    }
}

pub(crate) fn marshaller_of<T: Repo>(ctx: &Context) -> Option<Marshaller<T>> {
    Some(Marshaller {
        repo: ctx.registry().repo::<T>()?,
    })
}

/// A converted body, not yet saved. Change `am` if needed, then pass it to `save_patch` or
/// `save_patch_if`.
///
/// ```text
/// let mut p = repo.patch(Some(id), &body).await?;
/// p.am.note = Set(Some("added in code".into()));
/// repo.save_patch(p).await?;
/// ```
pub struct Patch<R: Repo> {
    /// The values to write (including the primary key on update). May be changed in code.
    pub am: <R::Entity as EntityTrait>::ActiveModel,
    pub(super) id: Option<Key<R>>,
    pub(super) accepted: Vec<String>,
}

impl<R: Repo> Patch<R> {
    /// Returns the primary key of the row being updated, or `None` for an insert.
    pub fn id(&self) -> Option<&Key<R>> {
        self.id.as_ref()
    }
}

/// Adds `patch`, `save_patch` and `save_patch_if` to `RepoHandle`
/// (`use cakedome::patch::Patching;`).
///
/// ```text
/// let repo = ctx.repo::<OrdersRepo>();
/// let mut p = repo.patch(Some(id), &body).await?;   // does not save
/// p.am.note = Set(Some("added in code".into()));
/// let saved = repo.save_patch(p).await?;            // writes this row
/// ```
#[async_trait]
pub trait Patching<R: Repo> {
    /// Converts a single row. Association keys are rejected as unknown fields.
    ///
    /// The update time column is set by the Repo, and a body with it at the top level (beside
    /// `data`) is a `BadRequest`: to save only if the row is unchanged, pass the expected value to
    /// `save_patch_if` as a condition.
    async fn patch(&self, id: Option<Key<R>>, body: &Json) -> Result<Patch<R>, PatchError>;

    /// Saves a converted body in one transaction, checking Warnings.
    ///
    /// On update, values equal to the current row are omitted after the column permissions are
    /// checked, before `before_save`. This includes values set on `Patch::am` in code. With no
    /// changed column, the current row is returned without calling `before_save`, the
    /// validation, the Warnings, `after_save` or the observers.
    ///
    /// Otherwise the order is that of `RepoHandle::save`, with the Warnings checked after the
    /// validation, on the values after `before_save`.
    async fn save_patch(
        &self,
        patch: Patch<R>,
    ) -> Result<<R::Entity as EntityTrait>::Model, PatchError>;

    /// Saves a converted update like `save_patch`, only if the row meets `condition`, checked as
    /// `RepoHandle::save_if` does. The target row and the accepted Warnings come from `patch`.
    ///
    /// Updates only: a patch for a new row is a `Db` error. If the condition does not hold it
    /// returns `Conflict` with the current row, read again with the View permission and column
    /// restrictions.
    ///
    /// ```text
    /// let p = repo.patch(Some(id), &body).await?;
    /// let saved = repo.save_patch_if(p, products::Column::Version.eq(expected)).await?;
    /// ```
    async fn save_patch_if(
        &self,
        patch: Patch<R>,
        condition: impl IntoCondition + Send,
    ) -> Result<<R::Entity as EntityTrait>::Model, PatchError>;
}

#[async_trait]
impl<'c, R: Repo> Patching<R> for RepoHandle<'c, R> {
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
            .persist(ctx, meta, self.find_options(), patch, None)
            .await
    }

    async fn save_patch_if(
        &self,
        patch: Patch<R>,
        condition: impl IntoCondition + Send,
    ) -> Result<<R::Entity as EntityTrait>::Model, PatchError> {
        let ctx = self.context();
        let marshaller = marshaller_of::<R>(ctx)
            .ok_or_else(|| RepoError::NotRegistered(R::repo_name().to_string()))?;
        let meta = marshaller.meta(ctx)?;
        if patch.id.is_none() {
            return Err(DbErr::Custom("save_patch_if only supports updates".to_string()).into());
        }
        ctx.check_usable()?;
        marshaller
            .persist(
                ctx,
                meta,
                self.find_options(),
                patch,
                Some(condition.into_condition()),
            )
            .await
    }
}

//! Single-row JSON conversion and persistence.

use std::sync::Arc;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::IntoCondition;
use sea_orm::{DbErr, EntityTrait};
use serde_json::Value as Json;

use crate::context::Context;
use crate::dome::Dome;
use crate::key::Key;
use crate::marshal::FieldErrors;
use crate::registry::EntityMeta;
use crate::repo::{Repo, RepoError};

mod save;

/// The error of `patch`, `save_patch` and `save_patch_if`.
#[derive(Debug)]
#[non_exhaustive]
pub enum PatchError {
    /// A Repo error (permission, not found, DB, ..).
    Repo(RepoError),
    /// Input validation errors, from both stages.
    Invalid(FieldErrors),
    /// The condition of `save_patch_if` is false. The row is not read again: an app that shows
    /// the latest row reads it with the primary key of the saved `patch.am`.
    Conflict,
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

pub(crate) struct Marshaller<D: Dome> {
    dome: Arc<D>,
}

impl<D: Dome> Marshaller<D> {
    pub(crate) fn meta<'a>(&self, ctx: &'a Context) -> Result<&'a EntityMeta, PatchError> {
        Ok(ctx.registry().registered_meta::<D>()?)
    }
}

pub(crate) fn marshaller_of<T: Dome>(ctx: &Context) -> Option<Marshaller<T>> {
    Some(Marshaller {
        dome: ctx.registry().dome::<T>()?,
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
pub struct Patch<D: Dome> {
    /// The values to write (including the primary key on update). May be changed in code.
    pub am: <D::Entity as EntityTrait>::ActiveModel,
    pub(super) id: Option<Key<D>>,
    pub(super) accepted: Vec<String>,
}

impl<D: Dome> Patch<D> {
    /// Returns the id passed to `patch`, or `None` for an insert. A save updates the row of the
    /// primary key in `am`, which is another row if the app changed it.
    pub fn id(&self) -> Option<&Key<D>> {
        self.id.as_ref()
    }
}

/// Adds `patch`, `save_patch` and `save_patch_if` to `Repo`
/// (`use cakedome::patch::Patching;`).
///
/// ```text
/// let repo = ctx.repo::<OrdersDome>();
/// let mut p = repo.patch(Some(id), &body).await?;   // does not save
/// p.am.note = Set(Some("added in code".into()));
/// let saved = repo.save_patch(p).await?;            // writes this row
/// ```
#[async_trait]
pub trait Patching<D: Dome> {
    /// Converts a single row. Association keys are rejected as unknown fields, and virtual fields
    /// as `read_only` (`unknown` when hidden).
    ///
    /// The update time column is set by the Repo, and a body with it at the top level (beside
    /// `data`) is a `BadRequest`: to save only if the row is unchanged, pass the expected value to
    /// `save_patch_if` as a condition.
    async fn patch(&self, id: Option<Key<D>>, body: &Json) -> Result<Patch<D>, PatchError>;

    /// Saves a converted body in one transaction, checking Warnings.
    ///
    /// Inside a transaction it joins it, and an `Err` fails it like that of `Repo::save`, Warnings
    /// included.
    ///
    /// On update, values equal to the current row are omitted after the column permissions are
    /// checked, before `before_save`. This includes values set on `Patch::am` in code. With no
    /// changed column, the current row is returned without calling `before_save`, the
    /// validation, the Warnings, `after_save` or the observers.
    ///
    /// Otherwise the order is that of `Repo::save`, with the Warnings checked after the
    /// validation, on the values after `before_save`.
    async fn save_patch(
        &self,
        patch: Patch<D>,
    ) -> Result<<D::Entity as EntityTrait>::Model, PatchError>;

    /// Saves a converted update like `save_patch`, only if the row meets `condition`, checked as
    /// `Repo::save_if` does. The target row is the primary key of `patch.am` when it is saved, and
    /// the accepted Warnings come from `patch`.
    ///
    /// Updates only: a patch for a new row is a `Db` error. If the condition does not hold it
    /// returns `Conflict` without reading the row again; to show the latest row, read it with the
    /// primary key of the saved `patch.am`.
    ///
    /// ```text
    /// let p = repo.patch(Some(id), &body).await?;
    /// let saved = repo.save_patch_if(p, products::Column::Version.eq(expected)).await?;
    /// ```
    async fn save_patch_if(
        &self,
        patch: Patch<D>,
        condition: impl IntoCondition + Send,
    ) -> Result<<D::Entity as EntityTrait>::Model, PatchError>;
}

#[async_trait]
impl<'c, D: Dome> Patching<D> for Repo<'c, D> {
    async fn patch(&self, id: Option<Key<D>>, body: &Json) -> Result<Patch<D>, PatchError> {
        let ctx = self.context();
        let marshaller = marshaller_of::<D>(ctx)
            .ok_or_else(|| RepoError::NotRegistered(D::dome_name().to_string()))?;
        let meta = marshaller.meta(ctx)?;
        ctx.check_usable()?;
        let read = marshaller.read_body(ctx, meta, id.as_ref(), body).await?;
        marshaller.marshal(ctx, meta, id.as_ref(), read).await
    }

    async fn save_patch(
        &self,
        patch: Patch<D>,
    ) -> Result<<D::Entity as EntityTrait>::Model, PatchError> {
        let ctx = self.context();
        let marshaller = marshaller_of::<D>(ctx)
            .ok_or_else(|| RepoError::NotRegistered(D::dome_name().to_string()))?;
        ctx.check_usable()?;
        marshaller
            .persist(ctx, self.find_options(), patch, None)
            .await
    }

    async fn save_patch_if(
        &self,
        patch: Patch<D>,
        condition: impl IntoCondition + Send,
    ) -> Result<<D::Entity as EntityTrait>::Model, PatchError> {
        let ctx = self.context();
        let marshaller = marshaller_of::<D>(ctx)
            .ok_or_else(|| RepoError::NotRegistered(D::dome_name().to_string()))?;
        if patch.id.is_none() {
            return Err(DbErr::Custom("save_patch_if only supports updates".to_string()).into());
        }
        ctx.check_usable()?;
        marshaller
            .persist(
                ctx,
                self.find_options(),
                patch,
                Some(condition.into_condition()),
            )
            .await
    }
}

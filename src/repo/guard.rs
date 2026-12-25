//! The registered Dome of an authorized operation, plus `authorize` and `scoped_condition`.
//!
//! The permission methods are called only from here and `policy::resolve`.

use std::sync::Arc;

use sea_orm::Condition;

use super::RepoError;
use crate::context::Context;
use crate::dome::Dome;
use crate::meta::{SoftDeleteFlag, not_deleted, soft_delete_flag};
use crate::policy::{Action, ColumnAccess, resolve};
use crate::row::ColumnOf;

/// Which rows of a soft-delete table a read takes, by its flag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DeletedRows {
    #[default]
    Without,
    With,
    Only,
}

pub(super) struct Guard<D: Dome> {
    pub(super) dome: Arc<D>,
}

impl<D: Dome> Guard<D> {
    async fn row_access(&self, ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        resolve::row_access(ctx, &*self.dome, action).await
    }

    pub(super) async fn column_access(
        &self,
        ctx: &Context,
    ) -> Result<Arc<ColumnAccess<D::Entity>>, RepoError> {
        resolve::column_access(ctx, &*self.dome).await
    }
}

pub(crate) fn registered_dome<D: Dome>(ctx: &Context) -> Result<Arc<D>, RepoError> {
    ctx.registry()
        .dome::<D>()
        .ok_or_else(|| RepoError::NotRegistered(<D as Dome>::dome_name().to_string()))
}

// Not registered fails with `NotRegistered`, and an unusable connection with the error of
// `check_usable`.
pub(super) async fn authorize<D: Dome>(
    ctx: &Context,
    action: Action,
) -> Result<Guard<D>, RepoError> {
    let dome = registered_dome::<D>(ctx)?;
    ctx.check_usable()?;
    if !resolve::can(ctx, &*dome, action).await? {
        return Err(RepoError::Forbidden);
    }
    Ok(Guard { dome })
}

// The soft-delete flag of `D`, for an operation that makes no sense without one.
pub(super) fn deleted_flag<D: Dome>(
    ctx: &Context,
) -> Result<SoftDeleteFlag<ColumnOf<D>>, RepoError> {
    let meta = ctx.registry().registered_meta::<D>()?;
    soft_delete_flag::<D::Entity>(meta)?.ok_or_else(|| {
        RepoError::usage(format!(
            "{}: only a table with soft delete has deleted rows",
            <D as Dome>::dome_name()
        ))
    })
}

pub(super) async fn scoped_condition<D: Dome>(
    ctx: &Context,
    guard: &Guard<D>,
    action: Action,
    deleted: DeletedRows,
) -> Result<Condition, RepoError> {
    let meta = ctx.registry().registered_meta::<D>()?;
    let kept = match deleted {
        DeletedRows::Without => not_deleted::<D::Entity>(meta)?,
        DeletedRows::With => None,
        DeletedRows::Only => Some(deleted_flag::<D>(ctx)?.is_deleted()),
    };
    let mut cond = Condition::all().add(guard.row_access(ctx, action).await?);
    if let Some(kept) = kept {
        cond = cond.add(kept);
    }
    Ok(cond)
}

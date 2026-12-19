//! The registered Repo of an authorized operation, plus `authorize` and `base_condition`.
//!
//! The permission methods are called only from here and `policy::resolve`.

use std::sync::Arc;

use sea_orm::{ColumnTrait, Condition};

use super::{Repo, RepoError};
use crate::context::Context;
use crate::meta::soft_delete_column;
use crate::policy::{Action, ColumnAccess, resolve};

pub(super) struct Guard<R: Repo> {
    pub(super) repo: Arc<R>,
}

impl<R: Repo> Guard<R> {
    async fn row_access(&self, ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        resolve::row_access(ctx, &*self.repo, action).await
    }

    pub(super) async fn column_access(
        &self,
        ctx: &Context,
    ) -> Result<Arc<ColumnAccess<R::Entity>>, RepoError> {
        resolve::column_access(ctx, &*self.repo).await
    }
}

pub(super) fn registered<R: Repo>(ctx: &Context) -> Result<Arc<R>, RepoError> {
    ctx.registry()
        .repo::<R>()
        .ok_or_else(|| RepoError::NotRegistered(<R as super::Repo>::repo_name().to_string()))
}

// Not registered fails with `NotRegistered`, and an unusable connection with the error of
// `check_usable`, both without marking.
pub(super) async fn authorize<R: Repo>(
    ctx: &Context,
    action: Action,
) -> Result<Guard<R>, RepoError> {
    let repo = registered::<R>(ctx)?;
    ctx.check_usable()?;
    if !resolve::can(ctx, &*repo, action).await? {
        return Err(if ctx.identity().is_authenticated() {
            RepoError::Forbidden
        } else {
            RepoError::Unauthenticated
        });
    }
    ctx.authz().mark();
    Ok(Guard { repo })
}

// `Activatable` rows are not filtered by their flag: inactive rows are still targets.
pub(super) async fn base_condition<R: Repo>(
    ctx: &Context,
    guard: &Guard<R>,
    action: Action,
) -> Result<Condition, RepoError> {
    scoped_condition(ctx, guard, action, true).await
}

// `only_active` false keeps soft-deleted rows.
pub(super) async fn scoped_condition<R: Repo>(
    ctx: &Context,
    guard: &Guard<R>,
    action: Action,
    only_active: bool,
) -> Result<Condition, RepoError> {
    let meta = ctx.registry().registered_meta::<R>()?;
    let soft = if only_active {
        soft_delete_column::<R::Entity>(meta)?
    } else {
        None
    };
    let mut cond = Condition::all().add(guard.row_access(ctx, action).await?);
    if let Some(flag) = soft {
        cond = cond.add(flag.eq(true));
    }
    Ok(cond)
}

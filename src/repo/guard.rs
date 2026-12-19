//! The registered Dome of an authorized operation, plus `authorize` and `base_condition`.
//!
//! The permission methods are called only from here and `policy::resolve`.

use std::sync::Arc;

use sea_orm::{ColumnTrait, Condition};

use super::RepoError;
use crate::context::Context;
use crate::dome::Dome;
use crate::meta::soft_delete_column;
use crate::policy::{Action, ColumnAccess, resolve};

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

pub(super) fn registered<D: Dome>(ctx: &Context) -> Result<Arc<D>, RepoError> {
    ctx.registry()
        .dome::<D>()
        .ok_or_else(|| RepoError::NotRegistered(<D as Dome>::dome_name().to_string()))
}

// Not registered fails with `NotRegistered`, and an unusable connection with the error of
// `check_usable`, both without marking.
pub(super) async fn authorize<D: Dome>(
    ctx: &Context,
    action: Action,
) -> Result<Guard<D>, RepoError> {
    let dome = registered::<D>(ctx)?;
    ctx.check_usable()?;
    if !resolve::can(ctx, &*dome, action).await? {
        return Err(if ctx.identity().is_authenticated() {
            RepoError::Forbidden
        } else {
            RepoError::Unauthenticated
        });
    }
    ctx.authz().mark();
    Ok(Guard { dome })
}

// `Activatable` rows are not filtered by their flag: inactive rows are still targets.
pub(super) async fn base_condition<D: Dome>(
    ctx: &Context,
    guard: &Guard<D>,
    action: Action,
) -> Result<Condition, RepoError> {
    scoped_condition(ctx, guard, action, true).await
}

// `only_active` false keeps soft-deleted rows.
pub(super) async fn scoped_condition<D: Dome>(
    ctx: &Context,
    guard: &Guard<D>,
    action: Action,
    only_active: bool,
) -> Result<Condition, RepoError> {
    let meta = ctx.registry().registered_meta::<D>()?;
    let soft = if only_active {
        soft_delete_column::<D::Entity>(meta)?
    } else {
        None
    };
    let mut cond = Condition::all().add(guard.row_access(ctx, action).await?);
    if let Some(flag) = soft {
        cond = cond.add(flag.eq(true));
    }
    Ok(cond)
}

//! The `permissions` part of a schema.

use super::Permissions;
use crate::context::Context;
use crate::json::TargetOps;
use crate::meta::Lifecycle;
use crate::policy::Action;
use crate::repo::RepoError;

/// An Activatable table is deactivated instead of deleted, so `delete` is false.
pub(crate) async fn permissions_of(
    ctx: &Context,
    ops: &dyn TargetOps,
    lifecycle: Lifecycle,
) -> Result<Permissions, RepoError> {
    Ok(Permissions {
        view: ops.can(ctx, Action::View).await?,
        add: ops.can(ctx, Action::Add).await?,
        edit: ops.can(ctx, Action::Edit).await?,
        delete: !matches!(lifecycle, Lifecycle::Activatable(_))
            && ops.can(ctx, Action::Delete).await?,
    })
}

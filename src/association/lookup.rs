//! The registered declaration that an operation runs with, looked up by the name of the declaration
//! the caller passes.

use std::sync::Arc;

use super::Association;
use crate::context::Context;
use crate::dome::Dome;
use crate::repo::RepoError;

pub(crate) fn registered_declaration<'c, S: Dome, A: Association>(
    ctx: &'c Context,
    name: &str,
) -> Result<&'c A, RepoError> {
    declared::<S>(ctx, name)?
        .as_any()
        .downcast_ref::<A>()
        .ok_or_else(|| mismatch::<S>(name, "the kind or type differs"))
}

/// Same checks as `registered_declaration`, returning the registered association itself.
pub(crate) fn registered_association<S: Dome, A: Association>(
    ctx: &Context,
    name: &str,
) -> Result<Arc<dyn Association>, RepoError> {
    let association = declared::<S>(ctx, name)?;
    if association.as_any().is::<A>() {
        Ok(Arc::clone(association))
    } else {
        Err(mismatch::<S>(name, "the kind or type differs"))
    }
}

/// Same checks as `registered_declaration`, and `Forbidden` unless the viewer may use the
/// association. In a failed transaction, the error of `check_usable`, before the application's
/// permission methods run.
pub(super) async fn check_association<S: Dome, A: Association>(
    ctx: &Context,
    name: &str,
) -> Result<(), RepoError> {
    let association = registered_declaration::<S, A>(ctx, name)?;
    ctx.check_usable()?;
    require_usable(ctx, association).await
}

pub(crate) async fn require_usable(
    ctx: &Context,
    association: &dyn Association,
) -> Result<(), RepoError> {
    if association.usable(ctx).await? {
        Ok(())
    } else {
        Err(RepoError::Forbidden)
    }
}

fn mismatch<S: Dome>(name: &str, reason: &str) -> RepoError {
    RepoError::usage(format!(
        "{}: the declaration of association {name} does not match the registration ({reason})",
        <S as Dome>::dome_name()
    ))
}

fn declared<'c, S: Dome>(
    ctx: &'c Context,
    name: &str,
) -> Result<&'c Arc<dyn Association>, RepoError> {
    let relations = ctx
        .registry()
        .relations_of::<S::Entity>()
        .ok_or_else(|| RepoError::NotRegistered(<S as Dome>::dome_name().to_string()))?;
    relations
        .iter()
        .find(|a| a.name() == name)
        .ok_or_else(|| mismatch::<S>(name, "no association with that name is registered"))
}

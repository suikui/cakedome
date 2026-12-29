//! Paths of association names, such as `items.tag`, followed level by level.

use std::sync::Arc;

use super::RepoError;
use crate::association::Association;
use crate::context::Context;
use crate::registry::EntityMeta;

/// One name of a path, with the entity it is looked up on.
pub(super) struct Level<'c, 'p> {
    pub(super) owner: &'c EntityMeta,
    pub(super) name: &'p str,
    /// `None` if `owner` has no association with that name. The path is then not followed further.
    pub(super) association: Option<&'c Arc<dyn Association>>,
}

pub(super) fn names(path: &str) -> std::str::Split<'_, char> {
    path.split('.')
}

/// Looks up the names of `path` from `meta` on, without the permission methods. Ends early after a
/// name that is not found, or an association whose target is not registered.
pub(super) fn levels<'c, 'p>(
    ctx: &'c Context,
    meta: &'c EntityMeta,
    path: &'p str,
) -> impl Iterator<Item = Level<'c, 'p>> {
    let mut next = Some(meta);
    names(path).map_while(move |name| {
        let owner = next?;
        let association = owner.relation(name);
        next = association.and_then(|a| ctx.registry().meta(a.target()));
        Some(Level {
            owner,
            name,
            association,
        })
    })
}

/// Returns the associations of `path` up to the first level that is not found or not
/// `Association::usable`.
pub(super) async fn usable_part(
    ctx: &Context,
    meta: &EntityMeta,
    path: &str,
) -> Result<Vec<Arc<dyn Association>>, RepoError> {
    let mut found = Vec::new();
    for level in levels(ctx, meta, path) {
        match level.association {
            Some(association) if association.usable(ctx).await? => found.push(association.clone()),
            _ => break,
        }
    }
    Ok(found)
}

/// The associations that a path of `Find` can have. Rows are attached level by level, and a path as
/// long as a user likes, which associations that refer to each other allow, would overflow the stack
/// and end the process.
const MAX_LEVELS: usize = 10;

/// Returns the associations of `path`, or `UnknownPath` if it has more than `MAX_LEVELS`, or a level
/// is not found or not `Association::usable`.
pub(super) async fn usable_path(
    ctx: &Context,
    meta: &EntityMeta,
    path: &str,
) -> Result<Vec<Arc<dyn Association>>, RepoError> {
    let unknown = || RepoError::UnknownPath(path.to_string());
    let count = names(path).count();
    if count > MAX_LEVELS {
        return Err(unknown());
    }
    let found = usable_part(ctx, meta, path).await?;
    if found.len() < count {
        return Err(unknown());
    }
    Ok(found)
}

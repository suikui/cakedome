//! Paths of association names, such as `items.tag`, followed level by level, and those that end with
//! the name of a column, such as `customer.name`.

use std::sync::Arc;

use sea_orm::sea_query::Expr;

use super::RepoError;
use crate::association::{Association, RelationKind};
use crate::context::Context;
use crate::dome::Dome;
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

/// The associations between the rows of a `Find` and the table that a name leads to. Rows are attached,
/// and the subqueries of an order or a filter are nested, level by level, and a path as long as a user
/// likes, which associations that refer to each other allow, would overflow the stack and end the
/// process.
const MAX_LEVELS: usize = 10;

/// A table that the names of a path are looked up on.
#[derive(Clone, Copy)]
pub(super) struct Place<'c> {
    pub(super) meta: &'c EntityMeta,
    /// The associations that lead here from the rows of the `Find`.
    levels: usize,
}

impl<'c> Place<'c> {
    /// The rows of the `Find` themselves.
    pub(super) fn own<D: Dome>(ctx: &'c Context) -> Result<Self, RepoError> {
        let meta = ctx.registry().registered_meta::<D>()?;
        Ok(Self { meta, levels: 0 })
    }
}

/// Returns the associations of `path` and the table that they lead to, or `None` if that is more than
/// `MAX_LEVELS` away, or a level is not found or not `Association::usable`.
async fn usable_whole<'c>(
    ctx: &'c Context,
    from: Place<'c>,
    path: &str,
) -> Result<Option<(Vec<Arc<dyn Association>>, Place<'c>)>, RepoError> {
    let count = names(path).count();
    let levels = from.levels + count;
    if levels > MAX_LEVELS {
        return Ok(None);
    }
    let found = usable_part(ctx, from.meta, path).await?;
    if found.len() < count {
        return Ok(None);
    }
    let target = found.last().and_then(|a| ctx.registry().meta(a.target()));
    Ok(target.map(|meta| (found, Place { meta, levels })))
}

pub(super) fn unknown(path: &str) -> RepoError {
    RepoError::UnknownPath(path.to_string())
}

/// Returns the associations of `path` and the table that they lead to, or `UnknownPath` if they cannot
/// be followed to the end.
pub(super) async fn usable_path<'c>(
    ctx: &'c Context,
    from: Place<'c>,
    path: &str,
) -> Result<(Vec<Arc<dyn Association>>, Place<'c>), RepoError> {
    usable_whole(ctx, from, path)
        .await?
        .ok_or_else(|| unknown(path))
}

/// Returns the associations of `path`, all but its last name, and the column that the last one names
/// by its JSON key, as an expression for a query on the table that they lead to.
///
/// `UnknownPath` if the associations cannot be followed to the end or one is not of a kind that
/// `passes`, and if there is no such column or the viewer may not know it.
pub(super) async fn column_path(
    ctx: &Context,
    from: Place<'_>,
    path: &str,
    passes: fn(RelationKind) -> bool,
) -> Result<(Vec<Arc<dyn Association>>, Expr), RepoError> {
    let ((associations, place), json_key) = match path.rsplit_once('.') {
        Some((associations, json_key)) => {
            let found = usable_whole(ctx, from, associations).await?;
            (found.ok_or_else(|| unknown(path))?, json_key)
        }
        None => ((Vec::new(), from), path),
    };
    if !associations.iter().all(|a| passes(a.info().kind)) {
        return Err(unknown(path));
    }
    let column = match ctx.registry().ops(&place.meta.name) {
        Some(ops) => ops.column_by_key(ctx, json_key).await?,
        None => None,
    };
    Ok((associations, column.ok_or_else(|| unknown(path))?))
}

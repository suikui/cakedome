//! The contains of `Dome::default_contain`, which names its associations.

use std::any::Any;
use std::sync::Arc;

use super::RepoError;
use super::contain::{Containable, ErasedContain, With, contained_twice};
use crate::association::Association;
use crate::context::Context;
use crate::dome::Dome;
use crate::registry::EntityMeta;

/// A tree of associations to include; one node per name on each level, in first-seen order. `pub` for
/// the hidden methods of `Association`; the module is private.
#[derive(Clone, Debug, Default)]
pub struct ContainTree {
    nodes: Vec<ContainNode>,
}

/// One association in the tree and the associations to include from its target rows.
#[derive(Clone, Debug)]
struct ContainNode {
    relation: Arc<dyn Association>,
    children: ContainTree,
}

impl ContainTree {
    /// Adds a path (associations in level order) to the tree, sharing nodes with the same name.
    ///
    /// A missing node is appended with empty children and the rest of the path is added below it,
    /// so `items` and `items.product` together load the items once, and node order is first-seen
    /// order. Each step shortens the path, so it stops even if the associations form a cycle.
    fn insert(&mut self, path: &[Arc<dyn Association>]) {
        let Some((first, rest)) = path.split_first() else {
            return;
        };
        let index = match self
            .nodes
            .iter()
            .position(|n| n.relation.name() == first.name())
        {
            Some(i) => i,
            None => {
                self.nodes.push(ContainNode {
                    relation: first.clone(),
                    children: ContainTree::default(),
                });
                self.nodes.len() - 1
            }
        };
        self.nodes[index].children.insert(rest);
    }
}

/// Returns the paths of `Dome::default_contain`, checked without the permission methods.
///
/// Whatever the permissions, an empty or unregistered name on any level is `RepoError::Usage`, and
/// so is a path that starts with one of `contains`. A level whose owner is not registered is not
/// checked.
pub(super) fn default_paths<D: Dome>(
    ctx: &Context,
    contains: &[Arc<dyn ErasedContain<D>>],
) -> Result<Vec<&'static str>, RepoError> {
    let meta = ctx.registry().registered_meta::<D>()?;
    let ops = ctx
        .registry()
        .ops(&meta.name)
        .ok_or_else(|| RepoError::NotRegistered(meta.name.clone()))?;
    let paths = ops.default_contain(ctx);
    for path in &paths {
        check_default_path(ctx, meta, path)?;
        let first = path.split('.').next();
        if let Some(contained) = contains.iter().find(|c| Some(c.name()) == first) {
            return Err(contained_twice(contained.name()));
        }
    }
    Ok(paths)
}

/// Builds the contains of `paths`, following each until a level is unusable.
pub(super) async fn usable_contains<D: Dome>(
    ctx: &Context,
    paths: &[&str],
) -> Result<Vec<Arc<dyn ErasedContain<D>>>, RepoError> {
    let meta = ctx.registry().registered_meta::<D>()?;
    let mut tree = ContainTree::default();
    for path in paths {
        tree.insert(&trace(ctx, meta, path).await?);
    }
    build_contains::<D>(&tree)
}

fn build_contains<D: Dome>(
    tree: &ContainTree,
) -> Result<Vec<Arc<dyn ErasedContain<D>>>, RepoError> {
    tree.nodes
        .iter()
        .map(|node| {
            let contain = node.relation.contain_tree(&node.children)?;
            match contain.downcast::<Arc<dyn ErasedContain<D>>>() {
                Ok(contain) => Ok(*contain),
                Err(_) => Err(RepoError::usage(format!(
                    "cannot look up the typed declaration of association {} (the registered Dome type differs from the declaration)",
                    node.relation.name()
                ))),
            }
        })
        .collect()
}

/// `Association::contain_tree` of `declaration`.
pub(crate) fn contain_tree<S: Dome, A: Containable<S>>(
    declaration: A,
    children: &ContainTree,
) -> Result<Box<dyn Any + Send + Sync>, RepoError> {
    let mut with = With::<A, A::Target>::new(declaration);
    with.children = build_contains::<A::Target>(children)?;
    let contain: Arc<dyn ErasedContain<S>> = Arc::new(with);
    Ok(Box::new(contain))
}

/// Follows a path level by level and returns the associations found, up to the first level that is
/// not `Association::usable`.
///
/// From the second level, the target entity's associations are looked up by name.
async fn trace(
    ctx: &Context,
    meta: &EntityMeta,
    path: &str,
) -> Result<Vec<Arc<dyn Association>>, RepoError> {
    let mut found: Vec<Arc<dyn Association>> = Vec::new();
    for segment in path.split('.') {
        let relations = match found.last() {
            None => Some(&meta.relations),
            Some(previous) => ctx
                .registry()
                .meta(previous.target())
                .map(|target| &target.relations),
        };
        match relations.and_then(|rs| rs.iter().find(|r| r.name() == segment)) {
            Some(r) if r.usable(ctx).await? => found.push(r.clone()),
            _ => break,
        }
    }
    Ok(found)
}

fn check_default_path(ctx: &Context, meta: &EntityMeta, path: &str) -> Result<(), RepoError> {
    if path.split('.').any(str::is_empty) {
        return Err(RepoError::usage(format!(
            "{}: default_contain {path} has an empty name",
            meta.name
        )));
    }
    let mut owner = Some(meta);
    for segment in path.split('.') {
        let Some(current) = owner else {
            break;
        };
        let Some(relation) = current.relations.iter().find(|r| r.name() == segment) else {
            return Err(RepoError::usage(format!(
                "{}: default_contain {path}: {segment} is not registered on {}",
                meta.name, current.name
            )));
        };
        owner = ctx.registry().meta(relation.target());
    }
    Ok(())
}

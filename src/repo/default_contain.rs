//! The contains of `Dome::default_contain`, which names its associations.

use std::any::Any;
use std::sync::Arc;

use super::RepoError;
use super::contain::{Containable, ErasedContain, With};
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

pub(super) async fn default_contains<D: Dome>(
    ctx: &Context,
) -> Result<Vec<Arc<dyn ErasedContain<D>>>, RepoError> {
    let meta = ctx.registry().registered_meta::<D>()?;
    build_contains::<D>(&default_contain_tree(ctx, meta).await?)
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

/// Builds a tree from each path of the entity's `Dome::default_contain`, following it until a level
/// is unusable.
///
/// Every level is first checked against the registered associations, whatever the permissions:
/// an empty or unregistered name is `RepoError::Usage`. A level whose owner is not registered is
/// not checked.
async fn default_contain_tree(ctx: &Context, meta: &EntityMeta) -> Result<ContainTree, RepoError> {
    let ops = ctx
        .registry()
        .ops(&meta.name)
        .ok_or_else(|| RepoError::NotRegistered(meta.name.clone()))?;
    let mut tree = ContainTree::default();
    for path in ops.default_contain(ctx) {
        check_default_path(ctx, meta, path)?;
        tree.insert(&trace(ctx, meta, path).await?);
    }
    Ok(tree)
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

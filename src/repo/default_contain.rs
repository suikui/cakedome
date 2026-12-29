//! The contains given by name: the paths of `Find::contain_path` and `Dome::default_contain`.

use std::any::Any;
use std::sync::Arc;

use super::RepoError;
use super::contain::{Containable, ErasedContain, With, contained_twice};
use super::guard::registered_dome;
use super::path::{Place, levels, names, usable_part, usable_path};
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
    let paths = registered_dome::<D>(ctx)?.default_contain(ctx);
    for path in &paths {
        check_default_path(ctx, meta, path)?;
        check_not_contained(path, contains)?;
    }
    Ok(paths)
}

/// Refuses a path that starts with one of `contains`: the two cannot be read as one, because a
/// declaration may carry conditions of its own.
pub(super) fn check_not_contained<D: Dome>(
    path: &str,
    contains: &[Arc<dyn ErasedContain<D>>],
) -> Result<(), RepoError> {
    let first = names(path).next();
    match contains.iter().find(|c| Some(c.name()) == first) {
        Some(contained) => Err(contained_twice(contained.name())),
        None => Ok(()),
    }
}

/// Builds the contains of `paths`, each of which must be usable to its end, and of `defaults`, each
/// followed until a level is unusable. An association they share is contained once.
pub(super) async fn usable_contains<D: Dome>(
    ctx: &Context,
    paths: &[String],
    defaults: &[&str],
) -> Result<Vec<Arc<dyn ErasedContain<D>>>, RepoError> {
    let own = Place::own::<D>(ctx)?;
    let mut tree = ContainTree::default();
    for path in paths {
        let (associations, _) = usable_path(ctx, own, path).await?;
        tree.insert(&associations);
    }
    for path in defaults {
        tree.insert(&usable_part(ctx, own.meta, path).await?);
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

fn check_default_path(ctx: &Context, meta: &EntityMeta, path: &str) -> Result<(), RepoError> {
    if names(path).any(str::is_empty) {
        return Err(RepoError::usage(format!(
            "{}: default_contain {path} has an empty name",
            meta.name
        )));
    }
    for level in levels(ctx, meta, path) {
        if level.association.is_none() {
            return Err(RepoError::usage(format!(
                "{}: default_contain {path}: {} is not registered on {}",
                meta.name, level.name, level.owner.name
            )));
        }
    }
    Ok(())
}

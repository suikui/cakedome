//! The tree of associations to include (`ContainTree`) and JSON conversion of typed `Loaded` rows.

use crate::dome::{Dome, DomeEntity};
use std::sync::Arc;

use sea_orm::DbErr;
use serde_json::{Map, Value as Json};

use super::JsonFor;
use crate::association::Association;
use crate::context::Context;
use crate::registry::EntityMeta;
use crate::repo::{Loaded, RepoError, typed_decl_of};

/// A tree of associations to include; one node per name on each level, in first-seen order.
#[derive(Clone, Debug, Default)]
pub(crate) struct ContainTree {
    pub(crate) nodes: Vec<ContainNode>,
}

/// One association in the tree and the associations to include from its target rows.
#[derive(Clone, Debug)]
pub(crate) struct ContainNode {
    pub(crate) relation: Arc<dyn Association>,
    pub(crate) children: ContainTree,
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

impl<D, E> JsonFor<D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    pub(crate) async fn attach_loaded(
        ctx: &Context,
        rows: &[&Loaded<E::Model>],
        datas: &mut [Map<String, Json>],
        tree: &ContainTree,
    ) -> Result<(), RepoError> {
        for node in &tree.nodes {
            let name = node.relation.name();
            let missing = || {
                RepoError::from(DbErr::Custom(format!(
                    "association {name} was not loaded (the typed contain does not match the tree)"
                )))
            };
            let target = typed_decl_of::<D>(node.relation.as_ref())
                .ok_or_else(|| {
                    RepoError::from(DbErr::Custom(format!(
                        "cannot look up the typed declaration of association {name}"
                    )))
                })?
                .target_json(ctx)?;
            let values = rows
                .iter()
                .map(|r| r.related_raw(name).ok_or_else(missing))
                .collect::<Result<Vec<_>, _>>()?;
            let jsons = target
                .related_json(ctx, node.relation.as_ref(), &node.children, &values)
                .await?;
            for (data, json) in datas.iter_mut().zip(jsons) {
                data.insert(name.to_string(), json);
            }
        }
        Ok(())
    }
}

pub(crate) async fn loaded_to_json<D: Dome>(
    ctx: &Context,
    rows: &[Loaded<<D::Entity as sea_orm::EntityTrait>::Model>],
) -> Result<Vec<Json>, RepoError> {
    JsonFor::<D>::of(ctx)?.loaded_data(ctx, rows).await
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
/// an empty or unregistered name is `RepoError::Db`. A level whose owner is not registered is not
/// checked.
pub(crate) async fn default_contain_tree(
    ctx: &Context,
    meta: &EntityMeta,
) -> Result<ContainTree, RepoError> {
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
        return Err(misconfigured(format!(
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
            return Err(misconfigured(format!(
                "{}: default_contain {path}: {segment} is not registered on {}",
                meta.name, current.name
            )));
        };
        owner = ctx.registry().meta(relation.target());
    }
    Ok(())
}

fn misconfigured(message: String) -> RepoError {
    RepoError::Db(DbErr::Custom(message))
}

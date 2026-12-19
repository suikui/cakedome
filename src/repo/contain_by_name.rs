//! Contains built from a tree of association names, for layers on top of the ORM (such as a JSON
//! API), with the type-erased declarations they are built from.

use std::any::Any;
use std::marker::PhantomData;
use std::sync::Arc;

use sea_orm::DbErr;
use serde_json::Value as Json;

use super::contain::{Containable, ErasedContain, Slot, With, load_all, validate_all};
use super::{Loaded, RepoError};
use crate::association::Association;
use crate::association::{LoadQuery, Loadable, ModelOf};
use crate::context::Context;
use crate::dome::Dome;
use crate::json::{JsonFor, JsonTarget, TargetOps, default_contain_tree, ops_of};
use crate::key::{Key, RowId, RowKey};
use crate::registry::Registry;

pub(crate) trait TypedDecl<S: Dome>: Send + Sync {
    fn build(
        &self,
        registry: &Registry,
        tree: &NameTree,
    ) -> Result<Arc<dyn ErasedContain<S>>, RepoError>;

    fn target_json(&self, ctx: &Context) -> Result<Box<dyn JsonTarget>, RepoError>;

    fn target_id_from_json(&self, value: &Json) -> Option<RowId>;

    fn target_ops(&self) -> Arc<dyn TargetOps>;
}

pub(crate) fn typed_decl_of<S: Dome>(relation: &dyn Association) -> Option<Arc<dyn TypedDecl<S>>> {
    relation
        .typed_contain()
        .downcast_ref::<Arc<dyn TypedDecl<S>>>()
        .cloned()
}

struct Decl<A, T>(A, PhantomData<fn() -> T>);

/// Boxes a typed declaration for `Association::typed_contain`.
pub fn typed_contain<S: Dome, A>(declaration: A) -> Box<dyn Any + Send + Sync>
where
    A: Containable<S> + Loadable<S>,
{
    Box::new(typed_decl::<S, <A as Loadable<S>>::Target, A>(declaration))
}

pub(crate) fn typed_decl<S: Dome, T: Dome, A>(declaration: A) -> Arc<dyn TypedDecl<S>>
where
    A: Containable<S> + Loadable<S, Target = T>,
{
    Arc::new(Decl(declaration, PhantomData::<fn() -> T>))
}

impl<S: Dome, T: Dome, A> TypedDecl<S> for Decl<A, T>
where
    A: Containable<S> + Loadable<S, Target = T>,
{
    fn build(
        &self,
        registry: &Registry,
        tree: &NameTree,
    ) -> Result<Arc<dyn ErasedContain<S>>, RepoError> {
        if tree.nodes.is_empty() {
            return Ok(Arc::new(Slot(self.0.clone())));
        }
        let mut with = With {
            inner: self.0.clone(),
            children: Vec::new(),
            query: LoadQuery::new(),
        };
        for (name, sub) in &tree.nodes {
            let child = registry.typed_decl::<T>(name).ok_or_else(|| {
                RepoError::Db(DbErr::Custom(format!(
                    "cannot look up the typed declaration of association {name} (the registered Dome type differs from the declaration)"
                )))
            })?;
            with.children.push(child.build(registry, sub)?);
        }
        Ok(Arc::new(Slot(with)))
    }

    fn target_json(&self, ctx: &Context) -> Result<Box<dyn JsonTarget>, RepoError> {
        Ok(Box::new(JsonFor::<T>::of(ctx)?))
    }

    fn target_id_from_json(&self, value: &Json) -> Option<RowId> {
        Key::<T>::from_json(value).map(RowKey::into_row_id)
    }

    fn target_ops(&self) -> Arc<dyn TargetOps> {
        ops_of::<T>()
    }
}

/// A tree of association names; a name at one level appears once, so `items` and `items.product`
/// share `items`. For layers built on top of the ORM (such as a JSON API).
#[derive(Default)]
pub struct NameTree {
    pub(crate) nodes: Vec<(String, NameTree)>,
}

pub(super) async fn default_contains<D: Dome>(
    ctx: &Context,
) -> Result<Vec<Arc<dyn ErasedContain<D>>>, RepoError> {
    let registry = ctx.registry();
    let Some(meta) = registry.meta_of::<D::Entity>() else {
        return Err(RepoError::NotRegistered(
            <D as Dome>::dome_name().to_string(),
        ));
    };
    let tree = default_contain_tree(ctx, meta).await?;
    build_contains::<D>(registry, &tree.names())
}

fn build_contains<D: Dome>(
    registry: &Registry,
    tree: &NameTree,
) -> Result<Vec<Arc<dyn ErasedContain<D>>>, RepoError> {
    tree.nodes
        .iter()
        .map(|(name, sub)| {
            let decl = registry.typed_decl::<D>(name).ok_or_else(|| {
                RepoError::Db(DbErr::Custom(format!(
                    "cannot look up the typed declaration of association {name} (the registered Dome type differs from the declaration)"
                )))
            })?;
            decl.build(registry, sub)
        })
        .collect()
}

/// Loads the associations in `tree` for `rows` and attaches them. For layers built on top of the
/// ORM (such as a JSON API).
///
/// Never skips checks; the caller must pass a tree already limited to usable levels.
pub async fn load_related<D: Dome>(
    ctx: &Context,
    tree: &NameTree,
    rows: Vec<ModelOf<D>>,
) -> Result<Vec<Loaded<ModelOf<D>>>, RepoError> {
    let contains = build_contains::<D>(ctx.registry(), tree)?;
    validate_all(&contains)?;
    let handle = ctx.repo::<D>();
    load_all(
        &handle,
        &contains,
        rows.into_iter().map(Loaded::new).collect(),
    )
    .await
}

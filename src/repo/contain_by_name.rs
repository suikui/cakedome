//! The contains of `Dome::default_contain`, which names its associations, and the type-erased
//! declarations they are built from.

use std::any::Any;
use std::marker::PhantomData;
use std::sync::Arc;

use sea_orm::DbErr;
use serde_json::Value as Json;

use super::RepoError;
use super::contain::{Containable, ErasedContain, Slot, With};
use crate::association::{Association, Loadable};
use crate::context::Context;
use crate::dome::Dome;
use crate::json::{ContainTree, JsonFor, JsonTarget, default_contain_tree};
use crate::key::{Key, RowId, RowKey};

pub(crate) trait TypedDecl<S: Dome>: Send + Sync {
    /// Builds the contain of this association, with `children` nested.
    fn build(&self, children: &ContainTree) -> Result<Arc<dyn ErasedContain<S>>, RepoError>;

    fn target_json(&self, ctx: &Context) -> Result<Box<dyn JsonTarget>, RepoError>;

    fn target_id_from_json(&self, value: &Json) -> Option<RowId>;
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
    fn build(&self, children: &ContainTree) -> Result<Arc<dyn ErasedContain<S>>, RepoError> {
        if children.nodes.is_empty() {
            return Ok(Arc::new(Slot(self.0.clone())));
        }
        let mut with = With::new(self.0.clone());
        with.children = build_contains::<T>(children)?;
        Ok(Arc::new(Slot(with)))
    }

    fn target_json(&self, ctx: &Context) -> Result<Box<dyn JsonTarget>, RepoError> {
        Ok(Box::new(JsonFor::<T>::of(ctx)?))
    }

    fn target_id_from_json(&self, value: &Json) -> Option<RowId> {
        Key::<T>::from_json(value).map(RowKey::into_row_id)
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
            let decl = typed_decl_of::<D>(node.relation.as_ref()).ok_or_else(|| {
                RepoError::Db(DbErr::Custom(format!(
                    "cannot look up the typed declaration of association {} (the registered Dome type differs from the declaration)",
                    node.relation.name()
                )))
            })?;
            decl.build(&node.children)
        })
        .collect()
}

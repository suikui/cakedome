//! The type-erased declaration of an association, for callers that hold it as `dyn Association`.

use std::any::Any;
use std::marker::PhantomData;
use std::sync::Arc;

use super::RepoError;
use super::contain::{Containable, ErasedContain, Slot, With};
use super::default_contain::{ContainTree, build_contains};
use crate::association::{Association, Loadable};
use crate::context::Context;
use crate::dome::Dome;
use crate::json::{JsonFor, JsonTarget};

pub(crate) trait TypedDecl<S: Dome>: Send + Sync {
    /// Builds the contain of this association, with `children` nested.
    fn build(&self, children: &ContainTree) -> Result<Arc<dyn ErasedContain<S>>, RepoError>;

    fn target_json(&self, ctx: &Context) -> Result<Box<dyn JsonTarget>, RepoError>;
}

pub(crate) fn typed_decl_of<S: Dome>(relation: &dyn Association) -> Option<Arc<dyn TypedDecl<S>>> {
    relation
        .typed_contain()
        .downcast_ref::<Arc<dyn TypedDecl<S>>>()
        .cloned()
}

struct Decl<A, T>(A, PhantomData<fn() -> T>);

/// Boxes a typed declaration for `Association::typed_contain`.
pub(crate) fn typed_contain<S: Dome, A>(declaration: A) -> Box<dyn Any + Send + Sync>
where
    A: Containable<S> + Loadable<S>,
{
    let decl: Arc<dyn TypedDecl<S>> = Arc::new(Decl(declaration, PhantomData::<fn() -> A::Target>));
    Box::new(decl)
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
}

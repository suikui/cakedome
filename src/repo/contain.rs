//! `Containable` and the nested contain `With`: load the associations of rows and attach them.

use std::any::{Any, TypeId};
use std::collections::HashSet;
use std::sync::Arc;

use sea_orm::prelude::async_trait::async_trait;

use super::{Loaded, Related, RepoError};
use crate::association::sealed::Sealed;
use crate::association::{Arity, BelongsToOf, HasOf, LoadQuery, Loadable, ManyToManyOf, Targets};
use crate::context::Context;
use crate::dome::Dome;
use crate::key::RowKey;
use crate::row::ModelOf;

type Value = Box<dyn Any + Send + Sync>;

/// An association declaration that `contain` accepts. Sealed: cannot be implemented outside
/// cakedome.
pub trait Containable<S: Dome>: Loadable<S> + Related<ModelOf<S>> + Clone + 'static {
    /// The value `related` picks from, made of the targets of one row.
    #[doc(hidden)]
    fn assemble(targets: Vec<Loaded<ModelOf<Self::Target>>>) -> Self::Value;

    #[doc(hidden)]
    fn into_contain(self) -> Arc<dyn ErasedContain<S>> {
        Arc::new(With::<Self, Self::Target>::new(self))
    }
}

impl<S: Dome, T: Dome, K: RowKey> Containable<S> for BelongsToOf<S, T, K> {
    fn assemble(targets: Vec<Loaded<ModelOf<T>>>) -> Self::Value {
        targets.into_iter().next()
    }
}

impl<S: Dome, T: Dome, K: RowKey, C: Arity> Containable<S> for HasOf<S, T, K, C> {
    fn assemble(targets: Vec<Loaded<ModelOf<T>>>) -> Self::Value {
        C::collect(targets)
    }
}

impl<S: Dome, J: Dome, T: Dome, K: RowKey, TK: RowKey> Containable<S>
    for ManyToManyOf<S, J, T, K, TK>
{
    fn assemble(targets: Vec<Loaded<ModelOf<T>>>) -> Self::Value {
        targets
    }
}

/// A contain of `S` with its target erased. `pub` for the hidden methods of `Containable`; the module
/// is private.
#[async_trait]
pub trait ErasedContain<S: Dome>: Send + Sync {
    fn name(&self) -> &'static str;

    /// `Related::declaration`.
    fn declaration(&self) -> TypeId;

    /// `Loadable::declared` of the association and of its children on every level, none of which
    /// may be there twice.
    fn declared(&self, ctx: &Context) -> Result<(), RepoError>;

    /// `Loadable::require_usable` of the association and of its children on every level.
    async fn require_usable(&self, ctx: &Context) -> Result<(), RepoError>;

    /// Returns the boxed `Related::Value` per row, in the order of `rows`.
    async fn values(&self, ctx: &Context, rows: &[ModelOf<S>]) -> Result<Vec<Value>, RepoError>;
}

pub(super) fn contained_twice(name: &str) -> RepoError {
    RepoError::usage(format!("association {name} is contained twice"))
}

pub(super) fn all_declared<D: Dome>(
    ctx: &Context,
    contains: &[Arc<dyn ErasedContain<D>>],
) -> Result<(), RepoError> {
    let mut seen = HashSet::new();
    for c in contains {
        if !seen.insert(c.name()) {
            return Err(contained_twice(c.name()));
        }
        c.declared(ctx)?;
    }
    Ok(())
}

pub(super) async fn require_all_usable<D: Dome>(
    ctx: &Context,
    contains: &[Arc<dyn ErasedContain<D>>],
) -> Result<(), RepoError> {
    for c in contains {
        c.require_usable(ctx).await?;
    }
    Ok(())
}

// Keeps the join rows already on `rows`.
pub(super) async fn load_all<D: Dome>(
    ctx: &Context,
    contains: &[Arc<dyn ErasedContain<D>>],
    rows: Vec<Loaded<ModelOf<D>>>,
) -> Result<Vec<Loaded<ModelOf<D>>>, RepoError> {
    let models: Vec<ModelOf<D>> = rows.iter().map(|l| l.model().clone()).collect();
    let mut columns = Vec::new();
    for c in contains {
        let values = c.values(ctx, &models).await?.into_iter();
        columns.push((c.name(), c.declaration(), values));
    }
    Ok(rows
        .into_iter()
        .map(|mut loaded| {
            for (name, declaration, values) in &mut columns {
                if let Some(v) = values.next() {
                    loaded.attach(name, *declaration, v);
                }
            }
            loaded
        })
        .collect())
}

/// A nested contain, made with `association.with(child)`.
///
/// Read it with the parent's declaration (`related(OrdersDome::ITEMS)`); read children with
/// `related` on the target `Loaded`.
pub struct With<A, T: Dome> {
    pub(super) inner: A,
    pub(super) children: Vec<Arc<dyn ErasedContain<T>>>,
    pub(super) query: LoadQuery<T>,
}

impl<A: Clone, T: Dome> Clone for With<A, T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            children: self.children.clone(),
            query: self.query.clone(),
        }
    }
}

impl<A, T: Dome> With<A, T> {
    pub(super) fn new(inner: A) -> Self {
        Self {
            inner,
            children: Vec::new(),
            query: LoadQuery::new(),
        }
    }

    /// Adds conditions (ANDed) and ordering (appended) for the target, as `load_where` does.
    pub fn query(mut self, f: impl FnOnce(LoadQuery<T>) -> LoadQuery<T>) -> Self {
        self.query = f(self.query);
        self
    }

    /// Adds a child contain.
    pub fn with<B: Containable<T>>(mut self, child: B) -> Self {
        self.children.push(child.into_contain());
        self
    }
}

impl<S: Dome, J: Dome, T: Dome, K: RowKey, TK: RowKey> ManyToManyOf<S, J, T, K, TK> {
    /// Contains an association of the target rows, nested.
    pub fn with<B: Containable<T>>(self, child: B) -> With<Self, T> {
        With::new(self).with(child)
    }

    /// Adds conditions and ordering for the target, as `load_where` does.
    pub fn query(self, f: impl FnOnce(LoadQuery<T>) -> LoadQuery<T>) -> With<Self, T> {
        With::new(self).query(f)
    }
}

impl<S: Dome, T: Dome, K: RowKey, C: Arity> HasOf<S, T, K, C> {
    /// Contains an association of the target rows, nested.
    pub fn with<B: Containable<T>>(self, child: B) -> With<Self, T> {
        With::new(self).with(child)
    }

    /// Adds conditions and ordering for the target, as `load_where` does.
    pub fn query(self, f: impl FnOnce(LoadQuery<T>) -> LoadQuery<T>) -> With<Self, T> {
        With::new(self).query(f)
    }
}

impl<S: Dome, T: Dome, K: RowKey> BelongsToOf<S, T, K> {
    /// Contains an association of the target rows, nested.
    pub fn with<B: Containable<T>>(self, child: B) -> With<Self, T> {
        With::new(self).with(child)
    }

    /// Adds conditions and ordering for the target, as `load_where` does.
    pub fn query(self, f: impl FnOnce(LoadQuery<T>) -> LoadQuery<T>) -> With<Self, T> {
        With::new(self).query(f)
    }
}

impl<A, T: Dome> Sealed for With<A, T> {}

impl<M, A: Related<M>, T: Dome> Related<M> for With<A, T> {
    type Value = A::Value;
    type Ref<'a> = A::Ref<'a>;

    fn name(&self) -> &'static str {
        self.inner.name()
    }

    fn declaration(&self) -> TypeId {
        self.inner.declaration()
    }

    fn pick(value: &Self::Value) -> Self::Ref<'_> {
        A::pick(value)
    }
}

#[async_trait]
impl<S: Dome, T: Dome, A: Loadable<S, Target = T>> Loadable<S> for With<A, T> {
    type Output = A::Output;
    type Target = T;
    type Key = A::Key;

    fn declared(&self, ctx: &Context) -> Result<(), RepoError> {
        if !self.children.is_empty() {
            return Err(RepoError::usage(format!(
                "{}: load does not read nested associations; use contain",
                <S as Dome>::dome_name()
            )));
        }
        self.inner.declared(ctx)
    }

    async fn require_usable(&self, ctx: &Context) -> Result<(), RepoError> {
        self.inner.require_usable(ctx).await
    }

    async fn read(
        &self,
        ctx: &Context,
        rows: &[ModelOf<S>],
        query: LoadQuery<T>,
    ) -> Result<Targets<A::Key, ModelOf<T>>, RepoError> {
        let query = self.query.clone().merge(query);
        self.inner.read(ctx, rows, query).await
    }

    fn output(targets: Targets<A::Key, ModelOf<T>>) -> A::Output {
        A::output(targets)
    }
}

impl<S: Dome, T: Dome, A: Containable<S, Target = T>> Containable<S> for With<A, T> {
    fn assemble(targets: Vec<Loaded<ModelOf<T>>>) -> Self::Value {
        A::assemble(targets)
    }

    fn into_contain(self) -> Arc<dyn ErasedContain<S>> {
        Arc::new(self)
    }
}

#[async_trait]
impl<S: Dome, T: Dome, A: Containable<S, Target = T>> ErasedContain<S> for With<A, T> {
    fn name(&self) -> &'static str {
        self.inner.name()
    }

    fn declaration(&self) -> TypeId {
        self.inner.declaration()
    }

    fn declared(&self, ctx: &Context) -> Result<(), RepoError> {
        self.inner.declared(ctx)?;
        all_declared(ctx, &self.children)
    }

    async fn require_usable(&self, ctx: &Context) -> Result<(), RepoError> {
        self.inner.require_usable(ctx).await?;
        require_all_usable(ctx, &self.children).await
    }

    async fn values(&self, ctx: &Context, rows: &[ModelOf<S>]) -> Result<Vec<Value>, RepoError> {
        let targets = self.inner.read(ctx, rows, self.query.clone()).await?;
        let mut per_row = targets.per_row();
        if !self.children.is_empty() {
            per_row = load_children(ctx, &self.children, per_row).await?;
        }
        Ok(per_row
            .into_iter()
            .map(|targets| Box::new(A::assemble(targets)) as Value)
            .collect())
    }
}

/// Attaches `children` to the targets of all rows at once, so that each is read once.
async fn load_children<T: Dome>(
    ctx: &Context,
    children: &[Arc<dyn ErasedContain<T>>],
    per_row: Vec<Vec<Loaded<ModelOf<T>>>>,
) -> Result<Vec<Vec<Loaded<ModelOf<T>>>>, RepoError> {
    let sizes: Vec<usize> = per_row.iter().map(Vec::len).collect();
    let mut targets: Vec<_> = per_row.into_iter().flatten().collect();
    if !targets.is_empty() {
        targets = load_all(ctx, children, targets).await?;
    }
    let mut targets = targets.into_iter();
    Ok(sizes
        .into_iter()
        .map(|n| targets.by_ref().take(n).collect())
        .collect())
}

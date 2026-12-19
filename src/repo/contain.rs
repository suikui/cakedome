//! `Containable` and the nested contain `With`: load the associations of rows and attach them.

use crate::repo::GuardedRepo;
use std::any::Any;
use std::collections::HashSet;
use std::sync::Arc;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{DbErr, EntityTrait};

use super::{Loaded, Related, RepoError, RepoHandle};
use crate::association::{
    Arity, BelongsToOf, HasOf, LoadQuery, Loadable, ManyToManyOf, ModelOf, handle_of, key_value,
    resolve,
};
use crate::json::json_join_of;
use crate::key::RowKey;

/// Maximum depth of a contain path (`items.product` is 2).
pub const MAX_CONTAIN_DEPTH: usize = 3;
/// Maximum number of contain paths.
pub const MAX_CONTAIN_PATHS: usize = 20;

type Value = Box<dyn Any + Send + Sync>;

/// An association declaration that `contain` accepts.
///
/// Values are built in the order `fetch`, `fetch_loaded`, `assemble`. A nested contain (`With`)
/// hands the target rows of all parents to its children between `fetch_loaded` and `assemble`.
#[async_trait]
pub trait Containable<R: GuardedRepo>: Loadable<R> + Related<ModelOf<R>> + Clone + 'static {
    /// Returns the target Models per row, in the order of `rows` (belongsTo has zero or one).
    async fn fetch(
        self,
        handle: &RepoHandle<'_, R>,
        rows: &[ModelOf<R>],
        query: LoadQuery<Self::Target>,
    ) -> Result<Vec<Vec<ModelOf<Self::Target>>>, RepoError>;

    /// Returns the target `Loaded` per row. The default wraps the `fetch` Models; many-to-many
    /// overrides it to attach the join row (`Loaded::join_data`).
    async fn fetch_loaded(
        self,
        handle: &RepoHandle<'_, R>,
        rows: &[ModelOf<R>],
        query: LoadQuery<Self::Target>,
    ) -> Result<Vec<Vec<Loaded<ModelOf<Self::Target>>>>, RepoError> {
        Ok(self
            .fetch(handle, rows, query)
            .await?
            .into_iter()
            .map(wrap)
            .collect())
    }

    /// Boxes the target `Loaded` rows as `Related::Value` per row.
    ///
    /// The shape follows `Association::cardinality()`: `Option<Loaded<T>>` for `One`,
    /// `Vec<Loaded<T>>` for `Many`. A mismatch is a `Db` error.
    fn assemble(rows: Vec<Vec<Loaded<ModelOf<Self::Target>>>>) -> Vec<Value>;

    /// Checks for duplicate child names before any read.
    fn validate(&self) -> Result<(), RepoError> {
        Ok(())
    }

    /// Returns the boxed `Related::Value` per row, in the order of `rows`.
    async fn values(
        self,
        handle: &RepoHandle<'_, R>,
        rows: &[ModelOf<R>],
    ) -> Result<Vec<Value>, RepoError> {
        let targets = self.fetch_loaded(handle, rows, LoadQuery::new()).await?;
        Ok(Self::assemble(targets))
    }
}

fn wrap<M>(models: Vec<M>) -> Vec<Loaded<M>> {
    models.into_iter().map(Loaded::new).collect()
}

fn boxed<V: Send + Sync + 'static>(v: V) -> Value {
    Box::new(v)
}

fn assemble_many<M: Send + Sync + 'static>(rows: Vec<Vec<Loaded<M>>>) -> Vec<Value> {
    rows.into_iter().map(boxed).collect()
}

#[async_trait]
impl<S: GuardedRepo, T: GuardedRepo, K: RowKey> Containable<S> for BelongsToOf<S, T, K>
where
    <S::Entity as EntityTrait>::Column: Send + Sync,
{
    async fn fetch(
        self,
        handle: &RepoHandle<'_, S>,
        rows: &[ModelOf<S>],
        query: LoadQuery<T>,
    ) -> Result<Vec<Vec<ModelOf<T>>>, RepoError> {
        let column = resolve::<S, Self>(handle.context(), self.name())?.foreign_key();
        let keys: Vec<Option<K>> = rows.iter().map(|r| key_value(r, column)).collect();
        let found = self.load(handle, rows, query).await?;
        Ok(keys
            .into_iter()
            .map(|key| {
                key.and_then(|k| found.get(&k))
                    .cloned()
                    .into_iter()
                    .collect()
            })
            .collect())
    }

    fn assemble(rows: Vec<Vec<Loaded<ModelOf<T>>>>) -> Vec<Value> {
        rows.into_iter()
            .map(|r| boxed(r.into_iter().next()))
            .collect()
    }
}

#[async_trait]
impl<S: GuardedRepo, T: GuardedRepo, K: RowKey, C: Arity> Containable<S> for HasOf<S, T, K, C>
where
    <T::Entity as EntityTrait>::Column: Send + Sync,
{
    async fn fetch(
        self,
        handle: &RepoHandle<'_, S>,
        rows: &[ModelOf<S>],
        query: LoadQuery<T>,
    ) -> Result<Vec<Vec<ModelOf<T>>>, RepoError> {
        let column = resolve::<S, Self>(handle.context(), self.name())?.binding_column();
        let keys: Vec<Option<K>> = rows.iter().map(|r| key_value(r, column)).collect();
        let found = self.load(handle, rows, query).await?;
        Ok(keys
            .into_iter()
            .map(|key| key.map(|k| C::rows_of(&found, &k)).unwrap_or_default())
            .collect())
    }

    fn assemble(rows: Vec<Vec<Loaded<ModelOf<T>>>>) -> Vec<Value> {
        rows.into_iter().map(|r| boxed(C::collect(r))).collect()
    }
}

#[async_trait]
impl<S: GuardedRepo, J: GuardedRepo, T: GuardedRepo, K: RowKey, TK: RowKey> Containable<S>
    for ManyToManyOf<S, J, T, K, TK>
where
    <J::Entity as EntityTrait>::Column: Send + Sync,
{
    async fn fetch(
        self,
        handle: &RepoHandle<'_, S>,
        rows: &[ModelOf<S>],
        query: LoadQuery<T>,
    ) -> Result<Vec<Vec<ModelOf<T>>>, RepoError> {
        let column = resolve::<S, Self>(handle.context(), self.name())?.binding_column();
        let keys: Vec<Option<K>> = rows.iter().map(|r| key_value(r, column)).collect();
        let found = self.load(handle, rows, query).await?;
        Ok(keys
            .into_iter()
            .map(|key| key.and_then(|k| found.get(&k)).cloned().unwrap_or_default())
            .collect())
    }

    async fn fetch_loaded(
        self,
        handle: &RepoHandle<'_, S>,
        rows: &[ModelOf<S>],
        query: LoadQuery<T>,
    ) -> Result<Vec<Vec<Loaded<ModelOf<T>>>>, RepoError> {
        let column = resolve::<S, Self>(handle.context(), self.name())?.binding_column();
        let keys: Vec<Option<K>> = rows.iter().map(|r| key_value(r, column)).collect();
        let found = self.load_linked(handle, rows, query).await?;
        Ok(keys
            .into_iter()
            .map(|key| {
                key.and_then(|k| found.get(&k))
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(target, link)| {
                        Loaded::new(target).with_join(Box::new(link), json_join_of::<J>)
                    })
                    .collect()
            })
            .collect())
    }

    fn assemble(rows: Vec<Vec<Loaded<ModelOf<T>>>>) -> Vec<Value> {
        assemble_many(rows)
    }
}

#[async_trait]
pub(crate) trait ErasedContain<R: GuardedRepo>: Send + Sync {
    fn name(&self) -> &'static str;

    fn validate(&self) -> Result<(), RepoError>;

    async fn values(
        &self,
        handle: &RepoHandle<'_, R>,
        rows: &[ModelOf<R>],
    ) -> Result<Vec<Value>, RepoError>;
}

pub(crate) struct Slot<A>(pub(super) A);

#[async_trait]
impl<R: GuardedRepo, A: Containable<R>> ErasedContain<R> for Slot<A> {
    fn name(&self) -> &'static str {
        Related::<ModelOf<R>>::name(&self.0)
    }

    fn validate(&self) -> Result<(), RepoError> {
        Containable::<R>::validate(&self.0)
    }

    async fn values(
        &self,
        handle: &RepoHandle<'_, R>,
        rows: &[ModelOf<R>],
    ) -> Result<Vec<Value>, RepoError> {
        Containable::values(self.0.clone(), handle, rows).await
    }
}

pub(super) fn validate_all<R: GuardedRepo>(
    contains: &[Arc<dyn ErasedContain<R>>],
) -> Result<(), RepoError> {
    let mut seen = HashSet::new();
    for c in contains {
        if !seen.insert(c.name()) {
            return Err(RepoError::Db(DbErr::Custom(format!(
                "association {} is contained twice",
                c.name()
            ))));
        }
        c.validate()?;
    }
    Ok(())
}

// Keeps the join rows already on `rows`.
pub(super) async fn load_all<R: GuardedRepo>(
    handle: &RepoHandle<'_, R>,
    contains: &[Arc<dyn ErasedContain<R>>],
    rows: Vec<Loaded<ModelOf<R>>>,
) -> Result<Vec<Loaded<ModelOf<R>>>, RepoError> {
    let models: Vec<ModelOf<R>> = rows.iter().map(|l| l.model().clone()).collect();
    let mut columns = Vec::new();
    for c in contains {
        columns.push((c.name(), c.values(handle, &models).await?.into_iter()));
    }
    Ok(rows
        .into_iter()
        .map(|mut loaded| {
            for (name, values) in &mut columns {
                if let Some(v) = values.next() {
                    loaded.attach(name, v);
                }
            }
            loaded
        })
        .collect())
}

/// A nested contain, made with `association.with(child)`.
///
/// Read it with the parent's declaration (`related(OrdersRepo::ITEMS)`); read children with
/// `related` on the target `Loaded`.
pub struct With<A, T: GuardedRepo> {
    pub(super) inner: A,
    pub(super) children: Vec<Arc<dyn ErasedContain<T>>>,
    pub(super) query: LoadQuery<T>,
}

impl<A: Clone, T: GuardedRepo> Clone for With<A, T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            children: self.children.clone(),
            query: self.query.clone(),
        }
    }
}

impl<A, T: GuardedRepo> With<A, T> {
    /// Adds conditions (ANDed) and ordering (appended) for the target, as `load_where` does.
    pub fn query(mut self, f: impl FnOnce(LoadQuery<T>) -> LoadQuery<T>) -> Self {
        self.query = f(self.query);
        self
    }

    /// Adds a child contain.
    pub fn with<B: Containable<T>>(mut self, child: B) -> Self {
        self.children.push(Arc::new(Slot(child)));
        self
    }
}

impl<S: GuardedRepo, J: GuardedRepo, T: GuardedRepo, K: RowKey, TK: RowKey>
    ManyToManyOf<S, J, T, K, TK>
{
    /// Contains an association of the target rows, nested.
    pub fn with<B: Containable<T>>(self, child: B) -> With<Self, T> {
        With {
            inner: self,
            children: Vec::new(),
            query: LoadQuery::new(),
        }
        .with(child)
    }

    /// Adds conditions and ordering for the target, as `load_where` does.
    pub fn query(self, f: impl FnOnce(LoadQuery<T>) -> LoadQuery<T>) -> With<Self, T> {
        With {
            inner: self,
            children: Vec::new(),
            query: f(LoadQuery::new()),
        }
    }
}

impl<S: GuardedRepo, T: GuardedRepo, K: RowKey, C: Arity> HasOf<S, T, K, C> {
    /// Contains an association of the target rows, nested.
    pub fn with<B: Containable<T>>(self, child: B) -> With<Self, T> {
        With {
            inner: self,
            children: Vec::new(),
            query: LoadQuery::new(),
        }
        .with(child)
    }

    /// Adds conditions and ordering for the target, as `load_where` does.
    pub fn query(self, f: impl FnOnce(LoadQuery<T>) -> LoadQuery<T>) -> With<Self, T> {
        With {
            inner: self,
            children: Vec::new(),
            query: f(LoadQuery::new()),
        }
    }
}

impl<S: GuardedRepo, T: GuardedRepo, K: RowKey> BelongsToOf<S, T, K> {
    /// Contains an association of the target rows, nested.
    pub fn with<B: Containable<T>>(self, child: B) -> With<Self, T> {
        With {
            inner: self,
            children: Vec::new(),
            query: LoadQuery::new(),
        }
        .with(child)
    }

    /// Adds conditions and ordering for the target, as `load_where` does.
    pub fn query(self, f: impl FnOnce(LoadQuery<T>) -> LoadQuery<T>) -> With<Self, T> {
        With {
            inner: self,
            children: Vec::new(),
            query: f(LoadQuery::new()),
        }
    }
}

impl<M, A: Related<M>, T: GuardedRepo> Related<M> for With<A, T> {
    type Value = A::Value;
    type Ref<'a> = A::Ref<'a>;

    fn name(&self) -> &'static str {
        self.inner.name()
    }

    fn pick(value: &Self::Value) -> Self::Ref<'_> {
        A::pick(value)
    }
}

#[async_trait]
impl<S: GuardedRepo, T: GuardedRepo, A: Loadable<S, Target = T>> Loadable<S> for With<A, T>
where
    <T::Entity as EntityTrait>::Column: Send + Sync,
{
    type Output = A::Output;
    type Target = T;

    async fn load(
        self,
        handle: &RepoHandle<'_, S>,
        rows: &[ModelOf<S>],
        query: LoadQuery<T>,
    ) -> Result<Self::Output, RepoError> {
        // `load` returns only target Models, so `.with()` children are not read; use `contain`.
        self.inner.load(handle, rows, self.query.merge(query)).await
    }
}

#[async_trait]
impl<S: GuardedRepo, T: GuardedRepo, A> Containable<S> for With<A, T>
where
    A: Containable<S> + Loadable<S, Target = T>,
    <T::Entity as EntityTrait>::Column: Send + Sync,
{
    async fn fetch(
        self,
        handle: &RepoHandle<'_, S>,
        rows: &[ModelOf<S>],
        query: LoadQuery<T>,
    ) -> Result<Vec<Vec<ModelOf<T>>>, RepoError> {
        self.inner
            .fetch(handle, rows, self.query.merge(query))
            .await
    }

    async fn fetch_loaded(
        self,
        handle: &RepoHandle<'_, S>,
        rows: &[ModelOf<S>],
        query: LoadQuery<T>,
    ) -> Result<Vec<Vec<Loaded<ModelOf<T>>>>, RepoError> {
        self.inner
            .fetch_loaded(handle, rows, self.query.merge(query))
            .await
    }

    fn assemble(rows: Vec<Vec<Loaded<ModelOf<T>>>>) -> Vec<Value> {
        A::assemble(rows)
    }

    fn validate(&self) -> Result<(), RepoError> {
        self.inner.validate()?;
        validate_all(&self.children)
    }

    async fn values(
        self,
        handle: &RepoHandle<'_, S>,
        rows: &[ModelOf<S>],
    ) -> Result<Vec<Value>, RepoError> {
        let per_row = self.inner.fetch_loaded(handle, rows, self.query).await?;
        let sizes: Vec<usize> = per_row.iter().map(Vec::len).collect();
        let models: Vec<Loaded<ModelOf<T>>> = per_row.into_iter().flatten().collect();
        let flat = if models.is_empty() {
            Vec::new()
        } else {
            let child_handle = handle_of::<T>(handle.context(), handle.is_unchecked());
            load_all(&child_handle, &self.children, models).await?
        };
        let mut flat = flat.into_iter();
        let grouped = sizes
            .into_iter()
            .map(|n| flat.by_ref().take(n).collect())
            .collect();
        Ok(A::assemble(grouped))
    }
}

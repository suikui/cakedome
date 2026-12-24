//! `Loaded`, a row with its contained associations, and `Related` for typed access to them.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::ops::Deref;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value as Json;

use super::RepoError;
use crate::association::sealed::Sealed;
use crate::association::{Arity, BelongsToOf, HasManyOf, HasOf, ManyToManyOf};
use crate::context::Context;
use crate::dome::Dome;
use crate::json::json_join_of;
use crate::key::RowKey;
use crate::row::ModelOf;

type Value = Box<dyn Any + Send + Sync>;

/// The name and the declaration type of an association given to `with_count` or `with_exists`.
pub(crate) type AggregateKey = (&'static str, TypeId);

type JoinJson =
    for<'a> fn(
        &'a Context,
        &'a [&'a (dyn Any + Send + Sync)],
    ) -> Pin<Box<dyn Future<Output = Result<Vec<Json>, RepoError>> + Send + 'a>>;

/// The join table row a many-to-many target was read through: a Model of the join Dome, type erased,
/// and the function that turns such rows into JSON.
#[derive(Clone)]
pub struct JoinRow {
    row: Arc<dyn Any + Send + Sync>,
    json: JoinJson,
}

impl JoinRow {
    pub(crate) fn of<J: Dome>(model: ModelOf<J>) -> Self {
        Self {
            row: Arc::new(model),
            json: json_join_of::<J>,
        }
    }

    pub(crate) fn row(&self) -> &(dyn Any + Send + Sync) {
        &*self.row
    }

    pub(crate) fn json(&self) -> JoinJson {
        self.json
    }
}

/// A row with the associations read by `contain`. Derefs to the Model.
pub struct Loaded<M> {
    model: M,
    /// By name, with the declaration type.
    related: HashMap<&'static str, (TypeId, Value)>,
    join: Option<JoinRow>,
    counts: HashMap<AggregateKey, u64>,
    exists: HashMap<AggregateKey, bool>,
}

impl<M> Loaded<M> {
    pub(crate) fn new(model: M) -> Self {
        Self {
            model,
            related: HashMap::new(),
            join: None,
            counts: HashMap::new(),
            exists: HashMap::new(),
        }
    }

    pub(crate) fn with_join(mut self, join: Option<JoinRow>) -> Self {
        self.join = join;
        self
    }

    pub(crate) fn join(&self) -> Option<&JoinRow> {
        self.join.as_ref()
    }

    pub(crate) fn attach(&mut self, name: &'static str, declaration: TypeId, value: Value) {
        self.related.insert(name, (declaration, value));
    }

    pub(crate) fn related_raw(&self, name: &str) -> Option<&(dyn Any + Send + Sync)> {
        self.related.get(name).map(|(_, value)| &**value)
    }

    pub(crate) fn set_count(&mut self, key: AggregateKey, count: u64) {
        self.counts.insert(key, count);
    }

    pub(crate) fn set_exists(&mut self, key: AggregateKey, exists: bool) {
        self.exists.insert(key, exists);
    }

    /// Returns the Model.
    pub fn model(&self) -> &M {
        &self.model
    }

    /// Consumes the `Loaded` and returns the Model.
    pub fn into_model(self) -> M {
        self.model
    }

    /// Returns the join-table row of the link through which this target row was read.
    ///
    /// Returns `None` for a row not read through a many-to-many contain. `_association` only fixes
    /// `J`.
    pub fn join_data<S, J, T, K, TK>(
        &self,
        _association: ManyToManyOf<S, J, T, K, TK>,
    ) -> Option<&ModelOf<J>>
    where
        S: Dome,
        J: Dome,
        T: Dome,
        K: RowKey,
        TK: RowKey,
        M: Is<ModelOf<T>>,
    {
        self.join.as_ref()?.row().downcast_ref::<ModelOf<J>>()
    }

    /// Returns the contained association, or `NotLoaded` if `contain` was not given a declaration
    /// of the same name and type.
    pub fn related<A: Related<M>>(&self, association: A) -> Result<A::Ref<'_>, NotLoaded> {
        let name = association.name();
        self.related
            .get(name)
            .filter(|(declaration, _)| *declaration == association.declaration())
            .and_then(|(_, value)| value.downcast_ref::<A::Value>())
            .map(A::pick)
            .ok_or(NotLoaded { name })
    }

    /// Returns the number of rows of `association` read by `with_count`, or `NotLoaded` if
    /// `with_count` was not given for a declaration of the same name and type.
    pub fn count<S, T, K>(&self, association: HasManyOf<S, T, K>) -> Result<u64, NotLoaded>
    where
        S: Dome,
        T: Dome,
        K: RowKey,
        HasManyOf<S, T, K>: Related<M>,
    {
        let name = association.name();
        let key = (name, TypeId::of::<HasManyOf<S, T, K>>());
        self.counts.get(&key).copied().ok_or(NotLoaded { name })
    }

    /// Returns whether a row of `association` exists, as read by `with_exists`, or `NotLoaded` if
    /// `with_exists` was not given for a declaration of the same name and type (`with_count`
    /// alone does not load it).
    pub fn exists<S, T, K, C: Arity>(
        &self,
        association: HasOf<S, T, K, C>,
    ) -> Result<bool, NotLoaded>
    where
        S: Dome,
        T: Dome,
        K: RowKey,
        HasOf<S, T, K, C>: Related<M>,
    {
        let name = association.name();
        let key = (name, TypeId::of::<HasOf<S, T, K, C>>());
        self.exists.get(&key).copied().ok_or(NotLoaded { name })
    }
}

impl<M> From<M> for Loaded<M> {
    fn from(model: M) -> Self {
        Self::new(model)
    }
}

impl<M> Deref for Loaded<M> {
    type Target = M;

    fn deref(&self) -> &M {
        &self.model
    }
}

impl<M: fmt::Debug> fmt::Debug for Loaded<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut names: Vec<&&str> = self.related.keys().collect();
        names.sort();
        f.debug_struct("Loaded")
            .field("model", &self.model)
            .field("related", &names)
            .finish()
    }
}

/// Marker for type equality; limits `join_data` to rows of the target `T`.
pub trait Is<X> {}

impl<X> Is<X> for X {}

/// Error from `related` for an association that was not contained, and from `count` or `exists`
/// for one not given to `with_count` or `with_exists`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotLoaded {
    /// The association name.
    pub name: &'static str,
}

impl fmt::Display for NotLoaded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "association {} was not loaded (not contained)",
            self.name
        )
    }
}

impl std::error::Error for NotLoaded {}

impl From<NotLoaded> for RepoError {
    fn from(e: NotLoaded) -> Self {
        RepoError::usage(e.to_string())
    }
}

/// Maps an association declaration to the type stored in `Loaded` and the type `related` returns.
/// Sealed: cannot be implemented outside cakedome.
pub trait Related<M>: Sealed {
    type Value: Send + Sync + 'static;
    type Ref<'a>;

    fn name(&self) -> &'static str;

    /// The type of the declaration itself, without `With`.
    #[doc(hidden)]
    fn declaration(&self) -> TypeId;

    /// Converts the stored value to the type `related` returns.
    fn pick(value: &Self::Value) -> Self::Ref<'_>;
}

impl<S: Dome, T: Dome, K: RowKey> Related<ModelOf<S>> for BelongsToOf<S, T, K> {
    type Value = Option<Loaded<ModelOf<T>>>;
    type Ref<'a> = Option<&'a Loaded<ModelOf<T>>>;

    fn name(&self) -> &'static str {
        BelongsToOf::name(self)
    }

    fn declaration(&self) -> TypeId {
        TypeId::of::<Self>()
    }

    fn pick(value: &Self::Value) -> Self::Ref<'_> {
        value.as_ref()
    }
}

impl<S: Dome, T: Dome, K: RowKey, C: Arity> Related<ModelOf<S>> for HasOf<S, T, K, C> {
    type Value = C::Value<Loaded<ModelOf<T>>>;
    type Ref<'a> = C::Ref<'a, Loaded<ModelOf<T>>>;

    fn name(&self) -> &'static str {
        HasOf::name(self)
    }

    fn declaration(&self) -> TypeId {
        TypeId::of::<Self>()
    }

    fn pick(value: &Self::Value) -> Self::Ref<'_> {
        C::pick(value)
    }
}

impl<S: Dome, J: Dome, T: Dome, K: RowKey, TK: RowKey> Related<ModelOf<S>>
    for ManyToManyOf<S, J, T, K, TK>
{
    type Value = Vec<Loaded<ModelOf<T>>>;
    type Ref<'a> = &'a [Loaded<ModelOf<T>>];

    fn name(&self) -> &'static str {
        ManyToManyOf::name(self)
    }

    fn declaration(&self) -> TypeId {
        TypeId::of::<Self>()
    }

    fn pick(value: &Self::Value) -> Self::Ref<'_> {
        value
    }
}

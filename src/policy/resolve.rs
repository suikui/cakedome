//! Reuses the results of the permission methods of `Dome` within one `Context`.
//!
//! Every call of `Dome::can`, `row_access` and `column_access` in cakedome goes through these
//! functions. The key is the Dome type, the method and its argument. The cache lives in `Context`.
//! A transaction reads through to the cache of the Context it was begun from, and hands over its own
//! answers when it commits. No lock is held across a call, and `Err` is not cached.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use sea_orm::Condition;

use super::{Action, ColumnAccess};
use crate::context::Context;
use crate::dome::Dome;
use crate::repo::RepoError;

#[derive(Clone, PartialEq, Eq, Hash)]
enum What {
    Can(Action),
    RowAccess(Action),
    ColumnAccess,
}

impl fmt::Display for What {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            What::Can(action) => write!(f, "can({})", action.as_str()),
            What::RowAccess(action) => write!(f, "row_access({})", action.as_str()),
            What::ColumnAccess => f.write_str("column_access"),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    dome: TypeId,
    what: What,
}

type Answers = HashMap<CacheKey, Arc<dyn Any + Send + Sync>>;

#[derive(Default)]
pub(crate) struct PolicyCache {
    answers: Mutex<Answers>,
    outer: Option<Arc<PolicyCache>>,
}

impl PolicyCache {
    /// The cache of a transaction. Its answers may come from rows that are rolled back, so `outer` gets
    /// them only from `commit`.
    pub(crate) fn inside(outer: &Arc<Self>) -> Self {
        Self {
            answers: Mutex::default(),
            outer: Some(Arc::clone(outer)),
        }
    }

    /// Hands the answers over to `outer`. An answer it already has stays.
    pub(crate) fn commit(&self) {
        let Some(outer) = &self.outer else {
            return;
        };
        let answers = std::mem::take(&mut *self.answers());
        let mut known = outer.answers();
        for (key, value) in answers {
            known.entry(key).or_insert(value);
        }
    }

    fn answers(&self) -> MutexGuard<'_, Answers> {
        // A poisoned lock still holds usable data.
        self.answers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn get<T: Clone + 'static>(&self, key: &CacheKey) -> Option<T> {
        let own = self.answers().get(key).cloned();
        match own {
            Some(value) => value.downcast_ref::<T>().cloned(),
            None => self.outer.as_ref()?.get(key),
        }
    }

    fn put<T: Send + Sync + 'static>(&self, key: CacheKey, value: T) {
        self.answers().insert(key, Arc::new(value));
    }
}

/// How many times one question may be open at once. The first repeat is not refused, because it may
/// end: a method can read its Dome with another Context, for which it answers at once.
const MAX_NESTED: usize = 4;

tokio::task_local! {
    // The questions being answered. Not stored on Context, so concurrent reads on one Context are
    // not mistaken for a loop, and a transaction does not hide one.
    static ASKING: Vec<CacheKey>;
}

async fn cached<D, T, F>(ctx: &Context, what: What, compute: F) -> Result<T, RepoError>
where
    D: Dome,
    T: Clone + Send + Sync + 'static,
    F: Future<Output = Result<T, RepoError>>,
{
    let key = CacheKey {
        dome: TypeId::of::<D>(),
        what,
    };
    if let Some(hit) = ctx.policy_cache().get::<T>(&key) {
        return Ok(hit);
    }
    let mut asking = ASKING.try_with(|v| v.clone()).unwrap_or_default();
    if asking.iter().filter(|asked| **asked == key).count() >= MAX_NESTED {
        return Err(RepoError::usage(format!(
            "{}: {} was asked again and again while it was being answered, because it reads its own Dome through ctx.repo, directly or through another Dome. Read the rows it needs beforehand and pass them with Context::with_extension, or read them with ctx.conn()",
            D::dome_name(),
            key.what
        )));
    }
    asking.push(key.clone());
    let value = ASKING.scope(asking, compute).await?;
    ctx.policy_cache().put(key, value.clone());
    Ok(value)
}

pub(crate) async fn can<D: Dome>(
    ctx: &Context,
    dome: &D,
    action: Action,
) -> Result<bool, RepoError> {
    cached::<D, _, _>(ctx, What::Can(action), dome.can(ctx, action)).await
}

pub(crate) async fn row_access<D: Dome>(
    ctx: &Context,
    dome: &D,
    action: Action,
) -> Result<Condition, RepoError> {
    cached::<D, _, _>(ctx, What::RowAccess(action), dome.row_access(ctx, action)).await
}

pub(crate) async fn column_access<D: Dome>(
    ctx: &Context,
    dome: &D,
) -> Result<Arc<ColumnAccess<D::Entity>>, RepoError> {
    cached::<D, _, _>(ctx, What::ColumnAccess, async {
        Ok(Arc::new(dome.column_access(ctx).await?))
    })
    .await
}

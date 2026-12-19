//! Reuses the results of the permission methods of `Dome` within one `Context`.
//!
//! Every call of `Dome::can`, `row_access` and `column_access` in cakedome goes through these
//! functions. The key is the Dome type, the method and its argument. The cache lives in `Context`
//! and is shared with transactions begun from it. No lock is held across a call, and `Err` is not
//! cached.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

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

#[derive(Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    dome: TypeId,
    what: What,
}

#[derive(Default)]
pub(crate) struct PolicyCache {
    map: Mutex<HashMap<CacheKey, Arc<dyn Any + Send + Sync>>>,
}

impl PolicyCache {
    fn get<T: Clone + 'static>(&self, key: &CacheKey) -> Option<T> {
        // A poisoned lock still holds usable data.
        let map = self
            .map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.get(key).and_then(|v| v.downcast_ref::<T>()).cloned()
    }

    fn put<T: Send + Sync + 'static>(&self, key: CacheKey, value: T) {
        self.map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key, Arc::new(value));
    }
}

async fn cached<D, T, F>(ctx: &Context, what: What, compute: F) -> Result<T, RepoError>
where
    D: 'static,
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
    let value = compute.await?;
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

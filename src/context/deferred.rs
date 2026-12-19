//! After-commit hooks: run right after the save on a pool, or held until the outermost commit.

use std::sync::{Arc, Mutex};

use sea_orm::EntityTrait;
use sea_orm::prelude::async_trait::async_trait;

use super::Context;
use crate::marshal::WriteMode;
use crate::repo::{Repo, RepoError};

#[async_trait]
pub(super) trait Deferred: Send {
    async fn run(self: Box<Self>, ctx: &Context) -> Result<(), RepoError>;
}

struct SaveCommit<R: Repo> {
    repo: Arc<R>,
    model: <R::Entity as EntityTrait>::Model,
    mode: WriteMode,
}

#[async_trait]
impl<R: Repo> Deferred for SaveCommit<R> {
    async fn run(self: Box<Self>, ctx: &Context) -> Result<(), RepoError> {
        self.repo
            .after_save_commit(ctx, &self.model, self.mode)
            .await
    }
}

struct DeleteCommit<R: Repo> {
    repo: Arc<R>,
    model: <R::Entity as EntityTrait>::Model,
}

#[async_trait]
impl<R: Repo> Deferred for DeleteCommit<R> {
    async fn run(self: Box<Self>, ctx: &Context) -> Result<(), RepoError> {
        self.repo.after_delete_commit(ctx, &self.model).await
    }
}

pub(super) type Pending = Arc<Mutex<Vec<Box<dyn Deferred>>>>;

impl Context {
    /// Runs the after-commit hook now outside a transaction, or holds it until commit inside one.
    pub(crate) async fn after_save_commit<R: Repo>(
        &self,
        repo: Arc<R>,
        model: &<R::Entity as EntityTrait>::Model,
        mode: WriteMode,
    ) {
        self.defer(Box::new(SaveCommit {
            repo,
            model: model.clone(),
            mode,
        }))
        .await;
    }

    pub(crate) async fn after_delete_commit<R: Repo>(
        &self,
        repo: Arc<R>,
        model: &<R::Entity as EntityTrait>::Model,
    ) {
        self.defer(Box::new(DeleteCommit {
            repo,
            model: model.clone(),
        }))
        .await;
    }

    async fn defer(&self, hook: Box<dyn Deferred>) {
        // A poisoned lock still holds usable data; do not panic here.
        match &self.pending {
            Some(pending) => pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(hook),
            None => run_hooks(self, vec![hook]).await,
        }
    }
}

/// Runs the hooks in order. An `Err` is logged, not returned, and the rest still run (the save is
/// committed).
pub(super) async fn run_hooks(ctx: &Context, hooks: Vec<Box<dyn Deferred>>) {
    for hook in hooks {
        if let Err(error) = hook.run(ctx).await {
            tracing::error!(%error, "after-commit hook failed");
        }
    }
}

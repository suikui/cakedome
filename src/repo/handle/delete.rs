//! Deleting and purging a row with its dependents.

use sea_orm::{ActiveModelTrait, DbErr, IntoActiveModel, ModelTrait, QueryFilter, Value};

use super::RepoHandle;
use crate::association::row_id_of_value;
use crate::clock;
use crate::context::Context;
use crate::key::{Key, RowKey};
use crate::meta::{Lifecycle, active_column, column_named};
use crate::observer::ChangeKind;
use crate::policy::Action;
use crate::repo::guard::{authorize, scoped_condition};
use crate::repo::{GuardedRepo, RepoEntity, RepoError};

impl<'c, R, E> RepoHandle<'c, R>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
{
    pub(super) async fn remove(&self, id: Key<R>, purge: bool) -> Result<(), RepoError> {
        let has_dependent = self
            .ctx
            .registry()
            .relations_of::<E>()
            .unwrap_or_default()
            .iter()
            .any(|a| a.dependent());
        if !has_dependent {
            return self.delete_inner(self.ctx, id, purge).await;
        }
        let tx = self.ctx.begin().await?;
        let result = self.delete_inner(&tx, id, purge).await;
        tx.finish(result).await
    }

    async fn delete_inner(&self, ctx: &Context, id: Key<R>, purge: bool) -> Result<(), RepoError> {
        let spec = ctx.registry().spec_of::<E>();
        if !purge && spec.lifecycle == Lifecycle::Activatable {
            return Err(RepoError::NotDeletable);
        }
        // An explicit purge deletes physically and does not need the flag.
        let active = if purge {
            None
        } else {
            active_column::<E>(&spec)?
        };
        let guard = authorize::<R>(ctx, Action::Delete, self.unchecked).await?;
        let condition = scoped_condition::<E>(ctx, &guard, Action::Delete, !purge).await?;
        let found = self
            .before_find_condition(ctx, &guard.repo, Action::Delete)
            .await?;
        let model = E::find_by_id(id.clone())
            .filter(condition)
            .filter(found)
            .one(&ctx.conn())
            .await?
            .ok_or(RepoError::NotFound)?;
        if !guard.can_delete(ctx, &model).await? {
            return Err(RepoError::Forbidden);
        }
        guard.repo.before_delete(ctx, &model).await?;
        self.delete_dependents(ctx, &id, &model, purge).await?;
        match (spec.lifecycle, active) {
            (Lifecycle::SoftDelete, Some(is_active)) => {
                let mut am = model.clone().into_active_model();
                am.try_set(is_active, Value::from(false))?;
                if let Some(modified) = spec.modified_column.and_then(column_named::<E>) {
                    am.try_set(modified, Value::from(clock::now()))?;
                }
                am.update(&ctx.conn()).await?;
            }
            _ => {
                E::delete_by_id(id.clone()).exec(&ctx.conn()).await?;
            }
        }
        guard.repo.after_delete(ctx, &model).await?;
        self.notify(ctx, ChangeKind::Delete, id, Some(&model), None)
            .await?;
        ctx.after_delete_commit(guard.repo.clone(), &model).await;
        Ok(())
    }

    // A `bindingKey` association is looked up by the deleted row's value of that column; null does
    // nothing.
    async fn delete_dependents(
        &self,
        ctx: &Context,
        id: &Key<R>,
        model: &E::Model,
        purge: bool,
    ) -> Result<(), RepoError> {
        for relation in ctx.registry().relations_of::<E>().unwrap_or_default() {
            if !relation.dependent() {
                continue;
            }
            let parent = match relation.binding_key() {
                Some(binding) => {
                    let column = column_named::<E>(binding)
                        .ok_or_else(|| DbErr::Custom(format!("column {binding} does not exist")))?;
                    match row_id_of_value(model.get(column)) {
                        Some(value) => value,
                        None => continue,
                    }
                }
                None => id.clone().into_row_id(),
            };
            relation
                .delete_dependents(ctx, &parent, self.unchecked, purge)
                .await?;
        }
        Ok(())
    }
}

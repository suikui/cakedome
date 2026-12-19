//! Authorize and lock the parent before any explicit cleanup. Check references last.

use sea_orm::{
    ActiveModelTrait, DbErr, IdenStatic, IntoActiveModel, ModelTrait, QueryFilter, QuerySelect,
    Value,
};

use super::RepoHandle;
use crate::association::{AssociationType, row_id_of_value};
use crate::clock;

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
    // `delete` or `purge` for callers that already hold a transaction, so no savepoint is added.
    pub(crate) async fn remove_without_transaction(
        &self,
        id: Key<R>,
        purge: bool,
    ) -> Result<(), RepoError> {
        let parent = self.lock_for_delete(id, purge).await?;
        self.finish_delete(parent, purge).await
    }

    pub(in crate::repo) async fn lock_for_delete(
        &self,
        id: Key<R>,
        purge: bool,
    ) -> Result<E::Model, RepoError> {
        let ctx = self.ctx;
        let spec = ctx.registry().spec_of::<E>();
        if !purge && spec.lifecycle == Lifecycle::Activatable {
            return Err(RepoError::NotDeletable);
        }
        let guard = authorize::<R>(ctx, Action::Delete, self.unchecked).await?;
        let condition = scoped_condition::<E>(ctx, &guard, Action::Delete, !purge).await?;
        let found = self
            .before_find_condition(ctx, &guard.repo, Action::Delete)
            .await?;
        // Locked before the rows the associations manage are read, so that an edit adding a
        // child to this row commits first and its child is seen.
        let model = E::find_by_id(id.clone())
            .filter(condition)
            .filter(found)
            .lock_exclusive()
            .one(ctx.repo_conn().await?.db())
            .await?
            .ok_or(RepoError::NotFound)?;
        if !guard.can_delete(ctx, &model).await? {
            return Err(RepoError::Forbidden);
        }
        guard.repo.before_delete(ctx, &model).await?;

        Ok(model)
    }

    pub(in crate::repo) async fn finish_delete(
        &self,
        model: E::Model,
        purge: bool,
    ) -> Result<(), RepoError> {
        let ctx = self.ctx;
        let spec = ctx.registry().spec_of::<E>();
        let repo = super::registered::<R>(ctx)?;
        let id = crate::association::row_key::<R>(&model)
            .ok_or_else(|| DbErr::Custom("the parent row has no id".into()))?;
        self.check_references(
            &id,
            &model,
            purge || spec.lifecycle == Lifecycle::HardDelete,
        )
        .await?;
        // An explicit purge deletes physically and does not need the flag.
        let active = if purge {
            None
        } else {
            active_column::<E>(&spec)?
        };
        match (spec.lifecycle, active) {
            (Lifecycle::SoftDelete, Some(is_active)) => {
                let mut am = model.clone().into_active_model();
                am.try_set(is_active, Value::from(false))?;
                if let Some(modified) = spec.modified_column.and_then(column_named::<E>) {
                    am.try_set(modified, Value::from(clock::now()))?;
                }
                am.update(ctx.repo_conn().await?.db()).await?;
            }
            _ => {
                E::delete_by_id(id.clone())
                    .exec(ctx.repo_conn().await?.db())
                    .await?;
            }
        }
        repo.after_delete(ctx, &model).await?;
        self.notify(ctx, ChangeKind::Delete, id, Some(&model), None)
            .await?;
        ctx.after_delete_commit(repo, &model).await;
        Ok(())
    }

    // Aliases of the same edge share a single check. A null binding value has no children.
    async fn check_references(
        &self,
        id: &Key<R>,
        model: &E::Model,
        physical: bool,
    ) -> Result<(), RepoError> {
        let ctx = self.ctx;
        let relations = ctx.registry().relations_of::<E>().unwrap_or_default();
        let mut seen = std::collections::HashSet::new();
        let primary = crate::association::primary_column::<R>();
        for relation in relations {
            if relation.association_type() == AssociationType::ManyToOne {
                continue;
            }
            let info = relation.info();
            let binding = relation.binding_key().unwrap_or(primary.as_str());
            if !seen.insert((
                info.through.unwrap_or(info.target),
                info.foreign_key,
                binding,
            )) {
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

            relation.check_parent_delete(ctx, &parent, physical).await?;
        }
        Ok(())
    }
}

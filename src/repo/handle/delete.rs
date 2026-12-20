//! Authorize and lock the row first, check references last.

use sea_orm::{
    ActiveModelTrait, DbErr, IdenStatic, IntoActiveModel, ModelTrait, QueryFilter, QuerySelect,
    Value,
};

use super::Repo;
use crate::association::util::row_id_of;
use crate::association::{AssociationType, row_id_of_value};
use crate::clock;

use crate::dome::Dome;
use crate::key::{Key, RowId, RowKey};
use crate::meta::{Lifecycle, column_named, soft_delete_column};
use crate::observer::ChangeKind;
use crate::policy::Action;
use crate::repo::guard::{authorize, scoped_condition};
use crate::repo::{RepoEntity, RepoError};

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: RepoEntity,
{
    // `delete` or `purge` for callers that already hold a transaction, so no savepoint is added.
    pub(crate) async fn remove_without_transaction(
        &self,
        id: Key<D>,
        purge: bool,
    ) -> Result<(), RepoError> {
        let model = self.lock_for_delete(id, purge).await?;
        self.finish_delete(model, purge).await
    }

    // Deletes `id`, a row an association operation chose when the columns of `expected` had
    // those values. A hook of an earlier row may have changed them since: the row locked for the
    // delete is compared, and on a difference `left()` is returned before `before_delete`.
    pub(crate) async fn remove_member_without_transaction(
        &self,
        id: Key<D>,
        expected: &[(E::Column, RowId)],
        left: impl FnOnce() -> RepoError,
    ) -> Result<(), RepoError> {
        let model = self.lock_for_delete(id, false).await?;
        if expected
            .iter()
            .any(|(column, value)| row_id_of(&model, *column).as_ref() != Some(value))
        {
            return Err(left());
        }
        self.finish_delete(model, false).await
    }

    async fn lock_for_delete(&self, id: Key<D>, purge: bool) -> Result<E::Model, RepoError> {
        let ctx = self.ctx;
        let lifecycle = ctx.registry().registered_meta::<D>()?.lifecycle;
        if !purge && matches!(lifecycle, Lifecycle::Activatable(_)) {
            return Err(RepoError::NotDeletable);
        }
        let guard = authorize::<D>(ctx, Action::Delete).await?;
        let condition = scoped_condition(ctx, &guard, Action::Delete, !purge).await?;
        let found = self
            .before_find_condition(ctx, &guard.dome, Action::Delete)
            .await?;
        // Locked before the rows the associations manage are read, so that an association
        // operation adding a child to this row commits first and its child is seen.
        E::find_by_id(id)
            .filter(condition)
            .filter(found)
            .lock_exclusive()
            .one(ctx.repo_conn().await?.db())
            .await?
            .ok_or(RepoError::NotFound)
    }

    async fn finish_delete(&self, model: E::Model, purge: bool) -> Result<(), RepoError> {
        let ctx = self.ctx;
        let dome = super::registered::<D>(ctx)?;
        dome.before_delete(ctx, &model).await?;
        let meta = ctx.registry().registered_meta::<D>()?;
        let physical = purge || meta.lifecycle == Lifecycle::HardDelete;
        // An explicit purge deletes physically and does not need the flag.
        let soft = if purge {
            None
        } else {
            soft_delete_column::<E>(meta)?
        };
        let modified = meta.modified_column.and_then(column_named::<E>);
        let id = crate::association::row_key::<D>(&model)
            .ok_or_else(|| DbErr::Custom("the parent row has no id".into()))?;
        self.check_references(&id, &model, physical).await?;
        match soft {
            Some(flag) => {
                let mut am = model.clone().into_active_model();
                am.try_set(flag, Value::from(false))?;
                if let Some(modified) = modified {
                    am.try_set(modified, Value::from(clock::now()))?;
                }
                am.update(ctx.repo_conn().await?.db()).await?;
            }
            None => {
                E::delete_by_id(id.clone())
                    .exec(ctx.repo_conn().await?.db())
                    .await?;
            }
        }
        dome.after_delete(ctx, &model).await?;
        self.notify(ctx, ChangeKind::Delete, id, Some(&model), None)
            .await
    }

    // Aliases of the same edge share a single check. A null binding value has no children.
    async fn check_references(
        &self,
        id: &Key<D>,
        model: &E::Model,
        physical: bool,
    ) -> Result<(), RepoError> {
        let ctx = self.ctx;
        let relations = ctx.registry().relations_of::<E>().unwrap_or_default();
        let mut seen = std::collections::HashSet::new();
        let primary = crate::association::primary_column::<D>();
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

//! Authorizes and locks the row, then runs the hooks around the delete. Rows that refer to it are
//! left to the constraints of the database and to `before_delete`.

use sea_orm::{ActiveModelTrait, DbErr, IntoActiveModel, QueryFilter, QuerySelect, SqlErr, Value};

use super::Repo;
use crate::association::util::row_id_of;
use crate::clock;
use crate::dome::{Dome, DomeEntity};
use crate::key::{Key, RowId};
use crate::meta::{Lifecycle, column_named, soft_delete_column};
use crate::observer::ChangeKind;
use crate::policy::Action;
use crate::repo::RepoError;
use crate::repo::guard::authorize;

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    // `delete` or `purge` for callers that already hold a transaction.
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
        let condition = self.row_condition(&guard, Action::Delete, !purge).await?;
        // Locked before `before_delete`, so that an association operation adding a child to this row
        // commits first and the hook sees the child.
        E::find_by_id(id)
            .filter(condition)
            .lock_exclusive()
            .one(&ctx.repo_conn().await?)
            .await?
            .ok_or(RepoError::NotFound)
    }

    async fn finish_delete(&self, model: E::Model, purge: bool) -> Result<(), RepoError> {
        let ctx = self.ctx;
        let dome = super::registered::<D>(ctx)?;
        dome.before_delete(ctx, &model).await?;
        let meta = ctx.registry().registered_meta::<D>()?;
        // An explicit purge deletes physically and does not need the flag.
        let soft = if purge {
            None
        } else {
            soft_delete_column::<E>(meta)?
        };
        let modified = meta.modified_column.and_then(column_named::<E>);
        let id = crate::association::row_key::<D>(&model)
            .ok_or_else(|| DbErr::Custom("the parent row has no id".into()))?;
        match soft {
            Some(flag) => {
                let mut am = model.clone().into_active_model();
                am.try_set(flag, Value::from(false))?;
                if let Some(modified) = modified {
                    am.try_set(modified, Value::from(clock::now()))?;
                }
                am.update(&ctx.repo_conn().await?).await?;
            }
            None => {
                E::delete_by_id(id.clone())
                    .exec(&ctx.repo_conn().await?)
                    .await
                    .map_err(delete_error)?;
            }
        }
        dome.after_delete(ctx, &model).await?;
        self.notify(ctx, ChangeKind::Delete, id, Some(&model), None)
            .await
    }
}

// Only for the statement that deletes the row: a save that breaks a constraint stays a `Db` error.
fn delete_error(e: DbErr) -> RepoError {
    match e.sql_err() {
        Some(SqlErr::ForeignKeyConstraintViolation(_)) => RepoError::Restricted,
        _ => e.into(),
    }
}

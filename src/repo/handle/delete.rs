//! Authorizes and locks the row, then runs the hooks around the delete. Rows that refer to it are
//! left to the constraints of the database and to `before_delete`. The caller holds the
//! transaction, as for a save.

use sea_orm::{ActiveModelTrait, DbErr, IntoActiveModel, SqlErr, Value};

use super::Repo;
use crate::clock;
use crate::dome::{Dome, DomeEntity};
use crate::key::{Key, RowId};
use crate::meta::{Lifecycle, modified_column, soft_delete_column};
use crate::observer::ChangeKind;
use crate::policy::Action;
use crate::repo::RepoError;
use crate::repo::guard::authorize;
use crate::repo::lock::{RowLock, one_locked};
use crate::row::{row_id_of, row_key};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Removal {
    // Soft or hard, as the lifecycle says.
    Delete,
    // Physical whatever the lifecycle, also of a soft-deleted row.
    Purge,
}

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    pub(crate) async fn remove_row(&self, id: Key<D>, removal: Removal) -> Result<(), RepoError> {
        self.remove(id, removal, |_| Ok(())).await
    }

    // Deletes `id`, a row an association operation chose when the columns of `expected` had
    // those values. A hook of an earlier row may have changed them since: the row locked for the
    // delete is compared, and on a difference `left()` is returned before `before_delete`.
    pub(crate) async fn remove_member(
        &self,
        id: Key<D>,
        expected: &[(E::Column, RowId)],
        left: impl FnOnce() -> RepoError,
    ) -> Result<(), RepoError> {
        self.remove(id, Removal::Delete, |locked| {
            let same = expected
                .iter()
                .all(|(column, value)| row_id_of(locked, *column).as_ref() == Some(value));
            if same { Ok(()) } else { Err(left()) }
        })
        .await
    }

    // `check` sees the locked row before `before_delete` does.
    async fn remove(
        &self,
        id: Key<D>,
        removal: Removal,
        check: impl FnOnce(&E::Model) -> Result<(), RepoError>,
    ) -> Result<(), RepoError> {
        let ctx = self.ctx;
        let meta = ctx.registry().registered_meta::<D>()?;
        let purge = removal == Removal::Purge;
        if !purge && matches!(meta.lifecycle, Lifecycle::Activatable(_)) {
            return Err(RepoError::NotDeletable);
        }
        let guard = authorize::<D>(ctx, Action::Delete).await?;
        let condition = self.row_condition(&guard, Action::Delete, !purge).await?;
        // Locked before `before_delete`, so that an association operation adding a child to this row
        // commits first and the hook sees the child.
        let model = one_locked::<D>(ctx, id, condition, RowLock::Exclusive)
            .await?
            .ok_or(RepoError::NotFound)?;
        check(&model)?;
        guard.dome.before_delete(ctx, &model).await?;
        // An explicit purge deletes physically and does not need the flag.
        let flag = if purge {
            None
        } else {
            soft_delete_column::<E>(meta)?
        };
        let id =
            row_key::<D>(&model).ok_or_else(|| RepoError::custom("the deleted row has no id"))?;
        match flag {
            Some(flag) => {
                let mut am = model.clone().into_active_model();
                am.try_set(flag, Value::from(false))?;
                if let Some(modified) = modified_column::<E>(meta) {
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
        guard.dome.after_delete(ctx, &model).await?;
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

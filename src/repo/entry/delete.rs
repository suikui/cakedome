//! Authorizes and reads the row, then runs the hooks around the delete. Rows that refer to it are
//! left to the constraints of the database and to `before_delete`. The caller holds the
//! transaction, as for a save.

use sea_orm::{ColumnTrait, Condition, DbErr, IntoActiveModel, SqlErr};

use super::notify::Written;
use super::setup::Setup;
use super::{Repo, key_of};
use crate::dome::{Dome, DomeEntity};
use crate::key::{Key, RowId};
use crate::observer::ChangeKind;
use crate::policy::Action;
use crate::repo::RepoError;
use crate::repo::guard::DeletedRows;
use crate::row::row_id_of;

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
    // those values. A hook of an earlier row may have changed them since: the row read for the
    // delete is compared, and on a difference `left()` is returned before `before_delete`.
    pub(crate) async fn remove_member(
        &self,
        id: Key<D>,
        expected: &[(E::Column, RowId)],
        left: impl FnOnce() -> RepoError,
    ) -> Result<(), RepoError> {
        self.remove(id, Removal::Delete, |row| {
            let same = expected
                .iter()
                .all(|(column, value)| row_id_of(row, *column).as_ref() == Some(value));
            if same { Ok(()) } else { Err(left()) }
        })
        .await
    }

    // `check` sees the row before `before_delete` does.
    async fn remove(
        &self,
        id: Key<D>,
        removal: Removal,
        check: impl FnOnce(&E::Model) -> Result<(), RepoError>,
    ) -> Result<(), RepoError> {
        let ctx = self.ctx;
        let setup = Setup::of::<D>(ctx)?;
        let (flag, deleted) = match removal {
            Removal::Delete => (setup.soft_delete_column, DeletedRows::Without),
            Removal::Purge => (None, DeletedRows::With),
        };
        let (guard, model) = self.open(Action::Delete, None, id, deleted).await?;
        check(&model)?;
        guard.dome.before_delete(ctx, &model).await?;
        match flag {
            Some(flag) => {
                let mut am = model.clone().into_active_model();
                setup.stamp(&mut am, ChangeKind::Delete)?;
                // Another transaction may have deleted the row since it was read.
                let not_deleted = Condition::all().add(flag.eq(true));
                self.write_update(am, Some(not_deleted))
                    .await?
                    .ok_or(RepoError::NotFound)?;
            }
            None => {
                let deleted = E::delete_by_id(key_of::<D>(&model)?)
                    .exec(&ctx.repo_conn().await?)
                    .await
                    .map_err(delete_error)?;
                if deleted.rows_affected == 0 {
                    return Err(RepoError::NotFound);
                }
            }
        }
        self.finish(&guard.dome, Written::Deleted(&model)).await
    }
}

// Only for the statement that deletes the row: a save that breaks a constraint stays a `Db` error.
fn delete_error(e: DbErr) -> RepoError {
    match e.sql_err() {
        Some(SqlErr::ForeignKeyConstraintViolation(_)) => RepoError::Restricted,
        _ => e.into(),
    }
}

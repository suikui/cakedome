//! Authorizes and reads the row, then runs the hooks around the delete. Rows that refer to it are
//! left to the constraints of the database and to `before_delete`.

use sea_orm::{DbErr, EntityTrait, IntoActiveModel, ModelTrait, SqlErr};

use super::notify::Written;
use super::setup::Setup;
use super::{Opened, Repo, key_of};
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
    // those values. A hook of an earlier row, or the `before_find` of this read, may have changed
    // them since: the row read for the delete is compared, and on a difference `left()` is returned
    // before `before_delete`.
    pub(crate) async fn remove_member(
        &self,
        id: Key<D>,
        expected: &[(E::Column, RowId)],
        left: impl FnOnce() -> RepoError,
    ) -> Result<(), RepoError> {
        self.remove(id, Removal::Delete, |row| {
            require_member(row, expected, left)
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
        let (not_deleted, deleted) = match removal {
            Removal::Delete => (setup.not_deleted(), DeletedRows::Without),
            Removal::Purge => (None, DeletedRows::With),
        };
        let Opened { guard, row, .. } = self.open(Action::Delete, None, id, deleted).await?;
        check(&row)?;
        guard.dome.before_delete(ctx, &row).await?;
        match not_deleted {
            Some(not_deleted) => {
                let mut am = row.clone().into_active_model();
                setup.stamp(&mut am, ChangeKind::Delete)?;
                self.write_update(&row, am, Some(not_deleted))
                    .await?
                    .ok_or(RepoError::NotFound)?;
            }
            None => {
                let deleted = E::delete_by_id(key_of::<D>(&row)?)
                    .exec(&ctx.repo_conn()?)
                    .await
                    .map_err(delete_error)?;
                if deleted.rows_affected == 0 {
                    return Err(RepoError::NotFound);
                }
            }
        }
        self.finish(&guard.dome, Written::Deleted(&row)).await
    }
}

pub(super) fn require_member<M: ModelTrait>(
    row: &M,
    expected: &[(<M::Entity as EntityTrait>::Column, RowId)],
    left: impl FnOnce() -> RepoError,
) -> Result<(), RepoError> {
    let same = expected
        .iter()
        .all(|(column, value)| row_id_of(row, *column).as_ref() == Some(value));
    if same { Ok(()) } else { Err(left()) }
}

// Only for the statement that deletes the row: a save that breaks a constraint stays a `Db` error.
fn delete_error(e: DbErr) -> RepoError {
    match e.sql_err() {
        Some(SqlErr::ForeignKeyConstraintViolation(_)) => RepoError::Restricted,
        _ => e.into(),
    }
}

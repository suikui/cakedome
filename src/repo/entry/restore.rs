//! Authorizes and reads a soft-deleted row as a delete does, then runs the hooks around setting its
//! flag again.

use sea_orm::{Condition, IntoActiveModel};

use super::notify::Written;
use super::setup::Setup;
use super::{Opened, Repo};
use crate::dome::{Dome, DomeEntity};
use crate::key::Key;
use crate::marshal::FieldErrors;
use crate::observer::ChangeKind;
use crate::policy::Action;
use crate::repo::RepoError;
use crate::repo::guard::DeletedRows;

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    pub(super) async fn restore_row(&self, id: Key<D>) -> Result<E::Model, RepoError> {
        let setup = Setup::of::<D>(self.ctx)?;
        let Opened { guard, row, .. } = self
            .open(Action::Delete, None, id, DeletedRows::Only)
            .await?;
        guard.dome.before_restore(self.ctx, &row).await?;
        let mut am = row.clone().into_active_model();
        setup.stamp(&mut am, ChangeKind::Restore)?;
        let mut errors = FieldErrors::default();
        self.check_unique(&setup, Some(&row), &am, &mut errors)
            .await?;
        errors.into_result()?;
        // Another transaction may have restored the row since it was read.
        let still_deleted = setup
            .soft_delete_flag
            .as_ref()
            .map(|flag| Condition::all().add(flag.is_deleted()));
        let restored = self
            .write_update(&row, am, still_deleted)
            .await?
            .ok_or(RepoError::NotFound)?
            .row;
        self.finish(&guard.dome, Written::Restored(&restored))
            .await?;
        Ok(restored)
    }
}

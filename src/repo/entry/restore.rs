//! Authorizes and reads a soft-deleted row as a delete does, then runs the hooks around setting its
//! flag again. The caller holds the transaction, as for a save.

use sea_orm::{ColumnTrait, Condition, IntoActiveModel};

use super::Repo;
use super::notify::Written;
use super::setup::Setup;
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
        let (guard, model) = self
            .open(Action::Delete, None, id, DeletedRows::Only)
            .await?;
        guard.dome.before_restore(self.ctx, &model).await?;
        let mut am = model.clone().into_active_model();
        setup.stamp(&mut am, ChangeKind::Restore)?;
        let mut errors = FieldErrors::default();
        self.check_unique(&setup, Some(&model), &am, &mut errors)
            .await?;
        errors.into_result()?;
        // Another transaction may have restored the row since it was read.
        let still_deleted = setup
            .soft_delete_column
            .map(|flag| Condition::all().add(flag.eq(false)));
        let restored = self
            .write_update(am, still_deleted)
            .await?
            .ok_or(RepoError::NotFound)?;
        self.finish(&guard.dome, Written::Restored(&restored))
            .await?;
        Ok(restored)
    }
}

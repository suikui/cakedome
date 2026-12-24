//! Authorizes and reads a soft-deleted row as a delete does, then runs the hooks around setting its
//! flag again. The caller holds the transaction, as for a save.

use sea_orm::{ActiveModelTrait, ColumnTrait, Condition, IntoActiveModel, Value};

use super::Repo;
use crate::clock;
use crate::dome::{Dome, DomeEntity};
use crate::key::Key;
use crate::marshal::{FieldErrors, WriteMode};
use crate::observer::ChangeKind;
use crate::policy::Action;
use crate::repo::RepoError;
use crate::repo::guard::{DeletedRows, authorize, deleted_flag};
use crate::row::row_key;

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    pub(super) async fn restore_row(&self, id: Key<D>) -> Result<E::Model, RepoError> {
        let ctx = self.ctx;
        let flag = deleted_flag::<D>(ctx)?;
        let guard = authorize::<D>(ctx, Action::Delete).await?;
        let condition = self
            .row_condition(&guard, Action::Delete, DeletedRows::Only)
            .await?;
        let model = self
            .read_row(id, condition)
            .await?
            .ok_or(RepoError::NotFound)?;
        guard.dome.before_restore(ctx, &model).await?;
        let mut am = model.clone().into_active_model();
        // Before the managed columns are set, which it refuses.
        let setup = self.save_setup(&am, WriteMode::Edit)?;
        am.try_set(flag, Value::from(true))?;
        if let Some(modified) = setup.modified_column {
            am.try_set(modified, Value::from(clock::now()))?;
        }
        let mut errors = FieldErrors::default();
        self.check_unique(&setup, Some(&model), &am, &mut errors)
            .await?;
        errors.into_result()?;
        let id =
            row_key::<D>(&model).ok_or_else(|| RepoError::usage("the restored row has no id"))?;
        // Another transaction may have restored the row since it was read.
        let still_deleted = Condition::all().add(flag.eq(false));
        let restored = self
            .write_update(am, Some(still_deleted))
            .await?
            .ok_or(RepoError::NotFound)?;
        guard.dome.after_restore(ctx, &restored).await?;
        self.notify(ctx, ChangeKind::Restore, id, None, Some(&restored))
            .await?;
        Ok(restored)
    }
}

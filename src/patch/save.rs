//! The save stages: convert the input, persist.

use sea_orm::{ActiveModelTrait, Condition};
use serde_json::{Map, Value as Json};

use super::{Patch, PatchError};
use crate::dome::{Dome, DomeEntity};
use crate::key::Key;
use crate::marshal::{FieldErrors, WriteMode, try_from_json};
use crate::policy::Action;
use crate::repo::{KnownRefs, Repo, RepoError, UpdateOptions};
use crate::row::primary_column;

impl<D, E> Repo<'_, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    pub(super) async fn marshal(
        &self,
        id: Option<Key<D>>,
        columns: &Map<String, Json>,
    ) -> Result<Patch<D>, PatchError> {
        let (mode, action) = match id {
            Some(_) => (WriteMode::Edit, Action::Edit),
            None => (WriteMode::Add, Action::Add),
        };
        self.check(action).await?;
        let registry = self.context().registry();
        let meta = registry.registered_meta::<D>()?;
        let access = self.column_access().await?;
        let messages = registry.messages();
        // Virtual fields are taken out so that `try_from_json` does not report them as unknown
        // columns.
        let mut columns = columns.clone();
        let mut refused = FieldErrors::default();
        for v in &meta.virtual_fields {
            if columns.remove(v.name).is_some() {
                let code = if access.can_read_named(v.name) {
                    "read_only"
                } else {
                    "unknown"
                };
                refused.add_code(messages, v.name, code);
            }
        }
        let mut input_fields = meta.fields.clone();
        for f in &mut input_fields {
            if !access.can_read_named(f.name) {
                f.hidden = true;
            }
        }
        let parsed = try_from_json::<E>(
            &input_fields,
            &columns,
            mode,
            |f| access.can_write_named(f.name),
            messages,
        )?;
        let mut am = match parsed {
            Ok(am) if refused.is_empty() => am,
            Ok(_) => return Err(PatchError::Invalid(refused)),
            Err(mut errors) => {
                errors.merge(refused);
                return Err(PatchError::Invalid(errors));
            }
        };
        if let Some(id) = &id {
            am.try_set(primary_column::<D>(), id.clone().into())?;
        }
        Ok(Patch { am, id })
    }

    pub(super) async fn persist(
        &self,
        patch: Patch<D>,
        condition: Option<Condition>,
    ) -> Result<E::Model, PatchError> {
        let Patch { am, id } = patch;
        let conditional = condition.is_some();
        let written = self
            .write(async |repo| {
                if id.is_none() {
                    return repo.insert_row(am, &KnownRefs::default()).await;
                }
                let options = UpdateOptions {
                    condition,
                    skip_unchanged: true,
                };
                repo.update_row(am, options).await
            })
            .await;
        match written {
            Ok(model) => Ok(model),
            Err(RepoError::Conflict) if conditional => Err(PatchError::Conflict),
            Err(e) => Err(e.into()),
        }
    }
}

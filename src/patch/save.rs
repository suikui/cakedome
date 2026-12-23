//! The save stages: convert the input, persist.

use crate::dome::{Dome, DomeEntity};
use sea_orm::{ActiveModelTrait, Condition};
use serde_json::{Map, Value as Json};

use super::{Marshaller, Patch, PatchError};
use crate::association::primary_column;
use crate::context::Context;
use crate::key::Key;
use crate::marshal::{FieldErrors, WriteMode, try_from_json};
use crate::policy::{self, Action, resolve};
use crate::registry::EntityMeta;
use crate::repo::FindOptions;
use crate::repo::RepoError;

impl<D, E> Marshaller<D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    pub(super) async fn marshal(
        &self,
        ctx: &Context,
        meta: &EntityMeta,
        id: Option<Key<D>>,
        columns: &Map<String, Json>,
    ) -> Result<Patch<D>, PatchError> {
        let (mode, action) = match id {
            Some(_) => (WriteMode::Edit, Action::Edit),
            None => (WriteMode::Add, Action::Add),
        };
        ctx.repo::<D>().check(action).await?;
        let access = resolve::column_access(ctx, &*self.dome).await?;
        let messages = ctx.registry().messages();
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
            if !policy::table_readable::<E>(&access, f) {
                f.hidden = true;
            }
        }
        let parsed = try_from_json::<E>(
            &input_fields,
            &columns,
            mode,
            |f| policy::table_writable::<E>(&access, f),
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
        ctx: &Context,
        options: &FindOptions,
        patch: Patch<D>,
        condition: Option<Condition>,
    ) -> Result<E::Model, PatchError> {
        let Patch { am, id } = patch;
        let conditional = condition.is_some();
        let tx = ctx.begin_write().await?;
        let written = tx
            .repo::<D>()
            .with_find_options(options.clone())
            .save_patch_row(am, condition, id.is_none())
            .await;
        match (tx.finish(written).await, id) {
            (Ok(model), _) => Ok(model),
            (Err(RepoError::Conflict), Some(_)) if conditional => Err(PatchError::Conflict),
            (Err(e), _) => Err(e.into()),
        }
    }
}

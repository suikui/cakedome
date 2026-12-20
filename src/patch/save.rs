//! The save stages: read the body, convert the input, persist.

use crate::dome::Dome;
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
use crate::repo::RepoEntity;
use crate::repo::RepoError;
pub(super) struct SaveBody {
    data: Map<String, Json>,
    accepted: Vec<String>,
}

impl<D, E> Marshaller<D>
where
    D: Dome<Entity = E>,
    E: RepoEntity,
{
    pub(super) async fn read_body(
        &self,
        ctx: &Context,
        meta: &EntityMeta,
        id: Option<&Key<D>>,
        body: &Json,
    ) -> Result<SaveBody, PatchError> {
        if body.get("associated").is_some() {
            return Err(PatchError::BadRequest(
                "associated is not supported; patch accepts one row".into(),
            ));
        }
        let original = body
            .get("data")
            .and_then(Json::as_object)
            .ok_or_else(|| PatchError::BadRequest("data is not an object".into()))?;
        // Refused rather than ignored, so a client still sending the expected time does not
        // silently lose its check.
        if let Some(key) = meta.modified_column
            && body.get(key).is_some()
        {
            return Err(PatchError::BadRequest(format!(
                "{key} at the top level is not read; pass the expected value to save_patch_if"
            )));
        }
        let mode = if id.is_some() {
            WriteMode::Edit
        } else {
            WriteMode::Add
        };
        ctx.repo::<D>()
            .check(match mode {
                WriteMode::Edit => Action::Edit,
                WriteMode::Add => Action::Add,
            })
            .await?;
        let data = original.clone();
        let accepted = match body.get("acceptWarnings") {
            None => Vec::new(),
            Some(value) => value
                .as_array()
                .and_then(|a| {
                    a.iter()
                        .map(|v| v.as_str().map(str::to_string))
                        .collect::<Option<Vec<_>>>()
                })
                .ok_or_else(|| {
                    PatchError::BadRequest("acceptWarnings is not an array of strings".into())
                })?,
        };

        Ok(SaveBody { data, accepted })
    }

    pub(super) async fn marshal(
        &self,
        ctx: &Context,
        meta: &EntityMeta,
        id: Option<&Key<D>>,
        body: SaveBody,
    ) -> Result<Patch<D>, PatchError> {
        let SaveBody { mut data, accepted } = body;
        let mode = if id.is_some() {
            WriteMode::Edit
        } else {
            WriteMode::Add
        };
        let access = resolve::column_access(ctx, &*self.dome).await?;
        let messages = ctx.registry().messages();
        // Taken out so that `try_from_json` does not report them as unknown columns.
        let mut refused = FieldErrors::default();
        for v in &meta.virtual_fields {
            if data.remove(v.name).is_some() {
                let code = if access.can_read_named(v.name) {
                    "read_only"
                } else {
                    "unknown"
                };
                refused.add(v.name, code, &messages.text(code, &[]));
            }
        }
        let mut input_fields = meta.fields.clone();
        for f in &mut input_fields {
            if !policy::table_readable::<E>(&access, f) {
                f.hidden = true;
            }
        }
        // Computed only for the columns `try_from_json` fills with a default.
        if id.is_none() {
            for (name, default) in ctx.registry().dynamic_defaults::<E>() {
                if data.contains_key(name) {
                    continue;
                }
                let Some(f) = input_fields.iter_mut().find(|f| f.name == name) else {
                    continue;
                };
                if f.hidden
                    || f.primary_key
                    || f.managed
                    || !policy::table_writable::<E>(&access, f)
                {
                    continue;
                }
                f.default = Some(default.value(ctx).await?);
            }
        }
        let parsed = try_from_json::<E>(
            &input_fields,
            &data,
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
        if let Some(id) = id {
            am.try_set(primary_column::<D>(), id.clone().into())?;
        }
        Ok(Patch {
            am,
            id: id.cloned(),
            accepted,
        })
    }

    pub(super) async fn persist(
        &self,
        ctx: &Context,
        options: &FindOptions,
        patch: Patch<D>,
        condition: Option<Condition>,
    ) -> Result<E::Model, PatchError> {
        let Patch { am, id, accepted } = patch;
        let conditional = condition.is_some();
        let tx = ctx.begin_write().await?;
        let written = tx
            .repo::<D>()
            .with_find_options(options.clone())
            .accepting_warnings(accepted)
            .save_patch_row(am, condition, id.is_none())
            .await;
        match (tx.finish(written).await, id) {
            (Ok(model), _) => Ok(model),
            (Err(RepoError::Conflict), Some(_)) if conditional => Err(PatchError::Conflict),
            (Err(e), _) => Err(e.into()),
        }
    }
}

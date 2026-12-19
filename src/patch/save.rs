//! The save stages: read the body, convert the input, persist.

use crate::repo::GuardedRepo;
use sea_orm::{ActiveModelTrait, Condition};
use serde_json::{Map, Value as Json};

use super::{Marshaller, Patch, PatchError};
use crate::association::primary_column;
use crate::context::Context;
use crate::json::{JsonFor, default_contain_tree};
use crate::key::{Key, RowKey};
use crate::marshal::{FieldErrors, MarshalOptions, WriteMode, try_from_json};
use crate::policy::{self, Action, resolve};
use crate::registry::EntityMeta;
use crate::repo::FindOptions;
use crate::repo::RepoEntity;
use crate::repo::RepoError;
pub(super) struct SaveBody {
    data: Map<String, Json>,
    accepted: Vec<String>,
}

impl<R, E> Marshaller<R>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
{
    pub(super) async fn read_body(
        &self,
        ctx: &Context,
        meta: &EntityMeta,
        id: Option<&Key<R>>,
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
        // Hooks must not run for a caller without permission.
        ctx.repo::<R>()
            .check(match mode {
                WriteMode::Edit => Action::Edit,
                WriteMode::Add => Action::Add,
            })
            .await?;
        let mut data = original.clone();
        let options = MarshalOptions::new(mode, id.map(|k| k.clone().into_row_id()));
        self.repo.before_marshal(ctx, &mut data, &options).await?;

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
        id: Option<&Key<R>>,
        body: SaveBody,
    ) -> Result<Patch<R>, PatchError> {
        let SaveBody { data, accepted } = body;
        let mode = if id.is_some() {
            WriteMode::Edit
        } else {
            WriteMode::Add
        };
        let access = resolve::columns(ctx, &*self.repo).await?;
        let mut input_fields = meta.fields.clone();
        for f in &mut input_fields {
            if !policy::table_readable::<E>(&access, f) {
                f.hidden = true;
            }
        }
        // On insert, omitted columns get dynamic defaults, even unwritable ones.
        if id.is_none() {
            for (name, default) in ctx.registry().dynamic_defaults::<E>() {
                if data.contains_key(name) {
                    continue;
                }
                if let Some(f) = input_fields.iter_mut().find(|f| f.name == name) {
                    f.default = Some(default.value(ctx).await?);
                }
            }
        }
        let parsed = try_from_json::<E>(
            &input_fields,
            &data,
            mode,
            |f| policy::table_writable::<E>(&access, f),
            ctx.registry().messages(),
        )?;
        let mut am = parsed.map_err(PatchError::Invalid)?;
        let mut errors = FieldErrors::default();
        let options = MarshalOptions::new(mode, id.cloned().map(RowKey::into_row_id));
        self.repo
            .after_marshal(ctx, &mut am, &data, &mut errors, &options)
            .await?;
        if let Some(id) = id {
            am.try_set(primary_column::<R>(), id.clone().into())?;
        }
        if !errors.is_empty() {
            return Err(PatchError::Invalid(errors));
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
        meta: &EntityMeta,
        options: &FindOptions,
        patch: Patch<R>,
        condition: Option<Condition>,
    ) -> Result<E::Model, PatchError> {
        let Patch { am, id, accepted } = patch;
        let conditional = condition.is_some();
        let tx = ctx.begin_write().await?;
        let written = tx
            .repo::<R>()
            .with_find_options(options.clone())
            .accepting_warnings(accepted)
            .save_patch_row(am, condition, id.is_none())
            .await;
        match (tx.finish(written).await, id) {
            (Ok(model), _) => Ok(model),
            (Err(RepoError::Conflict), Some(id)) if conditional => {
                Err(self.conflict(ctx, meta, options, id).await)
            }
            (Err(e), _) => Err(e.into()),
        }
    }

    async fn conflict(
        &self,
        ctx: &Context,
        meta: &EntityMeta,
        options: &FindOptions,
        id: Key<R>,
    ) -> PatchError {
        let tree = match default_contain_tree(ctx, meta).await {
            Ok(tree) => tree,
            Err(e) => return e.into(),
        };
        let current = match ctx
            .repo::<R>()
            .with_find_options(options.clone())
            .get(id)
            .await
        {
            Ok(current) => current,
            Err(e) => return e.into(),
        };
        let json = JsonFor::<R> {
            repo: self.repo.clone(),
        };
        let readability = match json
            .row_readability(ctx, meta, std::slice::from_ref(&current))
            .await
        {
            Ok(readability) => readability,
            Err(e) => return e.into(),
        };
        let mut data = json.data_json(meta, &current, &readability);
        if let Err(e) = JsonFor::<R>::attach_typed(
            ctx,
            vec![current.clone()],
            std::slice::from_mut(&mut data),
            &tree,
        )
        .await
        {
            return e.into();
        }
        PatchError::Conflict {
            current: Json::Object(data),
        }
    }
}

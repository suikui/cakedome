//! The save stages: read the body, convert the input, persist.

use crate::repo::GuardedRepo;
use chrono::{DateTime, SubsecRound, Utc};
use sea_orm::{ActiveModelTrait, DbErr};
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
    expected: Option<DateTime<Utc>>,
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
        let modified = ctx.registry().spec_of::<E>().modified_column;
        let expected = match (id, modified) {
            (Some(_), Some(_)) if meta.optimistic_lock => Some(parse_modified(body, modified)?),
            _ => None,
        };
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
        let options = MarshalOptions::new(mode, id.map(|k| k.clone().into_row_id()), None);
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

        Ok(SaveBody {
            data,
            expected,
            accepted,
        })
    }

    pub(super) async fn marshal(
        &self,
        ctx: &Context,
        meta: &EntityMeta,
        id: Option<&Key<R>>,
        body: SaveBody,
    ) -> Result<Patch<R>, PatchError> {
        let SaveBody {
            data,
            expected,
            accepted,
        } = body;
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
        let options = MarshalOptions::new(mode, id.cloned().map(RowKey::into_row_id), None);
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
            expected,
            accepted,
        })
    }

    pub(super) async fn persist(
        &self,
        ctx: &Context,
        meta: &EntityMeta,
        options: &FindOptions,
        patch: Patch<R>,
    ) -> Result<E::Model, PatchError> {
        let Patch {
            am,
            id,
            expected,
            accepted,
        } = patch;
        let tx = ctx.begin_write().await?;
        let written = tx
            .repo::<R>()
            .with_find_options(options.clone())
            .accepting_warnings(accepted)
            .save_patch_row(am, expected, id.is_none())
            .await;
        match (tx.finish(written).await, id) {
            (Ok(model), _) => Ok(model),
            (Err(RepoError::Conflict), Some(id)) => {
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

// An Entity without the column gets the Repo's error.
fn parse_modified(body: &Json, modified_column: Option<&str>) -> Result<DateTime<Utc>, PatchError> {
    let key = modified_column
        .ok_or_else(|| DbErr::Custom("the modified column does not exist".to_string()))?;
    let bad = || PatchError::BadRequest(format!("{key} is required (an RFC 3339 string)"));
    let s = body.get(key).and_then(Json::as_str).ok_or_else(bad)?;
    let t = DateTime::parse_from_rfc3339(s).map_err(|_| bad())?;
    Ok(t.with_timezone(&Utc).trunc_subsecs(6))
}

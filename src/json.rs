//! Turns rows into JSON that follows column permissions, for `Repo::to_json`. The `Serialize` of
//! the Model writes the columns, and those `ColumnAccess::can_read` allows are kept. The readable
//! virtual fields follow the columns, computed per row; hidden ones are not computed. The
//! associations read by `contain` are nested, and what `with_count` and `with_exists` read is beside
//! them. Only permission methods and virtual fields may read the DB.

use std::any::Any;
use std::sync::Arc;

use sea_orm::EntityTrait;
use serde_json::{Map, Value as Json};

use crate::association::RelationKind;
use crate::context::Context;
use crate::dome::{Dome, DomeEntity};
use crate::marshal::to_json;
use crate::policy::resolve;
use crate::registry::EntityMeta;
use crate::repo::{JoinRow, Loaded, RepoError, registered_dome};

/// The key of the join table row on target rows of a many-to-many.
pub(crate) const JOIN_DATA_KEY: &str = "_joinData";

/// The JSON conversion for Dome `D`.
struct JsonFor<D: Dome> {
    dome: Arc<D>,
}

impl<D, E> JsonFor<D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    fn of(ctx: &Context) -> Result<Self, RepoError> {
        Ok(Self {
            dome: registered_dome::<D>(ctx)?,
        })
    }

    fn meta<'a>(&self, ctx: &'a Context) -> Result<&'a EntityMeta, RepoError> {
        ctx.registry().registered_meta::<D>()
    }

    /// The target rows of all `values` (see `related_json`), and how many each value holds.
    fn flatten<'v>(
        name: &str,
        single: bool,
        values: &[&'v (dyn Any + Send + Sync)],
    ) -> Result<Flattened<'v, E::Model>, RepoError> {
        let mismatch = || {
            RepoError::usage(format!(
                "{}: the loaded value of association {name} has an unexpected type",
                <D as Dome>::dome_name()
            ))
        };
        let mut flat: Vec<&Loaded<E::Model>> = Vec::new();
        let mut sizes: Vec<usize> = Vec::new();
        for value in values {
            if single {
                let one = value
                    .downcast_ref::<Option<Loaded<E::Model>>>()
                    .ok_or_else(mismatch)?;
                sizes.push(usize::from(one.is_some()));
                flat.extend(one.iter());
            } else {
                let many = value
                    .downcast_ref::<Vec<Loaded<E::Model>>>()
                    .ok_or_else(mismatch)?;
                sizes.push(many.len());
                flat.extend(many.iter());
            }
        }
        Ok((flat, sizes))
    }

    /// The readable columns of each row, followed by its readable virtual fields, computed one after
    /// another in registration order. The first `value` error is returned.
    async fn rows_json(
        &self,
        ctx: &Context,
        meta: &EntityMeta,
        models: &[&E::Model],
    ) -> Result<Vec<Map<String, Json>>, RepoError> {
        let access = resolve::column_access(ctx, &*self.dome).await?;
        let mut datas = Vec::with_capacity(models.len());
        for model in models {
            let mut data = to_json(meta, *model, |f| access.can_read_named(f.name))?;
            for field in ctx.registry().virtual_values::<E>() {
                if access.can_read_named(field.name) {
                    data.insert(field.name.to_string(), field.json(ctx, model).await?);
                }
            }
            datas.push(data);
        }
        Ok(datas)
    }

    /// `rows_json` with what was read of the associations.
    async fn loaded_rows(
        &self,
        ctx: &Context,
        rows: &[&Loaded<E::Model>],
    ) -> Result<Vec<Map<String, Json>>, RepoError> {
        let meta = self.meta(ctx)?;
        let models: Vec<&E::Model> = rows.iter().map(|r| r.model()).collect();
        let mut datas = self.rows_json(ctx, meta, &models).await?;
        Self::attach_loaded(ctx, meta, rows, &mut datas).await?;
        Ok(datas)
    }

    /// Attaches what `rows` were loaded with of each association, in registration order: its rows,
    /// their number and whether there are any. What no row was loaded with is left out, also when
    /// there are no rows.
    async fn attach_loaded(
        ctx: &Context,
        meta: &EntityMeta,
        rows: &[&Loaded<E::Model>],
        datas: &mut [Map<String, Json>],
    ) -> Result<(), RepoError> {
        for relation in &meta.relations {
            let name = relation.name();
            if let Some(values) = Self::loaded_by_all(name, rows, |r| r.related_raw(name))? {
                let jsons = relation.related_json(ctx, &values).await?;
                insert_each(datas, name, jsons);
            }
            if let Some(counts) = Self::loaded_by_all(name, rows, |r| r.count_raw(name))? {
                insert_each(datas, &aggregate_key(meta, name, "count")?, counts);
            }
            if let Some(exists) = Self::loaded_by_all(name, rows, |r| r.exists_raw(name))? {
                insert_each(datas, &aggregate_key(meta, name, "exists")?, exists);
            }
        }
        Ok(())
    }

    /// What `loaded` takes from each row of the association `name`; `None` if no row has it, and
    /// `Usage` if only some have.
    fn loaded_by_all<'r, T>(
        name: &str,
        rows: &[&'r Loaded<E::Model>],
        loaded: impl Fn(&'r Loaded<E::Model>) -> Option<T>,
    ) -> Result<Option<Vec<T>>, RepoError> {
        let values: Vec<T> = rows.iter().filter_map(|&row| loaded(row)).collect();
        if values.is_empty() {
            Ok(None)
        } else if values.len() < rows.len() {
            Err(RepoError::usage(format!(
                "association {name} was loaded for only some of the rows"
            )))
        } else {
            Ok(Some(values))
        }
    }

    /// Attaches the join table row of each many-to-many target as `_joinData`: the `rows_json` of
    /// the join Dome (its `column_access` applies). Rows read without a join are skipped.
    async fn attach_join_data(
        ctx: &Context,
        rows: &[&Loaded<E::Model>],
        datas: &mut [Map<String, Json>],
    ) -> Result<(), RepoError> {
        let present: Vec<(usize, &JoinRow)> = rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| Some((i, r.join()?)))
            .collect();
        let Some((_, first)) = present.first() else {
            return Ok(());
        };
        let models: Vec<_> = present.iter().map(|(_, join)| join.row()).collect();
        let jsons = first.json()(ctx, &models).await?;
        for ((index, _), json) in present.iter().zip(jsons) {
            datas[*index].insert(JOIN_DATA_KEY.to_string(), json);
        }
        Ok(())
    }

    async fn models_json(
        &self,
        ctx: &Context,
        models: &[&(dyn Any + Send + Sync)],
    ) -> Result<Vec<Json>, RepoError> {
        let rows: Vec<&E::Model> = models
            .iter()
            .map(|m| m.downcast_ref::<E::Model>())
            .collect::<Option<_>>()
            .ok_or_else(|| {
                RepoError::usage(format!(
                    "{}: the row has an unexpected type",
                    <D as Dome>::dome_name()
                ))
            })?;
        let datas = self.rows_json(ctx, self.meta(ctx)?, &rows).await?;
        Ok(datas.into_iter().map(Json::Object).collect())
    }
}

type Flattened<'v, M> = (Vec<&'v Loaded<M>>, Vec<usize>);

/// Inserts under `key` one of `values` into each of `datas`.
fn insert_each<T: Into<Json>>(datas: &mut [Map<String, Json>], key: &str, values: Vec<T>) {
    for (data, value) in datas.iter_mut().zip(values) {
        data.insert(key.to_string(), value.into());
    }
}

/// The key of what `with_count` or `with_exists` read of the association `name`. `Usage` if the key
/// has another meaning in the rows of `meta`, also one this caller does not see, so that the answer
/// is the same for every caller.
fn aggregate_key(meta: &EntityMeta, name: &str, suffix: &str) -> Result<String, RepoError> {
    let key = format!("{name}_{suffix}");
    let taken = meta.fields.iter().any(|f| f.json_key == key)
        || meta.relation(&key).is_some()
        || meta.virtual_fields.iter().any(|v| v.name == key);
    if taken {
        return Err(RepoError::usage(format!(
            "{}: {key} of association {name} is also the name of a column, an association or a virtual field",
            meta.name
        )));
    }
    Ok(key)
}

/// Converts what the association `name` attached to each parent row to JSON. `values` holds, per
/// parent row, an `Option<Loaded<Model>>` (belongsTo, hasOne) or a `Vec<Loaded<Model>>` (hasMany,
/// many-to-many) of the target `T`, type-erased. Returns, per parent row, an object or null, or an
/// array; rows are `rows_json`.
pub(crate) async fn related_json<T: Dome>(
    ctx: &Context,
    name: &'static str,
    kind: RelationKind,
    values: &[&(dyn Any + Send + Sync)],
) -> Result<Vec<Json>, RepoError> {
    let target = JsonFor::<T>::of(ctx)?;
    let single = kind.is_single();
    let (flat, sizes) = JsonFor::<T>::flatten(name, single, values)?;
    let mut datas = target.loaded_rows(ctx, &flat).await?;
    JsonFor::<T>::attach_join_data(ctx, &flat, &mut datas).await?;
    let mut datas = datas.into_iter().map(Json::Object);
    Ok(sizes
        .into_iter()
        .map(|n| {
            if !single {
                Json::Array(datas.by_ref().take(n).collect())
            } else if n == 1 {
                datas.next().unwrap_or(Json::Null)
            } else {
                // Do not advance for a parent without a target, or the next row's target is lost.
                Json::Null
            }
        })
        .collect())
}

pub(crate) async fn loaded_to_json<D: Dome>(
    ctx: &Context,
    rows: &[Loaded<<D::Entity as EntityTrait>::Model>],
) -> Result<Vec<Json>, RepoError> {
    let rows: Vec<_> = rows.iter().collect();
    let datas = JsonFor::<D>::of(ctx)?.loaded_rows(ctx, &rows).await?;
    Ok(datas.into_iter().map(Json::Object).collect())
}

pub(crate) fn json_join_of<'a, J: Dome>(
    ctx: &'a Context,
    models: &'a [&'a (dyn Any + Send + Sync)],
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<Json>, RepoError>> + Send + 'a>>
where
    J::Entity: DomeEntity,
{
    Box::pin(async move { JsonFor::<J>::of(ctx)?.models_json(ctx, models).await })
}

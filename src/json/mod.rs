//! Turns rows into JSON that follows column permissions, for `Repo::to_json`. Output columns are
//! those `ColumnAccess::can_read` allows, and columns with `read_where` only for matching rows (`id`
//! and `modified` are always shown). The readable virtual fields follow the columns, computed per
//! row; hidden ones are not computed.

mod contain;

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, Condition, DbErr, QueryFilter};
use serde_json::{Map, Value as Json};

use crate::association::util::IN_LIST_MAX;
use crate::association::{Association, Cardinality, primary_column, row_key};
use crate::context::Context;
use crate::dome::{Dome, DomeEntity};
use crate::key::Key;
use crate::marshal::to_json;
use crate::meta::column_named;
use crate::policy::{ColumnAccess, resolve};
use crate::registry::EntityMeta;
use crate::repo::{JoinJson, Loaded, RepoError, registered, typed_decl_of};

/// The key of the join table row on target rows of a many-to-many.
pub(crate) const JOIN_DATA_KEY: &str = "_joinData";

pub(crate) use contain::{ContainNode, ContainTree, default_contain_tree, loaded_to_json};

#[async_trait]
pub(crate) trait JsonTarget: Send + Sync {
    /// Converts typed target rows to JSON. `values` holds, per parent row, an
    /// `Option<Loaded<Model>>` (belongsTo) or `Vec<Loaded<Model>>` (hasMany, many-to-many),
    /// type-erased. Returns, per parent row, an object or null (belongsTo) or an array; rows are
    /// `data_json` and the readable virtual fields (without the foreign key column for hasMany).
    async fn related_json(
        &self,
        ctx: &Context,
        relation: &dyn Association,
        children: &ContainTree,
        values: &[&(dyn Any + Send + Sync)],
    ) -> Result<Vec<Json>, RepoError>;

    fn loaded_tree(
        &self,
        ctx: &Context,
        relation: &dyn Association,
        values: &[&(dyn Any + Send + Sync)],
    ) -> Result<ContainTree, RepoError>;
}

/// For columns with `read_where`, the ids of the rows where the column is readable (column name to
/// ids).
///
/// Columns without `read_where` are absent and readable in every row. The conditions are SQL, so
/// one query per such column runs for every 30,000 displayed ids (no N+1), and none for entities
/// without `read_where`. Columns not readable at table level are not queried.
struct Readability<D: Dome> {
    access: Arc<ColumnAccess<D::Entity>>,
    scoped: HashMap<&'static str, HashSet<Key<D>>>,
}

impl<D: Dome> Readability<D> {
    /// Whether the column is readable in row `id`, by the row-level condition only.
    fn row_readable(&self, column: &str, id: &Key<D>) -> bool {
        self.scoped.get(column).is_none_or(|ids| ids.contains(id))
    }

    fn column_readable(&self, column: &str) -> bool {
        self.access.can_read_named(column)
    }
}

/// The JSON conversion for Dome `D`, used from outside only as `dyn JsonTarget`.
pub(crate) struct JsonFor<D: Dome> {
    dome: Arc<D>,
}

impl<D, E> JsonFor<D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    pub(crate) fn of(ctx: &Context) -> Result<Self, RepoError> {
        Ok(Self {
            dome: registered::<D>(ctx)?,
        })
    }

    fn meta<'a>(&self, ctx: &'a Context) -> Result<&'a EntityMeta, RepoError> {
        ctx.registry().registered_meta::<D>()
    }

    /// Resolves column access (`Dome::column_access`) and reads, per column with `read_where`, which
    /// of the rows `ids` can read it.
    ///
    /// One query `primary key IN (ids) AND read_where` runs per column for every 30,000 rows,
    /// without permissions as the rows are already readable. No DB read when no column has
    /// `read_where`.
    async fn row_readability(
        &self,
        ctx: &Context,
        meta: &EntityMeta,
        ids: Vec<Key<D>>,
    ) -> Result<Readability<D>, RepoError> {
        let access = resolve::column_access(ctx, &*self.dome).await?;
        let mut scoped: Vec<(&'static str, Condition)> = Vec::new();
        for f in &meta.fields {
            if !access.can_read_named(f.name) {
                continue;
            }
            if let Some(condition) = access.read_scope_named(f.name) {
                scoped.push((f.name, condition));
            }
        }
        let mut readable: HashMap<&'static str, HashSet<Key<D>>> = HashMap::new();
        if !scoped.is_empty() && !ids.is_empty() {
            for (name, condition) in scoped {
                let mut matching = HashSet::new();
                for ids in ids.chunks(IN_LIST_MAX) {
                    let rows = E::find()
                        .filter(primary_column::<D>().is_in(ids.iter().cloned()))
                        .filter(condition.clone())
                        .all(&ctx.repo_conn().await?)
                        .await?;
                    matching.extend(rows.iter().filter_map(row_key::<D>));
                }
                readable.insert(name, matching);
            }
        }
        Ok(Readability {
            access,
            scoped: readable,
        })
    }

    /// `data_json` of a row and its readable virtual fields, computed one after another in
    /// registration order; hidden ones are not computed. The first `value` error is returned.
    async fn row_json(
        &self,
        ctx: &Context,
        meta: &EntityMeta,
        model: &E::Model,
        readability: &Readability<D>,
    ) -> Result<Map<String, Json>, RepoError> {
        let mut data = self.data_json(meta, model, readability);
        for field in ctx.registry().virtual_values::<E>() {
            if readability.column_readable(field.name) {
                data.insert(field.name.to_string(), field.json(ctx, model).await?);
            }
        }
        Ok(data)
    }

    /// Returns the `data` of a row: columns readable at table level, and those with `read_where`
    /// only for matching rows (`readability`). `id` and `modified` are always included. Virtual
    /// fields are not included.
    fn data_json(
        &self,
        meta: &EntityMeta,
        model: &E::Model,
        readability: &Readability<D>,
    ) -> Map<String, Json> {
        let id = row_key::<D>(model);
        to_json::<E>(&meta.fields, model, |f| {
            if f.primary_key || meta.modified_column == Some(f.name) {
                return true;
            }
            column_named::<E>(f.name).is_some()
                && readability.column_readable(f.name)
                && id
                    .as_ref()
                    .is_some_and(|id| readability.row_readable(f.name, id))
        })
    }

    fn flatten<'v>(
        &self,
        relation: &dyn Association,
        values: &[&'v (dyn Any + Send + Sync)],
    ) -> Result<Flattened<'v, E::Model>, RepoError> {
        let mismatch = || {
            RepoError::from(DbErr::Custom(format!(
                "{}: the loaded value of association {} has an unexpected type",
                <D as Dome>::dome_name(),
                relation.name()
            )))
        };
        let belongs = relation.cardinality() == Cardinality::One;
        let mut flat: Vec<&Loaded<E::Model>> = Vec::new();
        let mut sizes: Vec<usize> = Vec::new();
        for value in values {
            if belongs {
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

    /// Returns the JSON of target rows (`Loaded`): `data_json` and the readable virtual fields,
    /// without `drop_column`, with lower levels of `tree` nested. Row-level column readability is
    /// resolved once for all rows; each virtual field is computed once per row, and its `value`
    /// error is returned.
    async fn loaded_rows(
        &self,
        ctx: &Context,
        meta: &EntityMeta,
        rows: &[&Loaded<E::Model>],
        drop_column: Option<&str>,
        tree: &ContainTree,
    ) -> Result<Vec<Map<String, Json>>, RepoError> {
        let ids: Vec<Key<D>> = rows
            .iter()
            .filter_map(|r| row_key::<D>(r.model()))
            .collect();
        let readability = self.row_readability(ctx, meta, ids).await?;
        let mut datas: Vec<Map<String, Json>> = Vec::with_capacity(rows.len());
        for r in rows {
            let mut data = self.row_json(ctx, meta, r.model(), &readability).await?;
            if let Some(column) = drop_column {
                data.remove(column);
            }
            datas.push(data);
        }
        if !tree.nodes.is_empty() {
            Self::attach_loaded(ctx, rows, &mut datas, tree).await?;
        }
        Ok(datas)
    }

    /// Attaches the join table row of each many-to-many target as `_joinData`: the join Dome's
    /// `data_json` and readable virtual fields (its `column_access` applies). Rows read without a
    /// join are skipped.
    async fn attach_join_data(
        ctx: &Context,
        rows: &[&Loaded<E::Model>],
        datas: &mut [Map<String, Json>],
    ) -> Result<(), RepoError> {
        let present: Vec<(usize, &(dyn Any + Send + Sync), JoinJson)> = rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| Some((i, r.join_raw()?, r.join_json()?)))
            .collect();
        let Some((_, _, json)) = present.first() else {
            return Ok(());
        };
        let models: Vec<&(dyn Any + Send + Sync)> = present.iter().map(|(_, m, _)| *m).collect();
        let jsons = json(ctx, &models).await?;
        for ((index, _, _), json) in present.iter().zip(jsons) {
            datas[*index].insert(JOIN_DATA_KEY.to_string(), json);
        }
        Ok(())
    }

    /// Builds the tree of associations to include from the loaded rows, in registration order.
    /// A level with no rows has empty children.
    pub(crate) fn tree_of(
        &self,
        ctx: &Context,
        meta: &EntityMeta,
        rows: &[&Loaded<E::Model>],
    ) -> Result<ContainTree, RepoError> {
        let mut tree = ContainTree::default();
        for relation in &meta.relations {
            let values: Vec<_> = rows
                .iter()
                .filter_map(|r| r.related_raw(relation.name()))
                .collect();
            if values.is_empty() {
                continue;
            }
            let children = match typed_decl_of::<D>(relation.as_ref())
                .and_then(|decl| decl.target_json(ctx).ok())
            {
                Some(target) => target.loaded_tree(ctx, relation.as_ref(), &values)?,
                None => ContainTree::default(),
            };
            tree.nodes.push(ContainNode {
                relation: relation.clone(),
                children,
            });
        }
        Ok(tree)
    }

    /// Converts `rows` to JSON in the shape of a get's `data`, with the readable virtual fields.
    pub(crate) async fn loaded_data(
        &self,
        ctx: &Context,
        rows: &[Loaded<E::Model>],
    ) -> Result<Vec<Json>, RepoError> {
        let meta = self.meta(ctx)?;
        let refs: Vec<&Loaded<E::Model>> = rows.iter().collect();
        let ids: Vec<Key<D>> = rows
            .iter()
            .filter_map(|r| row_key::<D>(r.model()))
            .collect();
        let readability = self.row_readability(ctx, meta, ids).await?;
        let mut datas: Vec<Map<String, Json>> = Vec::with_capacity(rows.len());
        for r in rows {
            datas.push(self.row_json(ctx, meta, r.model(), &readability).await?);
        }
        let tree = self.tree_of(ctx, meta, &refs)?;
        if !tree.nodes.is_empty() {
            Self::attach_loaded(ctx, &refs, &mut datas, &tree).await?;
        }
        Ok(datas.into_iter().map(Json::Object).collect())
    }
}

type Flattened<'v, M> = (Vec<&'v Loaded<M>>, Vec<usize>);

#[async_trait]
impl<D, E> JsonTarget for JsonFor<D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    async fn related_json(
        &self,
        ctx: &Context,
        relation: &dyn Association,
        children: &ContainTree,
        values: &[&(dyn Any + Send + Sync)],
    ) -> Result<Vec<Json>, RepoError> {
        let belongs = relation.cardinality() == Cardinality::One;
        let drop_column = relation.child_foreign_key();
        let (flat, sizes) = self.flatten(relation, values)?;
        let meta = self.meta(ctx)?;
        let mut datas = self
            .loaded_rows(ctx, meta, &flat, drop_column, children)
            .await?;
        Self::attach_join_data(ctx, &flat, &mut datas).await?;
        let mut datas = datas.into_iter();
        Ok(sizes
            .into_iter()
            .map(|n| {
                if belongs {
                    // Do not advance for a parent without a target (n == 0), or the next row's
                    // target is lost.
                    if n == 1 {
                        datas.next().map_or(Json::Null, Json::Object)
                    } else {
                        Json::Null
                    }
                } else {
                    Json::Array(datas.by_ref().take(n).map(Json::Object).collect())
                }
            })
            .collect())
    }

    fn loaded_tree(
        &self,
        ctx: &Context,
        relation: &dyn Association,
        values: &[&(dyn Any + Send + Sync)],
    ) -> Result<ContainTree, RepoError> {
        let (flat, _) = self.flatten(relation, values)?;
        self.tree_of(ctx, self.meta(ctx)?, &flat)
    }
}

impl<D, E> JsonFor<D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    pub(crate) async fn models_json(
        &self,
        ctx: &Context,
        models: &[&(dyn Any + Send + Sync)],
    ) -> Result<Vec<Json>, RepoError> {
        let rows: Vec<&E::Model> = models
            .iter()
            .map(|m| m.downcast_ref::<E::Model>())
            .collect::<Option<_>>()
            .ok_or_else(|| {
                RepoError::from(DbErr::Custom(format!(
                    "{}: the row has an unexpected type",
                    <D as Dome>::dome_name()
                )))
            })?;
        let meta = self.meta(ctx)?;
        let ids: Vec<Key<D>> = rows.iter().filter_map(|m| row_key::<D>(m)).collect();
        let readability = self.row_readability(ctx, meta, ids).await?;
        let mut jsons = Vec::with_capacity(rows.len());
        for m in rows {
            jsons.push(Json::Object(
                self.row_json(ctx, meta, m, &readability).await?,
            ));
        }
        Ok(jsons)
    }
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

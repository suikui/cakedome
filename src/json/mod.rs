//! Turns rows into JSON that follows column permissions. Used by `Repo::to_json`, `RefBy` and
//! reference checks before saving. Output columns are those `ColumnAccess::can_read` allows, and
//! columns with `read_where` only for matching rows (`id` and `modified` are always shown). The
//! readable virtual fields follow the columns, computed per row; hidden ones are not computed.

mod contain;
mod target;

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, Condition, DbErr, QueryFilter, Value};
use serde_json::{Map, Value as Json};

use crate::association::util::IN_LIST_MAX;
use crate::association::{Association, Cardinality, primary_column, row_key};
use crate::context::Context;
use crate::dome::Dome;
use crate::key::{Key, RowId, RowKey};
use crate::marshal::to_json;
use crate::meta::{self, FieldKind, column_named, default_order};
use crate::policy::{Action, ColumnAccess, resolve};
use crate::registry::EntityMeta;
use crate::repo::{JoinJson, Loaded, RepoEntity, RepoError, registered, typed_decl_of};

/// The key of the display field string on target rows of an association. Not usable as a column or
/// association name.
pub const LABEL_KEY: &str = "_label";

/// The key of the join table row on target rows of a many-to-many.
pub const JOIN_DATA_KEY: &str = "_joinData";

pub(crate) use contain::loaded_to_json;
pub use contain::{ContainNode, ContainTree};
pub use contain::{default_contain_tree, trace};
pub use target::{DynColumn, NamedColumns, TargetOps, ops_of, target_ops};

#[async_trait]
pub(crate) trait JsonTarget: Send + Sync {
    /// Converts typed target rows to JSON. `values` holds, per parent row, an
    /// `Option<Loaded<Model>>` (belongsTo) or `Vec<Loaded<Model>>` (hasMany, many-to-many),
    /// type-erased. Returns, per parent row, an object or null (belongsTo) or an array; rows are
    /// `data_json`, the readable virtual fields and `_label` (without the foreign key column for
    /// hasMany).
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
pub struct Readability<D: Dome> {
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
pub struct JsonFor<D: Dome> {
    pub(crate) dome: Arc<D>,
}

fn label_string(value: &Json) -> String {
    match value {
        Json::String(s) => s.clone(),
        Json::Null => String::new(),
        other => other.to_string(),
    }
}

fn put_virtual(data: &mut Map<String, Json>, values: Vec<(&'static str, Json)>) {
    for (name, value) in values {
        data.insert(name.to_string(), value);
    }
}

impl<D, E> JsonFor<D>
where
    D: Dome<Entity = E>,
    E: RepoEntity,
{
    /// Creates one from the Dome `D` held by the registry.
    pub fn new(dome: Arc<D>) -> Self {
        Self { dome }
    }

    pub(crate) fn of(ctx: &Context) -> Result<Self, RepoError> {
        Ok(Self {
            dome: registered::<D>(ctx)?,
        })
    }

    pub(crate) fn meta<'a>(&self, ctx: &'a Context) -> Result<&'a EntityMeta, RepoError> {
        ctx.registry().registered_meta::<D>()
    }

    /// Resolves column access (`Dome::column_access`) for `models` and reads, per column with
    /// `read_where`, the ids of the rows that can read it.
    ///
    /// One query `primary key IN (ids) AND read_where` runs per column for every 30,000 rows,
    /// without permissions as the rows are already readable. No DB read when no column has
    /// `read_where`.
    pub async fn row_readability(
        &self,
        ctx: &Context,
        meta: &EntityMeta,
        models: &[E::Model],
    ) -> Result<Readability<D>, RepoError> {
        let ids: Vec<Key<D>> = models.iter().filter_map(row_key::<D>).collect();
        self.row_readability_of(ctx, meta, ids).await
    }

    pub(crate) async fn row_readability_of(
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
                        .all(ctx.repo_conn().await?.db())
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

    /// Returns the display field value as the `label`, or the id string if the field is unreadable
    /// at table level or for the row (so `_label` does not leak what the JSON hides).
    ///
    /// A virtual display field is computed here; its `value` error is returned.
    pub async fn row_label(
        &self,
        ctx: &Context,
        meta: &EntityMeta,
        model: &E::Model,
        id: &Key<D>,
        readability: &Readability<D>,
    ) -> Result<String, RepoError> {
        let mut values = Vec::new();
        if readability.column_readable(meta.display_field)
            && let Some(field) = ctx
                .registry()
                .virtual_values::<E>()
                .iter()
                .find(|v| v.name == meta.display_field)
        {
            values.push((field.name, field.json(ctx, model).await?));
        }
        Ok(self.label_from(meta, model, id, readability, &values))
    }

    /// `row_label` with the virtual fields of the row already computed in `values`.
    fn label_from(
        &self,
        meta: &EntityMeta,
        model: &E::Model,
        id: &Key<D>,
        readability: &Readability<D>,
        values: &[(&'static str, Json)],
    ) -> String {
        let key = || id.clone().into_row_id().to_string();
        if meta
            .virtual_fields
            .iter()
            .any(|v| v.name == meta.display_field)
        {
            return values
                .iter()
                .find(|(name, _)| *name == meta.display_field)
                .map_or_else(key, |(_, value)| label_string(value));
        }
        if column_named::<E>(meta.display_field).is_none() {
            return key();
        }
        if !readability.column_readable(meta.display_field)
            || !readability.row_readable(meta.display_field, id)
        {
            return key();
        }
        let map = to_json::<E>(&meta.fields, model, |f| f.name == meta.display_field);
        map.get(meta.display_field)
            .map(label_string)
            .unwrap_or_else(key)
    }

    /// Computes the readable virtual fields of a row, one after another in registration order;
    /// hidden ones are not computed. The first `value` error is returned.
    async fn virtual_values(
        &self,
        ctx: &Context,
        model: &E::Model,
        readability: &Readability<D>,
    ) -> Result<Vec<(&'static str, Json)>, RepoError> {
        let mut values = Vec::new();
        for field in ctx.registry().virtual_values::<E>() {
            if readability.column_readable(field.name) {
                values.push((field.name, field.json(ctx, model).await?));
            }
        }
        Ok(values)
    }

    // `data_json` of a row followed by its readable virtual fields.
    async fn row_json(
        &self,
        ctx: &Context,
        meta: &EntityMeta,
        model: &E::Model,
        readability: &Readability<D>,
    ) -> Result<Map<String, Json>, RepoError> {
        let mut data = self.data_json(meta, model, readability);
        put_virtual(
            &mut data,
            self.virtual_values(ctx, model, readability).await?,
        );
        Ok(data)
    }

    /// Returns the `data` of a row: columns readable at table level, and those with `read_where`
    /// only for matching rows (`readability`). `id` and `modified` are always included. Virtual
    /// fields are not included.
    pub fn data_json(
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

    /// Returns the JSON of target rows (`Loaded`): `data_json`, the readable virtual fields and
    /// `_label`, without `drop_column`, with lower levels of `tree` nested. Row-level column
    /// readability is resolved once for all rows; each virtual field is computed once per row,
    /// also when it is the display field, and its `value` error is returned.
    pub async fn loaded_rows(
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
        let readability = self.row_readability_of(ctx, meta, ids).await?;
        let mut datas: Vec<Map<String, Json>> = Vec::with_capacity(rows.len());
        for r in rows {
            let m = r.model();
            let mut data = self.data_json(meta, m, &readability);
            if let Some(column) = drop_column {
                data.remove(column);
            }
            let values = self.virtual_values(ctx, m, &readability).await?;
            let label = row_key::<D>(m)
                .map(|id| self.label_from(meta, m, &id, &readability, &values))
                .unwrap_or_default();
            put_virtual(&mut data, values);
            data.insert(LABEL_KEY.to_string(), Json::String(label));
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

    /// Converts `rows` to JSON in the shape of a get's `data` (no `_label` on top-level rows), with
    /// the readable virtual fields.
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
        let readability = self.row_readability_of(ctx, meta, ids).await?;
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

pub(crate) fn lookup_value(kind: &FieldKind, value: &Json) -> Option<Value> {
    match (kind, value) {
        (FieldKind::String { .. } | FieldKind::Text, Json::String(s)) => Some(s.clone().into()),
        (FieldKind::Integer, Json::Number(n)) => n
            .as_i64()
            .and_then(|v| <i32 as TryFrom<i64>>::try_from(v).ok())
            .map(Into::into),
        (FieldKind::BigInteger, Json::Number(n)) => n.as_i64().map(Into::into),
        (FieldKind::Uuid, Json::String(s)) => <uuid::Uuid as RowKey>::parse(s).map(Into::into),
        (FieldKind::Boolean, Json::Bool(b)) => Some((*b).into()),
        (FieldKind::Double, Json::Number(n)) => n.as_f64().map(Into::into),
        (FieldKind::Decimal { .. }, Json::String(_) | Json::Number(_)) => {
            crate::marshal::decimal_text(value)?
                .parse::<sea_orm::prelude::Decimal>()
                .ok()
                .map(Into::into)
        }
        _ => None,
    }
}

#[async_trait]
impl<D, E> JsonTarget for JsonFor<D>
where
    D: Dome<Entity = E>,
    E: RepoEntity,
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
    E: RepoEntity,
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
        let readability = self.row_readability_of(ctx, meta, ids).await?;
        let mut jsons = Vec::with_capacity(rows.len());
        for m in rows {
            jsons.push(Json::Object(
                self.row_json(ctx, meta, m, &readability).await?,
            ));
        }
        Ok(jsons)
    }

    /// Returns the id of the first row whose `column` equals `value`, used by `RefBy`.
    ///
    /// `None` if `can(View)` is false, the column is missing or the value does not fit the column
    /// type. Goes through `Repo::find()`, so `row_access` and soft delete apply, and only
    /// active rows for Activatable, in `default_order`.
    pub(crate) async fn lookup_id(
        &self,
        ctx: &Context,
        column: &str,
        value: &Json,
    ) -> Result<Option<RowId>, RepoError> {
        if !resolve::can(ctx, &*self.dome, Action::View).await? {
            return Ok(None);
        }
        let meta = self.meta(ctx)?;
        let (Some(col), Some(field)) = (
            column_named::<E>(column),
            meta.fields.iter().find(|f| f.name == column),
        ) else {
            return Ok(None);
        };
        let Some(sql_value) = lookup_value(&field.kind, value) else {
            return Ok(None);
        };
        let mut find = ctx
            .repo::<D>()
            .find()
            .for_association()
            .filter(col.eq(sql_value));
        if let Some(active) = meta::active_filter::<E>(meta) {
            find = find.filter(active);
        }
        for (column, order) in default_order::<E>(meta) {
            find = find.order_by(column, order);
        }
        let rows = find.limit(1).all().await?;
        Ok(rows.first().and_then(row_key::<D>).map(RowKey::into_row_id))
    }
}

pub(crate) fn json_join_of<'a, J: Dome>(
    ctx: &'a Context,
    models: &'a [&'a (dyn Any + Send + Sync)],
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<Json>, RepoError>> + Send + 'a>>
where
    J::Entity: RepoEntity,
{
    Box::pin(async move { JsonFor::<J>::of(ctx)?.models_json(ctx, models).await })
}

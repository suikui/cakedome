use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::Arc;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, Condition, EntityTrait, Value};
use serde_json::{Map, Value as Json};

use super::{ContainTree, JsonFor};
use crate::association::util::read_in;
use crate::association::{Association, primary_column, row_key};
use crate::context::Context;
use crate::dome::Dome;
use crate::key::{Key, RowId, RowKey};
use crate::meta::{FieldMeta, column_named};
use crate::policy::columns::{table_readable, table_writable};
use crate::policy::{Action, ColumnAccess};
use crate::repo::{Loaded, RepoError, load_related, registered, typed_decl_of};

/// Operations on the target of an association, run with the target Dome type.
#[async_trait]
pub trait TargetOps: Send + Sync {
    /// Registered name of the target (`Dome::dome_name`).
    fn name(&self) -> &'static str;

    /// The target's `Dome::can` (no authorization mark).
    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError>;

    /// The target's column access (`Dome::column_access`), type-erased.
    async fn column_access(&self, ctx: &Context) -> Result<Arc<dyn NamedColumns>, RepoError>;

    /// Reads target rows by id and returns their JSON, keyed by id.
    async fn rows_json(
        &self,
        ctx: &Context,
        ids: &[RowId],
        tree: &ContainTree,
    ) -> Result<HashMap<RowId, Map<String, Json>>, RepoError>;

    /// The target of `relation`, an association of this target (`target_ops::<T>`); `None` when it
    /// is not one.
    fn target_of(&self, relation: &dyn Association) -> Option<Arc<dyn TargetOps>>;

    /// The target's column `name` (`column_named`); `None` when there is none.
    fn column(&self, name: &str) -> Option<Box<dyn DynColumn>>;

    /// The paths of the target's `Dome::default_contain`, unchecked.
    fn default_contain(&self, ctx: &Context) -> Result<Vec<&'static str>, RepoError>;

    /// The target's `Dome::schema_refs`, checked against its registered associations: the
    /// association name by foreign key column.
    fn schema_refs(&self, ctx: &Context) -> Result<HashMap<&'static str, &'static str>, RepoError>;
}

/// Column access looked up by field (a type-erased `ColumnAccess`).
pub trait NamedColumns: Send + Sync {
    /// Whether the field is readable at table level (as `layer::table_readable`).
    fn table_readable(&self, f: &FieldMeta) -> bool;
    /// Whether the field is writable at table level (as `layer::table_writable`).
    fn table_writable(&self, f: &FieldMeta) -> bool;
    /// Whether the column or virtual field `name` is readable at table level
    /// (`ColumnAccess::can_read_named`).
    fn can_read_named(&self, name: &str) -> bool;
    /// The condition of rows where the field is readable (`ColumnAccess::read_scope_named`);
    /// `None` means all rows.
    fn read_scope(&self, f: &FieldMeta) -> Option<Condition>;
}

impl<E: EntityTrait> NamedColumns for ColumnAccess<E> {
    fn table_readable(&self, f: &FieldMeta) -> bool {
        table_readable(self, f)
    }

    fn table_writable(&self, f: &FieldMeta) -> bool {
        table_writable(self, f)
    }

    fn can_read_named(&self, name: &str) -> bool {
        ColumnAccess::can_read_named(self, name)
    }

    fn read_scope(&self, f: &FieldMeta) -> Option<Condition> {
        self.read_scope_named(f.name)
    }
}

/// A column with its type erased, building expressions as `ColumnTrait` does.
pub trait DynColumn: Send + Sync {
    /// The column qualified by its table (`Expr::col(c.as_column_ref())`).
    fn expr(&self) -> Expr;
    /// A value for the column, cast as `ColumnTrait::eq` and `is_in` cast it
    /// (`ColumnTrait::save_as`).
    fn value(&self, v: Value) -> Expr;
}

struct TypedColumn<C>(C);

impl<C: ColumnTrait> DynColumn for TypedColumn<C> {
    fn expr(&self) -> Expr {
        Expr::col(self.0.as_column_ref())
    }

    fn value(&self, v: Value) -> Expr {
        self.0.save_as(Expr::val(v))
    }
}

struct OpsFor<D>(PhantomData<fn() -> D>);

/// The operations of Dome `D`.
pub fn ops_of<D: Dome>() -> Arc<dyn TargetOps> {
    Arc::new(OpsFor::<D>(PhantomData))
}

/// The operations of the target of `relation`; `S` is the Dome that owns the association.
///
/// `None` when `S` is not the owner or the association has no typed contain.
pub fn target_ops<S: Dome>(relation: &dyn Association) -> Option<Arc<dyn TargetOps>> {
    typed_decl_of::<S>(relation).map(|d| d.target_ops())
}

#[async_trait]
impl<D: Dome> TargetOps for OpsFor<D> {
    fn name(&self) -> &'static str {
        <D as Dome>::dome_name()
    }

    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        ctx.repo::<D>().can(action).await
    }

    async fn column_access(&self, ctx: &Context) -> Result<Arc<dyn NamedColumns>, RepoError> {
        let access: Arc<dyn NamedColumns> = ctx.repo::<D>().column_access().await?;
        Ok(access)
    }

    async fn rows_json(
        &self,
        ctx: &Context,
        ids: &[RowId],
        tree: &ContainTree,
    ) -> Result<HashMap<RowId, Map<String, Json>>, RepoError> {
        let ids: Vec<Key<D>> = ids.iter().filter_map(Key::<D>::from_row_id).collect();
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let json = JsonFor::<D>::of(ctx)?;
        let meta = json.meta(ctx)?;
        let models = read_in::<D, _>(ctx, primary_column::<D>(), &ids, None, Vec::new()).await?;
        let loaded = if tree.nodes.is_empty() {
            models.into_iter().map(Loaded::from).collect()
        } else {
            load_related::<D>(ctx, &tree.names(), models).await?
        };
        let refs: Vec<&Loaded<_>> = loaded.iter().collect();
        let rows = json.loaded_rows(ctx, meta, &refs, None, tree).await?;
        Ok(loaded
            .iter()
            .zip(rows)
            .filter_map(|(l, row)| Some((row_key::<D>(l.model())?.into_row_id(), row)))
            .collect())
    }

    fn target_of(&self, relation: &dyn Association) -> Option<Arc<dyn TargetOps>> {
        target_ops::<D>(relation)
    }

    fn column(&self, name: &str) -> Option<Box<dyn DynColumn>> {
        let column = column_named::<D::Entity>(name)?;
        Some(Box::new(TypedColumn(column)))
    }

    fn default_contain(&self, ctx: &Context) -> Result<Vec<&'static str>, RepoError> {
        Ok(registered::<D>(ctx)?.default_contain(ctx))
    }

    fn schema_refs(&self, ctx: &Context) -> Result<HashMap<&'static str, &'static str>, RepoError> {
        let dome = registered::<D>(ctx)?;
        let meta = ctx.registry().registered_meta::<D>()?;
        dome.schema_refs(ctx).resolve(meta)
    }
}

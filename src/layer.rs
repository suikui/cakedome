//! Building blocks for layers on top of the ORM (such as a JSON API).
//! Unstable in 0.x; application code should use `Repo` and the like.

use std::sync::Arc;

use sea_orm::sea_query::SimpleExpr;
use sea_orm::{DbErr, EntityTrait, Value};
use serde_json::{Map, Value as Json};

use crate::association::Association;
use crate::context::Context;
use crate::defaults::DynamicDefault;
use crate::dome::{Dome, DomeConfig};
use crate::messages::Messages;
use crate::meta::FieldMeta;
use crate::policy::Action;
use crate::registry::{EntityMeta, Registry};
use crate::repo::RepoError;
use crate::schema::{Schema, build_schema};

pub use crate::association::reference::selectable;
pub use crate::association::util::{primary_column, read_in, row_key, target_id_from_json};
pub use crate::json::{
    ContainNode, ContainTree, DynColumn, JOIN_DATA_KEY, JsonFor, LABEL_KEY, NamedColumns,
    Readability, TargetOps, default_contain_tree, ops_of, target_ops, trace,
};
pub use crate::policy::columns::{table_readable, table_writable};
pub use crate::repo::contain_by_name::{NameTree, load_related};

/// Converts a JSON value to a value of the column's type.
///
/// The year of a date or datetime, in UTC, is 1 to 9999, and neither a string nor json may hold a
/// NUL character.
///
/// The error is (error code, message, values used in the message).
pub fn json_to_value(
    f: &FieldMeta,
    value: &Json,
    messages: &Messages,
) -> Result<Value, (&'static str, String, Map<String, Json>)> {
    crate::marshal::json_to_value(f, value, messages)
}

/// Returns the condition that the active flag is TRUE for an Activatable table, else `None`.
///
/// Used to leave inactive rows out of choices and reference targets.
pub fn active_filter<E: EntityTrait>(meta: &EntityMeta) -> Option<SimpleExpr> {
    crate::meta::active_filter::<E>(meta)
}

/// Returns the dynamic defaults (`default_from`) in registration order; empty if unregistered.
pub fn dynamic_defaults<E: EntityTrait>(
    registry: &Registry,
) -> Vec<(&'static str, Arc<dyn DynamicDefault>)> {
    registry.dynamic_defaults::<E>()
}

/// Returns the registered Dome `D` (the same `Arc` that `add` holds).
pub fn dome_of<D: Dome>(config: &DomeConfig<'_, D::Entity>) -> Arc<D> {
    config.dome_of::<D>()
}

/// What a layer answers with the schema: decides the action checked and whether a string primary
/// key is enterable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchemaUsage {
    /// Existing rows and lists; checks `can(View)`.
    Read,
    /// The form of a new row; checks `can(Add)` and makes a string primary key enterable.
    New,
    /// The response of an add; checks `can(Add)`.
    AfterAdd,
    /// The response of an update; checks `can(Edit)`.
    AfterEdit,
}

/// Builds the schema of `D` for a layer's response, with the top-level hasMany, hasOne and
/// many-to-many associations of `tree` as its `relations`.
///
/// Checks the action of `usage`. After an add or update `View` is not required, so someone who
/// may add or edit but not view gets no error after the save. Each top-level association is
/// looked up by name among the associations registered on `D` (`RepoError::Db` if it is not one)
/// and left out if it is not usable; lower levels of the tree are not used. The fields,
/// permissions and associations follow the Identity.
pub async fn schema_for_response<D: Dome>(
    ctx: &Context,
    usage: SchemaUsage,
    tree: &ContainTree,
) -> Result<Schema, RepoError> {
    let action = match usage {
        SchemaUsage::Read => Action::View,
        SchemaUsage::New | SchemaUsage::AfterAdd => Action::Add,
        SchemaUsage::AfterEdit => Action::Edit,
    };
    ctx.repo::<D>().check(action).await?;
    let meta = ctx.registry().registered_meta::<D>()?;
    let mut relations: Vec<Arc<dyn Association>> = Vec::new();
    for node in &tree.nodes {
        let name = node.relation.name();
        let relation = meta
            .relations
            .iter()
            .find(|r| r.name() == name)
            .ok_or_else(|| {
                RepoError::Db(DbErr::Custom(format!(
                    "{}: association {name} is not registered",
                    meta.name
                )))
            })?;
        if relation.usable(ctx).await? {
            relations.push(relation.clone());
        }
    }
    build_schema::<D>(ctx, usage == SchemaUsage::New, &relations).await
}

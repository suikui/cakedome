//! The `relations` part of a schema.

use super::field::{field_schemas, mark_references};
use super::permission::permissions_of;
use super::{EntityRef, NestedEntityInfo, NestedSchema, RelationSchema, ThroughRef};
use crate::association::{Association, AssociationType};
use crate::context::Context;
use crate::json::{TargetOps, target_ops};
use crate::registry::EntityMeta;
use crate::repo::{GuardedRepo, RepoError};

/// The result of `nested_schema`.
struct NestedSchemaParts {
    schema: NestedSchema,
    /// The first column of the default order (the order column, else the primary key).
    order_by: String,
}

/// Builds one entry of `relations` from the association and the registration of its target;
/// `None` when the target or the join table is not registered.
pub(super) async fn relation_schema<R: GuardedRepo>(
    ctx: &Context,
    owner: &EntityMeta,
    relation: &dyn Association,
) -> Result<Option<RelationSchema>, RepoError> {
    let info = relation.info();
    let name = relation.name().to_string();
    let target = relation.target();
    match relation.association_type() {
        AssociationType::ManyToOne => {
            let label = owner
                .fields
                .iter()
                .find(|f| f.name == info.foreign_key)
                .map(|f| f.label.clone())
                .unwrap_or_else(|| info.foreign_key.to_string());
            Ok(Some(RelationSchema::BelongsTo {
                name,
                label: relation.label().map(str::to_string).unwrap_or(label),
                field: info.foreign_key.to_string(),
                reference: EntityRef {
                    entity: target.to_string(),
                },
            }))
        }
        kind @ (AssociationType::OneToMany | AssociationType::OneToOne) => {
            let Some(ops) = target_ops::<R>(relation) else {
                return Ok(None);
            };
            let drops_order = kind == AssociationType::OneToMany;
            let Some(NestedSchemaParts { schema, order_by }) =
                nested_schema(ctx, &*ops, &[info.foreign_key], drops_order).await?
            else {
                return Ok(None);
            };
            let label = relation
                .label()
                .map(str::to_string)
                .unwrap_or_else(|| schema.entity.label.clone());
            let foreign_key = info.foreign_key.to_string();
            let reference = EntityRef {
                entity: target.to_string(),
            };
            Ok(Some(if kind == AssociationType::OneToMany {
                let first = relation.read_order(ctx).await?.into_iter().next();
                let order_by = first.map_or(order_by, |(column, _)| column.to_string());
                RelationSchema::HasMany {
                    name,
                    label,
                    foreign_key,
                    reference,
                    order_by,
                    schema,
                }
            } else {
                RelationSchema::HasOne {
                    name,
                    label,
                    foreign_key,
                    reference,
                    schema,
                }
            }))
        }
        AssociationType::ManyToMany => {
            let Some(target_meta) = ctx.registry().meta(target) else {
                return Ok(None);
            };
            let (Some(through), Some(target_foreign_key)) = (info.through, info.target_foreign_key)
            else {
                return Ok(None);
            };
            let Some(ops) = relation.join_ops() else {
                return Ok(None);
            };
            let Some(NestedSchemaParts {
                schema: join_schema,
                ..
            }) = nested_schema(ctx, &*ops, &[info.foreign_key, target_foreign_key], true).await?
            else {
                return Ok(None);
            };
            Ok(Some(RelationSchema::ManyToMany {
                name,
                label: relation
                    .label()
                    .map(str::to_string)
                    .unwrap_or_else(|| target_meta.label.clone()),
                reference: ThroughRef {
                    entity: target.to_string(),
                    through: through.to_string(),
                },
                join_schema,
            }))
        }
    }
}

/// The schema of `ops` as a child (hasMany, hasOne) or join table, without the `hidden` fields.
///
/// With `drops_order`, the order column is left out too: the order of hasMany children and join
/// rows is set by the application with `reorder`, not entered by the user. `None` when the target
/// is not registered.
async fn nested_schema(
    ctx: &Context,
    ops: &dyn TargetOps,
    hidden: &[&str],
    drops_order: bool,
) -> Result<Option<NestedSchemaParts>, RepoError> {
    let Some(meta) = ctx.registry().meta(ops.name()) else {
        return Ok(None);
    };
    let access = ops.columns(ctx).await?;
    let spec = &meta.spec;
    let drops_order = drops_order && spec.order_column.is_some();
    let mut fields = field_schemas(
        &meta.fields,
        |f| {
            !hidden.contains(&f.name)
                && !(drops_order && spec.order_column == Some(f.name))
                && access.table_readable(f)
        },
        |f| access.table_writable(f),
    );
    mark_references(ctx, meta, &mut fields).await?;
    // The first column of `meta::default_order`.
    let order_by = spec
        .order_column
        .filter(|order| meta.fields.iter().any(|f| f.name == *order))
        .or_else(|| meta.fields.iter().find(|f| f.primary_key).map(|f| f.name))
        .unwrap_or_default()
        .to_string();
    let schema = NestedSchema {
        entity: NestedEntityInfo {
            name: ops.name().to_string(),
            label: meta.label.clone(),
        },
        fields,
        permissions: permissions_of(ctx, ops, spec).await?,
    };
    Ok(Some(NestedSchemaParts { schema, order_by }))
}

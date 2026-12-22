//! The `belongs_to` and `relations` parts of a schema.

use super::field::{field_schemas, virtual_field_schemas};
use super::permission::permissions_of;
use super::{BelongsToSchema, FieldSchema, NestedEntityInfo, NestedSchema, RelationSchema};
use crate::association::{Association, AssociationType};
use crate::context::Context;
use crate::dome::Dome;
use crate::json::{TargetOps, target_ops};
use crate::registry::EntityMeta;
use crate::repo::RepoError;

/// Builds `belongs_to`: the usable belongsTo associations of `meta` whose foreign key is one of
/// `columns`, in registration order.
pub(super) async fn belongs_to_schemas(
    ctx: &Context,
    meta: &EntityMeta,
    columns: &[FieldSchema],
) -> Result<Vec<BelongsToSchema>, RepoError> {
    let mut schemas = Vec::new();
    for relation in &meta.relations {
        let Some(foreign_key) = relation.owner_foreign_key() else {
            continue;
        };
        if columns.iter().any(|f| f.name == foreign_key) && relation.usable(ctx).await? {
            schemas.push(BelongsToSchema {
                name: relation.name().to_string(),
                foreign_key: foreign_key.to_string(),
                target: relation.target().to_string(),
                binding_key: relation.binding_key().map(str::to_string),
            });
        }
    }
    Ok(schemas)
}

/// Builds one entry of `relations` from the association and the registration of its target;
/// `None` for a belongsTo, or when the target or the join table is not registered.
pub(super) async fn relation_schema<D: Dome>(
    ctx: &Context,
    relation: &dyn Association,
) -> Result<Option<RelationSchema>, RepoError> {
    let info = relation.info();
    let name = relation.name().to_string();
    let target = relation.target();
    match relation.association_type() {
        AssociationType::ManyToOne => Ok(None),
        kind @ (AssociationType::OneToMany | AssociationType::OneToOne) => {
            let Some(ops) = target_ops::<D>(relation) else {
                return Ok(None);
            };
            let Some(schema) = nested_schema(ctx, &*ops, &[info.foreign_key]).await? else {
                return Ok(None);
            };
            let foreign_key = info.foreign_key.to_string();
            let target = target.to_string();
            Ok(Some(if kind == AssociationType::OneToMany {
                RelationSchema::HasMany {
                    name,
                    foreign_key,
                    target,
                    schema,
                }
            } else {
                RelationSchema::HasOne {
                    name,
                    foreign_key,
                    target,
                    schema,
                }
            }))
        }
        AssociationType::ManyToMany => {
            if ctx.registry().meta(target).is_none() {
                return Ok(None);
            }
            let (Some(through), Some(target_foreign_key)) = (info.through, info.target_foreign_key)
            else {
                return Ok(None);
            };
            let Some(ops) = relation.join_ops() else {
                return Ok(None);
            };
            let Some(join_schema) =
                nested_schema(ctx, &*ops, &[info.foreign_key, target_foreign_key]).await?
            else {
                return Ok(None);
            };
            Ok(Some(RelationSchema::ManyToMany {
                name,
                target: target.to_string(),
                through: through.to_string(),
                join_schema,
            }))
        }
    }
}

/// The schema of `ops` as a child (hasMany, hasOne) or join table, without the `hidden` fields,
/// with its readable virtual fields after the columns. `None` when the target is not registered.
async fn nested_schema(
    ctx: &Context,
    ops: &dyn TargetOps,
    hidden: &[&str],
) -> Result<Option<NestedSchema>, RepoError> {
    let Some(meta) = ctx.registry().meta(ops.name()) else {
        return Ok(None);
    };
    let access = ops.column_access(ctx).await?;
    let mut fields = field_schemas(
        &meta.fields,
        |f| !hidden.contains(&f.name) && access.table_readable(f),
        |f| access.table_writable(f),
    );
    let belongs_to = belongs_to_schemas(ctx, meta, &fields).await?;
    fields.extend(virtual_field_schemas(&meta.virtual_fields, |name| {
        access.can_read_named(name)
    }));
    Ok(Some(NestedSchema {
        entity: NestedEntityInfo {
            name: ops.name().to_string(),
        },
        fields,
        belongs_to,
        permissions: permissions_of(ctx, ops, meta.lifecycle).await?,
    }))
}

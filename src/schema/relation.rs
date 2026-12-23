//! The `foreign_keys` and `relations` parts of a schema.

use super::{FieldSchema, ForeignKeySchema, JoinKeys, RelationSchema};
use crate::association::{Association, AssociationType, reference_check};
use crate::context::Context;
use crate::registry::EntityMeta;
use crate::repo::RepoError;

pub(super) async fn foreign_key_schemas(
    ctx: &Context,
    meta: &EntityMeta,
    fields: &[FieldSchema],
) -> Result<Vec<ForeignKeySchema>, RepoError> {
    let mut schemas = Vec::new();
    for field in fields {
        // The one a save checks. Another belongsTo on the column does not stand in for it.
        let checked = meta.relations.iter().find(|relation| {
            reference_check(relation.as_ref()).is_some_and(|c| c.foreign_key() == field.name)
        });
        let Some(relation) = checked else {
            continue;
        };
        // A belongsTo is usable if its foreign key is readable in every row and its target can be
        // viewed.
        if !relation.usable(ctx).await? {
            continue;
        }
        let target = relation.target();
        if let Some(target_column) = shown_column(ctx, target, relation.binding_key()).await? {
            schemas.push(ForeignKeySchema {
                column: field.name.clone(),
                target: target.to_string(),
                target_column,
            });
        }
    }
    Ok(schemas)
}

pub(super) async fn relation_schemas(
    ctx: &Context,
    meta: &EntityMeta,
) -> Result<Vec<RelationSchema>, RepoError> {
    let mut schemas = Vec::new();
    for relation in &meta.relations {
        if !relation.usable(ctx).await? {
            continue;
        }
        let info = relation.info();
        schemas.push(RelationSchema {
            name: relation.name().to_string(),
            kind: info.kind,
            association_type: relation.association_type(),
            target: relation.target().to_string(),
            through: info.through.map(str::to_string),
            join: join_keys(ctx, meta, relation.as_ref()).await?,
        });
    }
    Ok(schemas)
}

/// `None` if one of the columns may not be shown. An association of the application has none either:
/// the columns in its `info` need not mean anything.
async fn join_keys(
    ctx: &Context,
    meta: &EntityMeta,
    relation: &dyn Association,
) -> Result<Option<JoinKeys>, RepoError> {
    if relation.built_in().is_none() {
        return Ok(None);
    }
    let info = relation.info();
    let (source, target) = (meta.name.as_str(), relation.target());
    let foreign_key = Some(info.foreign_key);
    let (source_column, target_column) = match relation.association_type() {
        AssociationType::ManyToOne => (
            shown_column(ctx, source, foreign_key).await?,
            shown_column(ctx, target, info.binding_key).await?,
        ),
        AssociationType::OneToMany | AssociationType::OneToOne => (
            shown_column(ctx, source, info.binding_key).await?,
            shown_column(ctx, target, foreign_key).await?,
        ),
        AssociationType::ManyToMany => {
            let (Some(through), Some(_)) = (info.through, info.target_foreign_key) else {
                return Ok(None);
            };
            let columns = (
                shown_column(ctx, source, info.binding_key).await?,
                shown_column(ctx, through, foreign_key).await?,
                shown_column(ctx, through, info.target_foreign_key).await?,
                shown_column(ctx, target, info.target_binding_key).await?,
            );
            let (
                Some(source_column),
                Some(through_source_column),
                Some(through_target_column),
                Some(target_column),
            ) = columns
            else {
                return Ok(None);
            };
            return Ok(Some(JoinKeys::Through {
                source_column,
                through_source_column,
                through_target_column,
                target_column,
            }));
        }
    };
    Ok(source_column
        .zip(target_column)
        .map(|(source_column, target_column)| JoinKeys::Direct {
            source_column,
            target_column,
        }))
}

/// The name of `column` of the Dome `dome`, or of its primary key for `None`; `None` if the caller
/// may not know the column. A `read_where` hides values and not the name.
async fn shown_column(
    ctx: &Context,
    dome: &str,
    column: Option<&str>,
) -> Result<Option<String>, RepoError> {
    let registry = ctx.registry();
    let (Some(meta), Some(ops)) = (registry.meta(dome), registry.ops(dome)) else {
        return Ok(None);
    };
    let field = meta.fields.iter().find(|f| match column {
        Some(name) => f.name == name,
        None => f.primary_key,
    });
    let Some(field) = field else {
        return Ok(None);
    };
    let shown = !field.hidden && ops.table_readable(ctx, field).await?;
    Ok(shown.then(|| field.name.to_string()))
}

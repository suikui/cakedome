//! The field part of a schema.

use super::{FieldRef, FieldSchema};
use crate::context::Context;
use crate::meta::{FieldKind, FieldMeta};
use crate::registry::EntityMeta;
use crate::repo::RepoError;

/// Builds the schemas of `fields`.
///
/// - Hidden, internal (the soft-delete flag) and unreadable (`readable` false) fields are left
///   out.
/// - The primary key, managed fields and unwritable fields (`writable` false) are `readOnly`.
/// - `required` is a non-null field that is not `readOnly`.
/// - `maxLength` is set for strings, `precision` and `scale` for decimals.
pub fn field_schemas(
    fields: &[FieldMeta],
    readable: impl Fn(&FieldMeta) -> bool,
    writable: impl Fn(&FieldMeta) -> bool,
) -> Vec<FieldSchema> {
    field_schemas_for(false, fields, readable, writable)
}

/// `adding` (the schema of a new row) makes a string primary key enterable, as it is given by the
/// client; it stays `readOnly` on updates and in children.
pub(crate) fn field_schemas_for(
    adding: bool,
    fields: &[FieldMeta],
    readable: impl Fn(&FieldMeta) -> bool,
    writable: impl Fn(&FieldMeta) -> bool,
) -> Vec<FieldSchema> {
    fields
        .iter()
        .filter(|f| !f.hidden && !f.internal && readable(f))
        .map(|f| {
            let enterable_key =
                adding && f.primary_key && matches!(f.kind, FieldKind::String { .. });
            let read_only = (f.primary_key && !enterable_key) || f.managed || !writable(f);
            FieldSchema {
                name: f.name.to_string(),
                kind: f.kind.as_str(),
                label: f.label.clone(),
                required: !f.nullable && !read_only,
                nullable: f.nullable,
                read_only,
                max_length: match f.kind {
                    FieldKind::String { max_length } => Some(max_length),
                    _ => None,
                },
                precision: match f.kind {
                    FieldKind::Decimal { precision, .. } => Some(precision),
                    _ => None,
                },
                scale: match f.kind {
                    FieldKind::Decimal { scale, .. } => Some(scale),
                    _ => None,
                },
                reference: None,
            }
        })
        .collect()
}

/// Sets `ref` on the foreign key fields of usable belongsTo associations, whether the association
/// is contained or not.
pub(crate) async fn mark_references(
    ctx: &Context,
    meta: &EntityMeta,
    fields: &mut [FieldSchema],
) -> Result<(), RepoError> {
    for relation in &meta.relations {
        let Some(foreign_key) = relation.owner_foreign_key() else {
            continue;
        };
        // Choices return primary key values, so a `binding_key` association gets no `ref`.
        if relation.binding_key().is_some() {
            continue;
        }
        if !relation.usable(ctx).await? {
            continue;
        }
        if let Some(field) = fields.iter_mut().find(|f| f.name == foreign_key) {
            field.reference = Some(FieldRef {
                entity: relation.target().to_string(),
                relation: relation.name().to_string(),
            });
        }
    }
    Ok(())
}

//! The field part of a schema.

use std::collections::HashMap;

use super::{FieldRef, FieldSchema};
use crate::context::Context;
use crate::meta::{FieldKind, FieldMeta, VirtualFieldMeta, VirtualKind};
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

/// Builds the schemas of the virtual fields that are `readable`, in registration order. They are
/// `readOnly` and never `required`; the values are not computed.
pub(crate) fn virtual_field_schemas(
    fields: &[VirtualFieldMeta],
    readable: impl Fn(&str) -> bool,
) -> Vec<FieldSchema> {
    fields
        .iter()
        .filter(|v| readable(v.name))
        .map(|v| {
            let digits = match v.kind {
                VirtualKind::Decimal { precision, scale } => Some((precision, scale)),
                _ => None,
            };
            FieldSchema {
                name: v.name.to_string(),
                kind: v.kind.as_str(),
                label: v.label.clone(),
                required: false,
                nullable: v.nullable,
                read_only: true,
                max_length: None,
                precision: digits.map(|(precision, _)| precision),
                scale: digits.map(|(_, scale)| scale),
                reference: None,
            }
        })
        .collect()
}

/// Sets `ref` on each foreign key field from one belongsTo: the one `chosen` (association name by
/// column, from `Dome::schema_refs`), else the only one registered on the column. The association
/// must be usable and have no `binding_key`; otherwise the field gets no `ref`.
pub(crate) async fn mark_references(
    ctx: &Context,
    meta: &EntityMeta,
    chosen: &HashMap<&'static str, &'static str>,
    fields: &mut [FieldSchema],
) -> Result<(), RepoError> {
    for field in fields.iter_mut() {
        let column = field.name.as_str();
        let relation = match chosen.get(column) {
            Some(name) => meta.relations.iter().find(|r| r.name() == *name),
            None => {
                let mut on_column = meta
                    .relations
                    .iter()
                    .filter(|r| r.owner_foreign_key() == Some(column));
                match (on_column.next(), on_column.next()) {
                    (Some(only), None) => Some(only),
                    _ => None,
                }
            }
        };
        let Some(relation) = relation else {
            continue;
        };
        // Choices return primary key values, so a `binding_key` association gets no `ref`.
        if relation.binding_key().is_some() || !relation.usable(ctx).await? {
            continue;
        }
        field.reference = Some(FieldRef {
            entity: relation.target().to_string(),
            relation: relation.name().to_string(),
        });
    }
    Ok(())
}

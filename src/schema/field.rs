//! The field part of a schema.

use super::FieldSchema;
use crate::meta::{FieldKind, FieldMeta, VirtualFieldMeta};

/// Builds the schemas of `fields`.
///
/// - Hidden, internal (the soft-delete flag) and unreadable (`readable` false) fields are left
///   out.
/// - The primary key, managed fields and unwritable fields (`writable` false) are `read_only`.
pub fn field_schemas(
    fields: &[FieldMeta],
    readable: impl Fn(&FieldMeta) -> bool,
    writable: impl Fn(&FieldMeta) -> bool,
) -> Vec<FieldSchema> {
    field_schemas_for(false, fields, readable, writable)
}

/// `adding` (the schema of a new row) makes a string primary key enterable, as it is given by the
/// client; it stays `read_only` on updates and in children.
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
            FieldSchema {
                name: f.name.to_string(),
                column_type: f.column_type.clone(),
                nullable: f.nullable,
                read_only: (f.primary_key && !enterable_key) || f.managed || !writable(f),
                is_virtual: false,
            }
        })
        .collect()
}

/// Builds the schemas of the virtual fields that are `readable`, in registration order. They are
/// `read_only`; the values are not computed.
pub(crate) fn virtual_field_schemas(
    fields: &[VirtualFieldMeta],
    readable: impl Fn(&str) -> bool,
) -> Vec<FieldSchema> {
    fields
        .iter()
        .filter(|v| readable(v.name))
        .map(|v| FieldSchema {
            name: v.name.to_string(),
            column_type: v.column_type.clone(),
            nullable: v.nullable,
            read_only: true,
            is_virtual: true,
        })
        .collect()
}

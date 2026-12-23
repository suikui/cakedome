//! The `fields` part of a schema.

use sea_orm::EntityTrait;

use super::{FieldSchema, Permissions};
use crate::marshal::{WriteMode, takes_input};
use crate::policy::{ColumnAccess, table_readable, table_writable};
use crate::registry::EntityMeta;

pub(super) fn field_schemas<E: EntityTrait>(
    meta: &EntityMeta,
    access: &ColumnAccess<E>,
    permissions: Permissions,
) -> Vec<FieldSchema> {
    let columns = meta
        .fields
        .iter()
        .filter(|f| !f.hidden && !f.internal && table_readable(access, f))
        .map(|f| {
            let taken = |mode| takes_input(f, mode, table_writable(access, f));
            FieldSchema {
                name: f.name.to_string(),
                column_type: f.column_type.clone(),
                nullable: f.nullable,
                is_virtual: false,
                insertable: permissions.add && taken(WriteMode::Add),
                updatable: permissions.edit && taken(WriteMode::Edit),
            }
        });
    let virtual_fields = meta
        .virtual_fields
        .iter()
        .filter(|v| access.can_read_named(v.name))
        .map(|v| FieldSchema {
            name: v.name.to_string(),
            column_type: v.column_type.clone(),
            nullable: v.nullable,
            is_virtual: true,
            insertable: false,
            updatable: false,
        });
    columns
        .chain(virtual_fields)
        .filter(|f| permissions.view || f.insertable || f.updatable)
        .collect()
}

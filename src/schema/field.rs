//! The `fields` part of a schema.

use sea_orm::EntityTrait;

use super::{FieldSchema, Permissions};
use crate::marshal::{Samples, WriteMode, takes_input};
use crate::policy::ColumnAccess;
use crate::registry::EntityMeta;

pub(super) fn field_schemas<E: EntityTrait>(
    meta: &EntityMeta,
    samples: &Samples,
    access: &ColumnAccess<E>,
    permissions: Permissions,
) -> Vec<FieldSchema> {
    let columns = meta.fields.iter().filter(|f| access.shows(f)).map(|f| {
        let taken = |mode| takes_input(meta, f, mode, access.can_write_named(f.name));
        FieldSchema {
            name: f.json_key.to_string(),
            column_type: f.column_type.clone(),
            nullable: samples.is_nullable(f),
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

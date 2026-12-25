//! The checks of a declaration at registration. Each panics, so a misconfiguration surfaces at
//! startup.

use crate::key::KeyKind;
use crate::meta::FieldKind;
use crate::registry::EntityMeta;

/// Checks that the foreign key `column` of `holder` has the type of the column it refers to: the
/// `binding` column of `target`, or its primary key for `None`. `key` is the value type of the
/// association.
pub(super) fn check_foreign_key_type(
    holder: &EntityMeta,
    column: &str,
    target: &EntityMeta,
    binding: Option<&str>,
    key: KeyKind,
) {
    let table = &holder.name;
    let field = holder.column(column);
    let Some(binding) = binding else {
        if key_kind_of(field.kind) != Some(target.key) {
            panic!(
                "{table}.{column}: foreign key column type {} does not match the primary key type {} of the target",
                field.kind.as_str(),
                target.key.as_str()
            );
        }
        return;
    };
    let binding_field = target.column(binding);
    let Some(binding_kind) = key_kind_of(binding_field.kind) else {
        panic!(
            "{table}.{column}: bindingKey column {}.{binding} has type {}, which is not usable as a key (big_integer, integer, uuid, string)",
            target.name,
            binding_field.kind.as_str()
        );
    };
    if binding_kind != key {
        panic!(
            "{table}.{column}: association value type {} does not match bindingKey column {}.{binding} of type {}",
            key.as_str(),
            target.name,
            binding_kind.as_str()
        );
    }
    if key_kind_of(field.kind) != Some(binding_kind) {
        panic!(
            "{table}.{column}: foreign key column type {} does not match bindingKey column {}.{binding} of type {}",
            field.kind.as_str(),
            target.name,
            binding_kind.as_str()
        );
    }
}

fn key_kind_of(kind: FieldKind) -> Option<KeyKind> {
    match kind {
        FieldKind::BigInteger => Some(KeyKind::BigInteger),
        FieldKind::Integer => Some(KeyKind::Integer),
        FieldKind::Uuid => Some(KeyKind::Uuid),
        FieldKind::String { .. } => Some(KeyKind::String),
        _ => None,
    }
}

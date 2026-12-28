//! The checks of a declaration at registration. Each panics, so a misconfiguration surfaces at
//! startup.

use crate::key::KeyKind;
use crate::registry::EntityMeta;

/// Checks that the foreign key `column` of `holder` has the type of the column it refers to: the
/// `binding` column of `target`, or its primary key for `None`. `key` is the value type of the
/// association, which is that of the primary key without a `binding`.
pub(super) fn check_foreign_key_type(
    holder: &EntityMeta,
    column: &str,
    target: &EntityMeta,
    binding: Option<&str>,
    key: KeyKind,
) {
    let dome = &holder.name;
    let field = holder.column(column);
    let Some(binding) = binding else {
        if field.key_kind() != Some(key) {
            panic!(
                "{dome}.{column}: foreign key column type {} does not match the primary key type {} of the target",
                field.key_type_name(),
                key.as_str()
            );
        }
        return;
    };
    let binding_field = target.column(binding);
    let Some(binding_kind) = binding_field.key_kind() else {
        panic!(
            "{dome}.{column}: bindingKey column {}.{binding} has type {}, which is not usable as a key (big_integer, integer, big_unsigned, unsigned, uuid, string)",
            target.name,
            binding_field.key_type_name()
        );
    };
    if binding_kind != key {
        panic!(
            "{dome}.{column}: association value type {} does not match bindingKey column {}.{binding} of type {}",
            key.as_str(),
            target.name,
            binding_kind.as_str()
        );
    }
    if field.key_kind() != Some(binding_kind) {
        panic!(
            "{dome}.{column}: foreign key column type {} does not match bindingKey column {}.{binding} of type {}",
            field.key_type_name(),
            target.name,
            binding_kind.as_str()
        );
    }
}

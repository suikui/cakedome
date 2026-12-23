//! The checks of a declaration at registration. Each panics, so a misconfiguration surfaces at
//! startup.

use sea_orm::{EntityTrait, Iterable};

use super::Association;
use crate::dome::Dome;
use crate::key::KeyKind;
use crate::meta::FieldKind;
use crate::registry::{EntityMeta, Registry};

pub(super) fn require_target<'r>(
    a: &(impl Association + ?Sized),
    owner: &EntityMeta,
    registry: &'r Registry,
) -> &'r EntityMeta {
    let Some(target) = registry.meta(a.target()) else {
        panic!(
            "{}: association {}: target {} is not registered",
            owner.name,
            a.name(),
            a.target()
        );
    };
    target
}

/// `holder` is the entity with the foreign key column: the target, or the join table.
pub(super) fn require_foreign_key(
    owner: &EntityMeta,
    association: &str,
    holder: &EntityMeta,
    column: &str,
) {
    if holder.field(column).is_none() {
        panic!(
            "{}: association {association}: foreign key column {column} does not exist on {}",
            owner.name, holder.name
        );
    }
}

/// Checks that the foreign key `column` of `holder` has the type of the column it refers to: the
/// `binding` column of `target`, or its primary key for `None`. `key` is the value type of the
/// association.
///
/// A missing `column` is ignored (checked elsewhere).
pub(super) fn check_foreign_key_type(
    holder: &EntityMeta,
    column: &str,
    target: &EntityMeta,
    binding: Option<&str>,
    key: KeyKind,
) {
    let table = &holder.name;
    let field = holder.field(column);
    let Some(binding) = binding else {
        if let Some(field) = field
            && key_kind_of(field.kind) != Some(target.key)
        {
            panic!(
                "{table}.{column}: foreign key column type {} does not match the primary key type {} of the target",
                field.kind.as_str(),
                target.key.as_str()
            );
        }
        return;
    };
    let Some(binding_field) = target.field(binding) else {
        panic!(
            "{table}.{column}: bindingKey column {}.{binding} does not exist",
            target.name
        );
    };
    let Some(binding_kind) = key_kind_of(binding_field.kind) else {
        panic!(
            "{table}.{column}: bindingKey column {}.{binding} has type {}, which is not usable as a key (big_integer, uuid, string)",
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
    if let Some(field) = field
        && key_kind_of(field.kind) != Some(binding_kind)
    {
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
        FieldKind::Uuid => Some(KeyKind::Uuid),
        FieldKind::String { .. } => Some(KeyKind::String),
        _ => None,
    }
}

pub(super) fn require_single_key<D: Dome>(table: &str, name: &str, what: &str) {
    let mut keys = <<D::Entity as EntityTrait>::PrimaryKey as Iterable>::iter();
    if !matches!((keys.next(), keys.next()), (Some(_), None)) {
        panic!("{table}: the {what} of association {name} must have a single primary key column");
    }
}

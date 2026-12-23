//! The string columns used as keys, whose values are checked before they are written.

use std::any::TypeId;

use sea_orm::EntityTrait;

use super::{Entry, Registry};
use crate::association::AssociationType;
use crate::key::KeyKind;
use crate::meta::FieldKind;

#[derive(PartialEq, Eq)]
struct KeyColumn {
    entity: TypeId,
    name: &'static str,
    max_length: u32,
}

/// The string primary keys of a registry and the string columns its built-in associations join on.
#[derive(Default)]
pub(crate) struct StringKeys {
    columns: Vec<KeyColumn>,
}

impl StringKeys {
    /// Skips what `Registry::verify` reports: an unregistered target or join table and a missing
    /// column.
    pub(super) fn of(registry: &Registry) -> Self {
        let named = |name: &str| registry.entries.values().find(|e| e.meta.name == name);
        let mut keys = Self::default();
        for own in registry
            .order
            .iter()
            .filter_map(|id| registry.entries.get(id))
        {
            if own.meta.key == KeyKind::String {
                keys.add(own, None);
            }
            for relation in &own.meta.relations {
                if relation.built_in().is_none() {
                    continue;
                }
                let info = relation.info();
                let Some(target) = named(info.target) else {
                    continue;
                };
                match relation.association_type() {
                    AssociationType::ManyToOne => {
                        keys.add(own, Some(info.foreign_key));
                        keys.add(target, info.binding_key);
                    }
                    AssociationType::OneToMany | AssociationType::OneToOne => {
                        keys.add(target, Some(info.foreign_key));
                        keys.add(own, info.binding_key);
                    }
                    AssociationType::ManyToMany => {
                        let Some(through) = info.through.and_then(named) else {
                            continue;
                        };
                        keys.add(through, Some(info.foreign_key));
                        keys.add(own, info.binding_key);
                        if let Some(foreign_key) = info.target_foreign_key {
                            keys.add(through, Some(foreign_key));
                            keys.add(target, info.target_binding_key);
                        }
                    }
                }
            }
        }
        keys
    }

    /// Adds the column `name` (`None` is the primary key) once, if it is a string.
    fn add(&mut self, entry: &Entry, name: Option<&str>) {
        let field = match name {
            Some(name) => entry.meta.field(name),
            None => entry.meta.primary_field(),
        };
        let Some(field) = field else {
            return;
        };
        let FieldKind::String { max_length } = field.kind else {
            return;
        };
        let column = KeyColumn {
            entity: entry.dome_type.entity,
            name: field.name,
            max_length,
        };
        if !self.columns.contains(&column) {
            self.columns.push(column);
        }
    }

    /// The string key columns of `E`, with their lengths in characters.
    pub(crate) fn columns_of<E: EntityTrait>(&self) -> impl Iterator<Item = (&'static str, u32)> {
        self.columns
            .iter()
            .filter(|c| c.entity == TypeId::of::<E>())
            .map(|c| (c.name, c.max_length))
    }
}

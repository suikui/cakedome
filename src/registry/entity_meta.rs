//! `EntityMeta`, the static information of an entity, and how it is built and changed.
//!
//! Only `EntityMeta::new` builds it and only the `set_*` methods change it, which keeps the
//! `managed` and `internal` marks of the fields in line with the managed columns.

use std::collections::HashSet;
use std::sync::Arc;

use sea_orm::EntityTrait;
use serde_json::Value;

use crate::association::{Association, ReferenceCheck};
use crate::key::KeyKind;
use crate::meta::{
    FieldKind, FieldMeta, Lifecycle, VirtualFieldMeta, check_value_types, fields_of,
};

/// Static information of an entity, built at registration and the same for every caller.
///
/// `DomeConfig` sets it during registration (`Dome::initialize`); it is read-only afterwards.
#[derive(Debug, Clone)]
pub struct EntityMeta {
    /// The name of the Dome (`Dome::dome_name`), by default the table name. `Registry::meta` finds
    /// an entity by it.
    pub name: String,
    /// The kind of the primary key.
    pub key: KeyKind,
    /// How rows are deleted (`DomeConfig::hard_delete`, `soft_deleted_when_false`,
    /// `soft_deleted_when_true`); defaults to `HardDelete`.
    pub lifecycle: Lifecycle,
    /// The creation time column, filled by the Repo (`DomeConfig::created_column`).
    pub created_column: Option<&'static str>,
    /// The update time column, filled by the Repo (`DomeConfig::modified_column`).
    pub modified_column: Option<&'static str>,
    /// The order column, first in the default order (`DomeConfig::order_column`).
    pub order_column: Option<&'static str>,
    /// Groups of columns that must be unique, checked before saving like DB UNIQUE indexes
    /// (`DomeConfig::unique`). A string primary key is one.
    pub uniques: Vec<Vec<&'static str>>,
    /// The fields, built from column definitions and adjusted by `DomeConfig`.
    pub fields: Vec<FieldMeta>,
    /// The registered associations, in registration order.
    pub relations: Vec<Arc<dyn Association>>,
    /// The virtual fields (`DomeConfig::virtual_field`), in registration order. They are not in
    /// `fields`.
    pub virtual_fields: Vec<VirtualFieldMeta>,
}

impl EntityMeta {
    /// Builds the meta from the column definitions, with no managed column.
    ///
    /// Panics if a column type is unsupported or does not fit the Rust type.
    pub(crate) fn new<E: EntityTrait>(name: &str, key: KeyKind) -> Self {
        let name = name.to_string();
        let fields = fields_of::<E>();
        check_value_types::<E>(&name, &fields);
        EntityMeta {
            name,
            key,
            lifecycle: Lifecycle::HardDelete,
            created_column: None,
            modified_column: None,
            order_column: None,
            uniques: Vec::new(),
            fields,
            relations: Vec::new(),
            virtual_fields: Vec::new(),
        }
    }

    pub(crate) fn field(&self, name: &str) -> Option<&FieldMeta> {
        self.fields.iter().find(|f| f.name == name)
    }

    /// Like `field`, for the name of a typed column.
    pub(crate) fn column(&self, name: &str) -> &FieldMeta {
        self.field(name).expect("the column is in fields_of")
    }

    pub(crate) fn primary_field(&self) -> Option<&FieldMeta> {
        self.fields.iter().find(|f| f.primary_key)
    }

    /// The belongsTo that a save checks for each foreign key: the first one registered on it.
    pub(crate) fn checked_references(
        &self,
    ) -> impl Iterator<Item = (&dyn Association, &dyn ReferenceCheck)> {
        let mut seen = HashSet::new();
        self.relations.iter().filter_map(move |relation| {
            let check = relation.reference_check()?;
            seen.insert(check.foreign_key())
                .then_some((relation.as_ref(), check))
        })
    }

    pub(crate) fn checked_reference(
        &self,
        foreign_key: &str,
    ) -> Option<(&dyn Association, &dyn ReferenceCheck)> {
        self.checked_references()
            .find(|(_, check)| check.foreign_key() == foreign_key)
    }

    /// Sets the lifecycle; panics if its flag column is not Boolean.
    pub(crate) fn set_lifecycle(&mut self, lifecycle: Lifecycle) {
        if let Some(column) = lifecycle.flag_column() {
            self.check_kind(column, "flag", "Boolean", |k| k == FieldKind::Boolean);
        }
        self.lifecycle = lifecycle;
        self.mark_managed();
    }

    /// Sets the creation time column; panics if it is not DateTime or NaiveDateTime.
    pub(crate) fn set_created_column(&mut self, column: &'static str) {
        self.check_time(column, "created");
        self.created_column = Some(column);
        self.mark_managed();
    }

    /// Sets the update time column; panics if it is not DateTime or NaiveDateTime.
    pub(crate) fn set_modified_column(&mut self, column: &'static str) {
        self.check_time(column, "modified");
        self.modified_column = Some(column);
        self.mark_managed();
    }

    /// Sets the order column, of any type.
    pub(crate) fn set_order_column(&mut self, column: &'static str) {
        self.order_column = Some(self.column(column).name);
    }

    pub(crate) fn add_unique(&mut self, group: Vec<&'static str>) {
        if !group.is_empty() && !self.uniques.contains(&group) {
            self.uniques.push(group);
        }
    }

    fn check_time(&self, column: &'static str, role: &str) {
        self.check_kind(column, role, "DateTime or NaiveDateTime", |k| {
            matches!(k, FieldKind::DateTime | FieldKind::NaiveDateTime)
        });
    }

    fn check_kind(
        &self,
        column: &'static str,
        role: &str,
        expected: &str,
        fits: impl Fn(FieldKind) -> bool,
    ) {
        if !fits(self.column(column).kind) {
            panic!(
                "{}: the {role} column {column} must be {expected}",
                self.name
            );
        }
    }

    // Rebuilt from the current settings so that a replaced flag or time column keeps no mark.
    fn mark_managed(&mut self) {
        let flag = self.lifecycle.flag_column();
        for field in &mut self.fields {
            let name = Some(field.name);
            field.internal = flag == name;
            field.managed =
                field.internal || self.created_column == name || self.modified_column == name;
        }
    }

    pub(crate) fn set_default(&mut self, column: &'static str, value: Value) {
        self.field_mut(column).default = Some(value);
    }

    /// Panics if the primary key has several columns, which the key type does not rule out in an
    /// Entity written by hand. A row would be looked up by the first column alone.
    pub(crate) fn verify_primary_key(&self) {
        let keys = self.fields.iter().filter(|f| f.primary_key);
        let keys: Vec<&str> = keys.map(|f| f.name).collect();
        if keys.len() > 1 {
            panic!(
                "{}: the primary key has {} columns ({}) and must have one",
                self.name,
                keys.len(),
                keys.join(", ")
            );
        }
    }

    /// Panics if a column has a default that no save would use.
    pub(crate) fn verify_defaults(&self) {
        for field in self.fields.iter().filter(|f| f.default.is_some()) {
            let reason = if field.primary_key {
                "is the primary key"
            } else if field.managed {
                "is set by cakedome"
            } else {
                continue;
            };
            panic!(
                "{}: column {} {reason} and takes no default",
                self.name, field.name
            );
        }
    }

    pub(crate) fn field_mut(&mut self, column: &'static str) -> &mut FieldMeta {
        self.fields
            .iter_mut()
            .find(|m| m.name == column)
            .expect("the column is in fields_of")
    }
}

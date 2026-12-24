//! `EntityMeta`, the static information of an entity, and how it is built and changed.
//!
//! Only `EntityMeta::new` builds it and only the `set_*` methods change it, which keeps the
//! `managed` and `internal` marks of the fields in line with the managed columns.

use std::sync::Arc;

use sea_orm::EntityTrait;
use serde_json::Value;

use crate::association::Association;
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
    /// How rows are deleted (`DomeConfig::hard_delete`, `soft_delete`); defaults to `HardDelete`.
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

    pub(crate) fn primary_field(&self) -> Option<&FieldMeta> {
        self.fields.iter().find(|f| f.primary_key)
    }

    /// Sets the lifecycle; panics if its flag column is not Boolean.
    pub(crate) fn set_lifecycle(&mut self, lifecycle: Lifecycle) {
        if let Some(column) = lifecycle.flag_column() {
            self.check_kind(column, "flag", "Boolean", |k| k == FieldKind::Boolean);
        }
        self.lifecycle = lifecycle;
        self.mark_managed();
    }

    /// Sets the creation time column; panics if it is not DateTime.
    pub(crate) fn set_created_column(&mut self, column: &'static str) {
        self.check_kind(column, "created", "DateTime", |k| k == FieldKind::DateTime);
        self.created_column = Some(column);
        self.mark_managed();
    }

    /// Sets the update time column; panics if it is not DateTime.
    pub(crate) fn set_modified_column(&mut self, column: &'static str) {
        self.check_kind(column, "modified", "DateTime", |k| k == FieldKind::DateTime);
        self.modified_column = Some(column);
        self.mark_managed();
    }

    /// Sets the order column, of any type.
    pub(crate) fn set_order_column(&mut self, column: &'static str) {
        assert!(self.field(column).is_some(), "the column is in fields_of");
        self.order_column = Some(column);
    }

    pub(crate) fn add_unique(&mut self, group: Vec<&'static str>) {
        if !group.is_empty() && !self.uniques.contains(&group) {
            self.uniques.push(group);
        }
    }

    fn check_kind(
        &self,
        column: &'static str,
        role: &str,
        expected: &str,
        fits: impl Fn(FieldKind) -> bool,
    ) {
        let field = self.field(column).expect("the column is in fields_of");
        if !fits(field.kind) {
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

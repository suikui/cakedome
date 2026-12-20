//! `EntityMeta`, the static information of an entity, and how it is built and changed.
//!
//! Only `EntityMeta::new` builds it and only the `set_*` methods change it, which keeps the
//! `managed` and `internal` marks of the fields in line with the managed columns.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use sea_orm::{EntityTrait, IdenStatic, Iterable, PrimaryKeyToColumn};
use serde_json::Value;

use crate::association::Association;
use crate::json::LABEL_KEY;
use crate::key::KeyKind;
use crate::meta::{
    FieldKind, FieldMeta, Lifecycle, VirtualFieldMeta, check_value_types, fields_of,
};

#[derive(Clone, Default)]
struct Extensions(HashMap<TypeId, Arc<dyn Any + Send + Sync>>);

impl fmt::Debug for Extensions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Extensions({})", self.0.len())
    }
}

/// Static information of an entity, built at registration and independent of Identity.
///
/// `DomeConfig` sets it during registration (`Dome::initialize`); it is read-only afterwards.
/// Applications attach per-entity data by type (`DomeConfig::extension`,
/// `Registry::set_extension`) and can read it by name (`Registry::extension::<T>("orders")`,
/// `EntityMeta::extension`).
#[derive(Debug, Clone)]
pub struct EntityMeta {
    /// The table name (such as `"customers"`), used to find an entity by name.
    pub name: String,
    /// The display name; defaults to the entity label dictionary given to `Registry::new`, else the
    /// table name.
    pub label: String,
    /// The kind of the primary key.
    pub key: KeyKind,
    /// How rows are deleted (`DomeConfig::hard_delete`, `soft_delete`, `activatable`); defaults to
    /// `HardDelete`.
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
    /// Groups of columns that raise a warning on a duplicate row, without blocking the save
    /// (`DomeConfig::warn_duplicate`).
    pub warn_duplicates: Vec<Vec<&'static str>>,
    /// The fields, built from column definitions and adjusted by `DomeConfig`.
    pub fields: Vec<FieldMeta>,
    /// The registered associations, in registration order.
    pub relations: Vec<Arc<dyn Association>>,
    /// The virtual fields (`DomeConfig::virtual_field`), in registration order. They are not in
    /// `fields`.
    pub virtual_fields: Vec<VirtualFieldMeta>,
    /// The column or virtual field used for the `label` of choices and associations; defaults to
    /// the primary key. `DomeConfig::display_field` sets it.
    pub display_field: &'static str,
    /// Whether the entity is exposed to generic layers (such as a JSON API); false for tables
    /// registered only for associations. Set with `DomeConfig::api`.
    pub api: bool,
    /// Writable during registration only.
    extensions: Extensions,
}

impl EntityMeta {
    /// Builds the meta from the column definitions and dictionaries, with no managed column.
    ///
    /// Panics if a column type is unsupported or does not fit the Rust type, or a column is named
    /// `_label`.
    pub(crate) fn new<E: EntityTrait>(
        name: &str,
        key: KeyKind,
        entity_labels: &HashMap<String, String>,
        labels: &HashMap<String, String>,
    ) -> Self {
        let name = name.to_string();
        let mut fields = fields_of::<E>();
        if fields.iter().any(|f| f.name == LABEL_KEY) {
            panic!("{name}: column name {LABEL_KEY} is reserved");
        }
        check_value_types::<E>(&name, &fields);
        for field in &mut fields {
            if let Some(label) = labels.get(field.name) {
                field.label = label.clone();
            }
        }
        let label = entity_labels
            .get(&name)
            .cloned()
            .unwrap_or_else(|| name.clone());
        EntityMeta {
            name,
            label,
            key,
            lifecycle: Lifecycle::HardDelete,
            created_column: None,
            modified_column: None,
            order_column: None,
            uniques: Vec::new(),
            warn_duplicates: Vec::new(),
            fields,
            relations: Vec::new(),
            virtual_fields: Vec::new(),
            display_field: primary_key_of::<E>(),
            api: true,
            extensions: Extensions::default(),
        }
    }

    /// Returns the extension of type `T`, if set.
    pub fn extension<T: Any + Send + Sync>(&self) -> Option<&T> {
        self.extensions
            .0
            .get(&TypeId::of::<T>())
            .and_then(|v| v.downcast_ref::<T>())
    }

    pub(crate) fn set_extension<T: Any + Send + Sync>(&mut self, value: T) {
        self.extensions.0.insert(TypeId::of::<T>(), Arc::new(value));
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
        assert!(
            self.fields.iter().any(|f| f.name == column),
            "the column is in fields_of"
        );
        self.order_column = Some(column);
    }

    pub(crate) fn add_unique(&mut self, group: Vec<&'static str>) {
        if !group.is_empty() && !self.uniques.contains(&group) {
            self.uniques.push(group);
        }
    }

    pub(crate) fn add_warn_duplicate(&mut self, group: Vec<&'static str>) {
        if !group.is_empty() && !self.warn_duplicates.contains(&group) {
            self.warn_duplicates.push(group);
        }
    }

    fn check_kind(
        &self,
        column: &'static str,
        role: &str,
        expected: &str,
        fits: impl Fn(FieldKind) -> bool,
    ) {
        let field = self
            .fields
            .iter()
            .find(|f| f.name == column)
            .expect("the column is in fields_of");
        if !fits(field.kind) {
            panic!(
                "{}: the {role} column {column} must be {expected}",
                self.name
            );
        }
    }

    // Rebuilt from the current settings so that a replaced flag or time column keeps no mark.
    fn mark_managed(&mut self) {
        let soft = match self.lifecycle {
            Lifecycle::SoftDelete(column) => Some(column),
            Lifecycle::HardDelete | Lifecycle::Activatable(_) => None,
        };
        for field in &mut self.fields {
            let name = Some(field.name);
            field.internal = soft == name;
            field.managed =
                field.internal || self.created_column == name || self.modified_column == name;
        }
    }

    pub(crate) fn set_label(&mut self, column: &'static str, label: &str) {
        self.field_mut(column).label = label.to_string();
    }

    pub(crate) fn set_default(&mut self, column: &'static str, value: Value) {
        self.field_mut(column).default = Some(value);
    }

    pub(crate) fn set_display_field(&mut self, column: &'static str) {
        self.display_field = column;
    }

    pub(crate) fn field_mut(&mut self, column: &'static str) -> &mut FieldMeta {
        self.fields
            .iter_mut()
            .find(|m| m.name == column)
            .expect("the column is in fields_of")
    }

    /// Puts back a field edited by a `FieldConfig` closure.
    pub(crate) fn replace_field(&mut self, column: &'static str, field: FieldMeta) {
        *self.field_mut(column) = field;
    }
}

fn primary_key_of<E: EntityTrait>() -> &'static str {
    E::PrimaryKey::iter()
        .next()
        .expect("the entity has a primary key")
        .into_column()
        .as_str()
}

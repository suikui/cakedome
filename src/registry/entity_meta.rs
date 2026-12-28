//! `EntityMeta`, the static information of an entity, and how it is built and changed.
//!
//! Only `EntityMeta::new` builds it and only the `set_*` methods change it, which keeps the
//! `managed` marks of the fields in line with the managed columns.

use std::collections::HashSet;
use std::sync::Arc;

use sea_orm::sea_query::ArrayType;
use sea_orm::{IdenStatic, Iterable, PrimaryKeyToColumn};
use serde_json::Value;

use crate::association::{Association, ReferenceCheck};
use crate::dome::DomeEntity;
use crate::key::KeyKind;
use crate::meta::{FieldMeta, Lifecycle, VirtualFieldMeta, fields_of};

/// Static information of an entity, built at registration and the same for every caller.
///
/// `DomeConfig` sets it during registration (`Dome::initialize`); it is read-only afterwards.
#[derive(Debug, Clone)]
pub struct EntityMeta {
    /// The name of the Dome (`Dome::dome_name`), by default the table name. `Registry::meta` finds
    /// an entity by it.
    pub name: String,
    /// The kind of each primary key column, in the order of the key.
    pub key: Vec<KeyKind>,
    /// The names of those columns.
    primary_key: Vec<&'static str>,
    /// How rows are deleted (`DomeConfig::hard_delete`, `soft_deleted_when_false`,
    /// `soft_deleted_when_true`, `soft_deleted_at`); defaults to `HardDelete`.
    pub lifecycle: Lifecycle,
    /// The creation time column, filled by the Repo (`DomeConfig::created_column`).
    pub created_column: Option<&'static str>,
    /// The update time column, filled by the Repo (`DomeConfig::modified_column`).
    pub modified_column: Option<&'static str>,
    /// The order column, first in the default order (`DomeConfig::order_column`).
    pub order_column: Option<&'static str>,
    /// Groups of columns that must be unique, checked before saving like DB UNIQUE indexes
    /// (`DomeConfig::unique`). A string primary key is one, and so is a primary key of several
    /// columns.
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
    pub(crate) fn new<E: DomeEntity>(name: &str, key: Vec<KeyKind>) -> Self {
        EntityMeta {
            name: name.to_string(),
            key,
            primary_key: E::PrimaryKey::iter()
                .map(|key| key.into_column().as_str())
                .collect(),
            lifecycle: Lifecycle::HardDelete,
            created_column: None,
            modified_column: None,
            order_column: None,
            uniques: Vec::new(),
            fields: fields_of::<E>(),
            relations: Vec::new(),
            virtual_fields: Vec::new(),
        }
    }

    pub(crate) fn field(&self, name: &str) -> Option<&FieldMeta> {
        self.fields.iter().find(|f| f.name == name)
    }

    pub(crate) fn relation(&self, name: &str) -> Option<&Arc<dyn Association>> {
        self.relations.iter().find(|r| r.name() == name)
    }

    /// Like `field`, for the name of a typed column.
    pub(crate) fn column(&self, name: &str) -> &FieldMeta {
        self.field(name).expect("the column is in fields_of")
    }

    /// The names of the primary key columns, in the order of the key.
    pub(crate) fn primary_key(&self) -> &[&'static str] {
        &self.primary_key
    }

    /// The primary key columns, in the order of the key.
    pub(crate) fn primary_fields(&self) -> impl Iterator<Item = &FieldMeta> {
        self.primary_key.iter().map(|name| self.column(name))
    }

    /// The belongsTo that a save checks for each foreign key: the first one registered on it.
    pub(crate) fn checked_references(&self) -> impl Iterator<Item = &dyn ReferenceCheck> {
        let mut seen = HashSet::new();
        self.relations.iter().filter_map(move |relation| {
            let check = relation.reference_check()?;
            seen.insert(check.foreign_key()).then_some(check)
        })
    }

    pub(crate) fn checked_reference(&self, foreign_key: &str) -> Option<&dyn ReferenceCheck> {
        self.checked_references()
            .find(|check| check.foreign_key() == foreign_key)
    }

    /// Sets the lifecycle; panics if its flag column is not Boolean, or if its column for the time
    /// of the delete is not DateTime or NaiveDateTime or allows no NULL.
    pub(crate) fn set_lifecycle(&mut self, lifecycle: Lifecycle) {
        match lifecycle {
            Lifecycle::HardDelete => {}
            Lifecycle::SoftDelete { column, .. } => {
                self.check_type(column, "flag", "Boolean", &[ArrayType::Bool]);
            }
            Lifecycle::SoftDeletedAt { column } => {
                self.check_time(column, "soft delete");
                if !self.column(column).nullable {
                    panic!(
                        "{}: the soft delete column {column} must allow NULL, which marks a row \
                         that is not deleted",
                        self.name
                    );
                }
            }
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
        let types = [
            ArrayType::ChronoDateTime,
            ArrayType::ChronoDateTimeUtc,
            ArrayType::ChronoDateTimeWithTimeZone,
        ];
        self.check_type(column, role, "DateTime or NaiveDateTime", &types);
    }

    fn check_type(&self, column: &'static str, role: &str, expected: &str, types: &[ArrayType]) {
        if !self.column(column).is_one_of(types) {
            panic!(
                "{}: the {role} column {column} must be {expected}",
                self.name
            );
        }
    }

    // Rebuilt from the current settings so that a replaced flag or time column keeps no mark.
    fn mark_managed(&mut self) {
        let managed = [
            self.lifecycle.flag_column(),
            self.created_column,
            self.modified_column,
        ];
        for field in &mut self.fields {
            field.managed = managed.contains(&Some(field.name));
        }
    }

    pub(crate) fn set_default(&mut self, column: &'static str, value: Value) {
        self.field_mut(column).default = Some(value);
    }

    /// Panics if the type of the primary key is for another number of columns than it has, which only
    /// an Entity written by hand can get wrong.
    pub(crate) fn verify_primary_key(&self) {
        let (columns, types) = (self.primary_key.len(), self.key.len());
        if columns != types {
            panic!(
                "{}: the primary key has {columns} columns ({}), but the key type is for {types}",
                self.name,
                self.primary_key.join(", ")
            );
        }
    }

    /// Panics if one column has two of the times that cakedome sets: an update would change the
    /// creation time, or delete the row.
    pub(crate) fn verify_managed_times(&self) {
        let deleted = match self.lifecycle {
            Lifecycle::SoftDeletedAt { column } => Some(column),
            Lifecycle::HardDelete | Lifecycle::SoftDelete { .. } => None,
        };
        let (created, modified) = (self.created_column, self.modified_column);
        for (role, column, other_role, other) in [
            ("created", created, "modified", modified),
            ("created", created, "soft delete", deleted),
            ("modified", modified, "soft delete", deleted),
        ] {
            if let Some(column) = column
                && Some(column) == other
            {
                panic!(
                    "{}: column {column} cannot be both the {role} and the {other_role} column",
                    self.name
                );
            }
        }
    }

    /// Fails, with the message for the developer, if no save would use the default of `field`.
    pub(crate) fn check_takes_default(&self, field: &FieldMeta) -> Result<(), String> {
        let (dome, name) = (&self.name, field.name);
        if field.primary_key {
            Err(format!(
                "{dome}: column {name} is the primary key and takes no default"
            ))
        } else if field.managed {
            Err(format!(
                "{dome}: column {name} is set by cakedome and takes no default"
            ))
        } else if !field.deserialized {
            Err(format!(
                "{dome}.{name}: the Deserialize of the Model skips this column, so it takes no default"
            ))
        } else {
            Ok(())
        }
    }

    pub(crate) fn field_mut(&mut self, column: &'static str) -> &mut FieldMeta {
        self.fields
            .iter_mut()
            .find(|m| m.name == column)
            .expect("the column is in fields_of")
    }
}

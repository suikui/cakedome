//! Per-column access (`ColumnAccess`, returned by `Dome::column_access`).
//!
//! Columns are held by name so the value can be carried across `.await` without requiring
//! `Entity::Column` to be `Send + Sync`.

use std::collections::HashMap;
use std::marker::PhantomData;

use sea_orm::{Condition, EntityTrait, IdenStatic};

use crate::dome::{VirtualField, VirtualType};
use crate::meta::{FieldMeta, column_named};

mod sealed {
    pub trait Sealed<E, K> {}
}

/// A field of the Entity `E` that can be read: one of its columns or one of its virtual fields.
///
/// Accepted by `ColumnAccess::hide` and `ColumnAccess::can_read`. `K` tells the two apart and is
/// inferred. A field of another Entity fails to compile. Sealed: cannot be implemented outside
/// cakedome.
pub trait ReadField<E: EntityTrait, K>: sealed::Sealed<E, K> {
    #[doc(hidden)]
    fn field_name(&self) -> &'static str;
}

#[doc(hidden)]
pub enum ColumnMark {}

#[doc(hidden)]
pub enum VirtualMark {}

impl<E: EntityTrait> sealed::Sealed<E, ColumnMark> for <E as EntityTrait>::Column {}

impl<E: EntityTrait> ReadField<E, ColumnMark> for <E as EntityTrait>::Column {
    fn field_name(&self) -> &'static str {
        self.as_str()
    }
}

impl<E: EntityTrait, T: VirtualType> sealed::Sealed<E, VirtualMark> for VirtualField<E, T> {}

impl<E: EntityTrait, T: VirtualType> ReadField<E, VirtualMark> for VirtualField<E, T> {
    fn field_name(&self) -> &'static str {
        self.name()
    }
}

#[derive(Clone, Debug)]
struct Rule {
    readable: bool,
    writable: bool,
    read_where: Option<Condition>,
}

impl Default for Rule {
    fn default() -> Self {
        Self {
            readable: true,
            writable: true,
            read_where: None,
        }
    }
}

/// The columns the viewer can read and write (table level) and the conditions that hide a column
/// per row. Returned in one call by `Dome::column_access`.
///
/// Unrestricted columns are readable and writable. Start from `all()` and add restrictions:
///
/// ```text
/// Ok(ColumnAccess::all().hide(Column::CreditLimit).read_only(Column::Note))
/// ```
///
/// Restrictions on the same column combine (two `read_where` calls are ANDed).
pub struct ColumnAccess<E: EntityTrait> {
    rules: HashMap<String, Rule>,
    _entity: PhantomData<fn() -> E>,
}

impl<E: EntityTrait> Clone for ColumnAccess<E> {
    fn clone(&self) -> Self {
        Self {
            rules: self.rules.clone(),
            _entity: PhantomData,
        }
    }
}

impl<E: EntityTrait> std::fmt::Debug for ColumnAccess<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ColumnAccess")
            .field("rules", &self.rules)
            .finish()
    }
}

impl<E: EntityTrait> ColumnAccess<E> {
    /// Returns an access that allows reading and writing every column.
    pub fn all() -> Self {
        Self {
            rules: HashMap::new(),
            _entity: PhantomData,
        }
    }

    fn rule_mut(&mut self, column: E::Column) -> &mut Rule {
        self.rule_named(column.as_str())
    }

    fn rule_named(&mut self, name: &str) -> &mut Rule {
        self.rules.entry(name.to_string()).or_default()
    }

    /// Makes a column or virtual field unreadable and unwritable (absent from JSON output and the
    /// schema; `unknown` on input). A hidden virtual field is not computed.
    pub fn hide<K>(mut self, field: impl ReadField<E, K>) -> Self {
        let rule = self.rule_named(field.field_name());
        rule.readable = false;
        rule.writable = false;
        self
    }

    /// Makes `column` readable but not writable (neither `insertable` nor `updatable` in the schema,
    /// `read_only` on input).
    pub fn read_only(mut self, column: E::Column) -> Self {
        self.rule_mut(column).writable = false;
        self
    }

    /// Makes `column` readable only in rows matching `condition`.
    ///
    /// The condition (SQL) applies to JSON output, not to the filters and orders of a `Find`. A
    /// column hidden at table level stays unreadable.
    pub fn read_where(mut self, column: E::Column, condition: Condition) -> Self {
        let rule = self.rule_mut(column);
        rule.read_where = Some(match rule.read_where.take() {
            Some(old) => Condition::all().add(old).add(condition),
            None => condition,
        });
        self
    }

    /// Returns whether a column or virtual field is readable at table level.
    pub fn can_read<K>(&self, field: impl ReadField<E, K>) -> bool {
        self.can_read_named(field.field_name())
    }

    /// Returns whether `column` is writable.
    pub fn can_write(&self, column: E::Column) -> bool {
        self.can_write_named(column.as_str())
    }

    /// Returns the condition of rows where `column` is readable; `None` means all rows.
    pub fn read_scope(&self, column: E::Column) -> Option<Condition> {
        self.read_scope_named(column.as_str())
    }

    /// Like `can_read`, by column or virtual field name.
    pub fn can_read_named(&self, name: &str) -> bool {
        self.rules.get(name).is_none_or(|r| r.readable)
    }

    /// Like `can_write`, by column name.
    pub fn can_write_named(&self, name: &str) -> bool {
        self.rules.get(name).is_none_or(|r| r.writable)
    }

    /// Like `read_scope`, by column name.
    pub fn read_scope_named(&self, name: &str) -> Option<Condition> {
        self.rules.get(name).and_then(|r| r.read_where.clone())
    }
}

/// Returns whether the field is readable at table level, reading a resolved `ColumnAccess`.
pub(crate) fn table_readable<E: EntityTrait>(access: &ColumnAccess<E>, f: &FieldMeta) -> bool {
    column_named::<E>(f.name).is_some() && access.can_read_named(f.name)
}

/// Returns whether the field is writable at table level, reading a resolved `ColumnAccess`.
pub(crate) fn table_writable<E: EntityTrait>(access: &ColumnAccess<E>, f: &FieldMeta) -> bool {
    column_named::<E>(f.name).is_some() && access.can_write_named(f.name)
}

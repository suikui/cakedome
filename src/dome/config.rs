//! `DomeConfig`, the registration settings of an entity.

use std::marker::PhantomData;
use std::sync::Arc;

use sea_orm::{EntityTrait, IdenStatic};
use serde_json::Value;

use super::DomeEntity;
use super::virtual_field::{TypedVirtual, VirtualField, VirtualFieldConfig, VirtualType};
use crate::association::Declaration;
use crate::json::JOIN_DATA_KEY;
use crate::meta::Lifecycle;
use crate::registry::{EntityMeta, Entry, Registry};

// What `check_name` checks a name for.
const ASSOCIATION: &str = "association";
const VIRTUAL_FIELD: &str = "virtual field";

/// Settings of a registered entity, returned by `Registry::add` and received by `Dome::initialize`.
/// Methods chain.
///
/// Takes columns and associations by their `E` types and changes `EntityMeta` through its `set_*`
/// methods.
pub struct DomeConfig<'a, E: EntityTrait> {
    registry: &'a mut Registry,
    _entity: PhantomData<fn() -> E>,
}

impl<'a, E: EntityTrait> DomeConfig<'a, E> {
    pub(crate) fn new(registry: &'a mut Registry) -> Self {
        Self {
            registry,
            _entity: PhantomData,
        }
    }
}

impl<E: EntityTrait> DomeConfig<'_, E> {
    fn meta(&mut self) -> &mut EntityMeta {
        &mut self.entry().meta
    }

    fn entry(&mut self) -> &mut Entry {
        self.registry.entry_mut::<E>()
    }

    /// Makes `column` the soft-delete flag managed by the Repo (`Lifecycle::SoftDelete`).
    ///
    /// For a column that is true while the row is in use and false once it is deleted, such as
    /// `is_active`; `soft_deleted_when_true` is for the opposite. Make the column NOT NULL: a row
    /// with NULL counts neither as active nor as deleted.
    ///
    /// This, `soft_deleted_when_true`, `soft_deleted_at` and `hard_delete` set the lifecycle, and the
    /// last call wins; the column of an earlier call is no longer managed. Panics if the column is
    /// not Boolean. A column of another entity fails to compile.
    ///
    /// ```rust
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/doctest/domes.rs"));
    /// # fn main() {
    /// let mut registry = Registry::new();
    /// registry
    ///     .add(CustomersDome)
    ///     .soft_deleted_when_false(customers::Column::IsActive);
    /// assert_eq!(
    ///     registry.meta_of::<customers::Entity>().unwrap().lifecycle,
    ///     Lifecycle::SoftDelete {
    ///         column: "is_active",
    ///         deleted: false,
    ///     }
    /// );
    /// # }
    /// ```
    ///
    /// ```compile_fail,E0308
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/doctest/domes.rs"));
    /// # fn main() {
    /// let mut registry = Registry::new();
    /// registry
    ///     .add(CustomersDome)
    ///     .soft_deleted_when_false(orders::Column::IsActive);
    /// # }
    /// ```
    pub fn soft_deleted_when_false(self, column: E::Column) -> Self {
        self.soft_delete(column, false)
    }

    /// Makes `column` the soft-delete flag, for a column that is true in a deleted row, such as
    /// `is_deleted`. Otherwise the same as `soft_deleted_when_false`.
    pub fn soft_deleted_when_true(self, column: E::Column) -> Self {
        self.soft_delete(column, true)
    }

    /// Makes `column` the time of the delete, such as `deleted_at`, managed by the Repo
    /// (`Lifecycle::SoftDeletedAt`).
    ///
    /// A delete sets it to the current UTC time and a restore sets it back to NULL. Reads take only
    /// the rows with NULL, unless `Find::with_deleted` or `only_deleted` asks for the others.
    ///
    /// Sets the lifecycle like `soft_deleted_when_false`, `soft_deleted_when_true` and `hard_delete`,
    /// and the last call wins. Panics if the column is not DateTime or NaiveDateTime, or does not
    /// allow NULL; `Registry::verify` panics if it is not an `Option` in the Model.
    pub fn soft_deleted_at(mut self, column: E::Column) -> Self {
        self.meta().set_lifecycle(Lifecycle::SoftDeletedAt {
            column: column.as_str(),
        });
        self
    }

    fn soft_delete(mut self, column: E::Column, deleted: bool) -> Self {
        self.meta().set_lifecycle(Lifecycle::SoftDelete {
            column: column.as_str(),
            deleted,
        });
        self
    }

    /// Makes deletes physical (`Lifecycle::HardDelete`, the default), so no soft-delete column is
    /// managed.
    ///
    /// Sets the lifecycle like `soft_deleted_when_false`, `soft_deleted_when_true` and
    /// `soft_deleted_at`.
    pub fn hard_delete(mut self) -> Self {
        self.meta().set_lifecycle(Lifecycle::HardDelete);
        self
    }

    /// Sets the creation time column, filled by the Repo on insert. A value that the caller or
    /// `before_save` sets is saved instead, cut to microseconds, also on update. Panics if it is not
    /// DateTime or NaiveDateTime; the last call wins.
    ///
    /// A NaiveDateTime column gets the UTC time. For a table that keeps local time, do not name the
    /// column here; set it in `before_save`.
    pub fn created_column(mut self, column: E::Column) -> Self {
        self.meta().set_created_column(column.as_str());
        self
    }

    /// Sets the update time column, filled by the Repo unless the caller changes it or `before_save`
    /// sets it; such a value is cut to microseconds. Panics if it is not DateTime or NaiveDateTime;
    /// the last call wins.
    ///
    /// A NaiveDateTime column gets the UTC time. For a table that keeps local time, do not name the
    /// column here; set it in `before_save`. `touch`, `delete` and `restore` do not call
    /// `before_save`, so a column named here would get UTC from them.
    pub fn modified_column(mut self, column: E::Column) -> Self {
        self.meta().set_modified_column(column.as_str());
        self
    }

    /// Sets the order column, first in the default order (ascending), then the primary key. Any
    /// column the database can sort will do; its values are the app's, and cakedome never fills
    /// or renumbers them. The last call wins.
    pub fn order_column(mut self, column: E::Column) -> Self {
        self.meta().set_order_column(column.as_str());
        self
    }

    /// Adds a group of columns that must be unique (like a DB UNIQUE index), checked before saving.
    ///
    /// A duplicate becomes a `unique` validation error on the first column. Rows the caller may not
    /// see count. Soft-deleted ones do not, unless the group has the whole primary key: leave them
    /// out of the index too, or index every row to keep a deleted value from being used again, which
    /// a save then reports as `Duplicate`. The soft-delete flag need not be in the group; with it,
    /// the check is the same. A creation or update time in the group is compared as the value that
    /// save writes. Groups add up; an empty group or one already added is ignored.
    ///
    /// A group is not checked on an insert that leaves one of its columns to a default of the
    /// database, whose value is not known before the write. A duplicate is then saved, or is a
    /// `Duplicate` where the database has a unique index.
    ///
    /// Leave generated columns out. An update or restore that changes one is checked with its old
    /// value, so a free value can be refused and a duplicate missed. Name the columns it is computed
    /// from instead, and put the unique index on the generated one.
    pub fn unique(mut self, columns: impl IntoIterator<Item = E::Column>) -> Self {
        let group = columns.into_iter().map(|c| c.as_str()).collect();
        self.meta().add_unique(group);
        self
    }

    /// Sets the default (JSON) of a column that an add leaves out, whether through `Repo::patch` or
    /// from code (`NotSet`). `before_save` sees it.
    ///
    /// It is read like an input, by the `Deserialize` of the Model: an enum takes the name that
    /// serde gives the choice. `Registry::verify` panics on one that is refused.
    ///
    /// `Registry::verify` does not know the database. A default that is over a limit of MySQL only,
    /// which are the length of a `TEXT` or `BLOB` and the range of a `TIMESTAMP`, passes it there, and each
    /// `patch` and insert that uses the default is then a `Validation` error.
    ///
    /// `Repo::insert` also fills a column that the caller cannot write (`column_access`) or that is
    /// `hidden`. `Repo::patch` still refuses an input for either. In an ActiveModel, a value for a
    /// column that the caller cannot write is `Forbidden`, and one for a column that is only `hidden`
    /// is saved instead of the default, as for any other column.
    ///
    /// A column with a DB default in the Entity (`#[sea_orm(default_value = ..)]`) needs none: an add
    /// may leave it out.
    ///
    /// `Registry::verify` also panics on a default for the primary key, a creation or update time
    /// or the soft-delete flag, which would not be used, and for a column that the `Deserialize` of
    /// the Model skips.
    pub fn default(mut self, column: E::Column, default: Value) -> Self {
        self.meta().set_default(column.as_str(), default);
        self
    }

    /// Gives a value of `column`, as JSON, that passes the `Deserialize` of the column. The last
    /// call wins.
    ///
    /// The Model is always read as a whole, so `Repo::patch` puts a sample in place of each column
    /// that the input leaves out. cakedome finds one by itself for most types, but not where the
    /// `Deserialize` takes one form only, as with `#[serde(deserialize_with = "..")]` for a postal
    /// code: `Registry::verify` then panics, naming the column, until the Dome gives an example.
    ///
    /// The example is never saved and is not a default (`DomeConfig::default`).
    ///
    /// ```text
    /// .json_example(shops::Column::PostalCode, json!("100-0001"))
    /// ```
    pub fn json_example(mut self, column: E::Column, json: Value) -> Self {
        self.meta().field_mut(column.as_str()).example = Some(json);
        self
    }

    /// Hides a column, such as a password hash, from every user: it is not in the JSON of a row, the
    /// schema or what observers get, and `Repo::patch` refuses it as `unknown`. The code of the
    /// application reads it from the Model and writes it in an ActiveModel like any other column.
    ///
    /// `#[serde(skip)]` on the field of the Model also keeps a column out of the JSON, but the
    /// schema still has it and `Repo::patch` answers `read_only`.
    pub fn hidden(mut self, column: E::Column) -> Self {
        self.meta().field_mut(column.as_str()).hidden = true;
        self
    }

    /// Registers an association: a typed declaration (`BelongsToOf` / `HasManyOf` / `HasOneOf` /
    /// `ManyToManyOf`).
    ///
    /// A declaration of another entity than `E` fails to compile. Panics, naming the association,
    /// if the name is empty, has a `.` in it, which separates the names of a path such as that of
    /// `Find::contain_path`, is reserved (`_joinData`) or equals a column or its JSON key, a
    /// registered virtual field or a registered association. `Registry::verify` checks that targets
    /// and join tables are registered and that the type of each foreign key fits the column it refers
    /// to.
    ///
    /// ```text
    /// .association(Self::CUSTOMER)
    /// ```
    ///
    /// ```compile_fail,E0271
    /// # include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/doctest/domes.rs"));
    /// # fn main() {
    /// const CUSTOMER: BelongsToOf<OrdersDome, CustomersDome> =
    ///     BelongsToOf::new("customer", orders::Column::CustomerId);
    /// let mut registry = Registry::new();
    /// registry.add(CustomersDome).association(CUSTOMER);
    /// # }
    /// ```
    pub fn association<A: Declaration<E>>(mut self, association: A) -> Self {
        self.check_name(ASSOCIATION, association.name());
        self.meta().relations.push(Arc::new(association));
        self
    }

    /// Panics if `name`, for a new association or virtual field (`kind`), is reserved or taken, or if
    /// no path could give that of an association.
    fn check_name(&mut self, kind: &str, name: &str) {
        let meta = self.meta();
        if kind == ASSOCIATION && name.is_empty() {
            panic!("{}: {kind} name is empty", meta.name);
        }
        let mut columns = meta.fields.iter();
        let mistake = if name == JOIN_DATA_KEY {
            "is reserved"
        } else if kind == ASSOCIATION && name.contains('.') {
            "has a dot in it, which separates the names of a path"
        } else if columns.any(|f| f.name == name || f.json_key == name) {
            "is the same as a column name"
        } else if meta.relation(name).is_some() {
            if kind == ASSOCIATION {
                "is duplicated"
            } else {
                "is the same as an association name"
            }
        } else if meta.virtual_fields.iter().any(|v| v.name == name) {
            if kind == VIRTUAL_FIELD {
                "is duplicated"
            } else {
                "is the same as a virtual field name"
            }
        } else {
            return;
        };
        panic!("{}: {kind} name {name} {mistake}", meta.name);
    }
}

impl<E: DomeEntity> DomeConfig<'_, E> {
    /// Registers a virtual field: a value computed per row by the `value` function, output in JSON
    /// and shown read-only in the schema after the columns, in registration order. `configure`
    /// receives a `VirtualFieldConfig` and returns it.
    ///
    /// A field of another entity than `E` fails to compile.
    ///
    /// The JSON is what the `Serialize` of the value type writes.
    ///
    /// Panics, naming the field, if the name is reserved (`_joinData`) or equals a column or its
    /// JSON key, a registered association or a registered virtual field, or if there is no `value`.
    ///
    /// ```text
    /// .virtual_field(Self::FULL_NAME, |f| f.value(full_name))
    /// ```
    pub fn virtual_field<T: VirtualType>(
        mut self,
        field: VirtualField<E, T>,
        configure: impl FnOnce(VirtualFieldConfig<E, T>) -> VirtualFieldConfig<E, T>,
    ) -> Self {
        let name = field.name();
        self.check_name(VIRTUAL_FIELD, name);
        let entry = self.entry();
        let (meta, typed) = configure(VirtualFieldConfig::new()).build(&entry.meta.name, name);
        entry.meta.virtual_fields.push(meta);
        entry
            .virtual_values
            .downcast_mut::<Vec<TypedVirtual<E>>>()
            .expect("set by Registry::add for the entity")
            .push(typed);
        self
    }
}

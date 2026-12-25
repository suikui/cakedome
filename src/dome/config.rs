//! `DomeConfig`, the registration settings of an entity.

use std::marker::PhantomData;
use std::sync::Arc;

use sea_orm::{EntityTrait, IdenStatic};
use serde_json::Value;

use super::DomeEntity;
use super::virtual_field::{TypedVirtual, VirtualField, VirtualFieldConfig, VirtualType};
use crate::association::{Association, Declaration};
use crate::json::JOIN_DATA_KEY;
use crate::meta::{Lifecycle, column_named};
use crate::registry::{EntityMeta, Entry, Registry};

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
    /// This, `soft_deleted_when_true` and `hard_delete` set the lifecycle, and the last call wins;
    /// the flag of an earlier call is no longer managed. Panics if the column is not Boolean. A
    /// column of another entity fails to compile.
    ///
    /// ```rust
    /// # mod customers {
    /// #     use sea_orm::entity::prelude::*;
    /// #     #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    /// #     #[sea_orm(table_name = "customers")]
    /// #     pub struct Model {
    /// #         #[sea_orm(primary_key)]
    /// #         pub id: i64,
    /// #         pub is_active: bool,
    /// #     }
    /// #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    /// #     pub enum Relation {}
    /// #     impl ActiveModelBehavior for ActiveModel {}
    /// # }
    /// # use cakedome::prelude::*;
    /// # struct CustomersDome;
    /// # #[async_trait]
    /// # impl Dome for CustomersDome {
    /// #     type Entity = customers::Entity;
    /// #     async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
    /// #         Ok(true)
    /// #     }
    /// # }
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
    /// ```
    ///
    /// ```compile_fail,E0308
    /// # mod customers {
    /// #     use sea_orm::entity::prelude::*;
    /// #     #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    /// #     #[sea_orm(table_name = "customers")]
    /// #     pub struct Model {
    /// #         #[sea_orm(primary_key)]
    /// #         pub id: i64,
    /// #         pub is_active: bool,
    /// #     }
    /// #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    /// #     pub enum Relation {}
    /// #     impl ActiveModelBehavior for ActiveModel {}
    /// # }
    /// # mod orders {
    /// #     use sea_orm::entity::prelude::*;
    /// #     #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    /// #     #[sea_orm(table_name = "orders")]
    /// #     pub struct Model {
    /// #         #[sea_orm(primary_key)]
    /// #         pub id: i64,
    /// #         pub is_active: bool,
    /// #     }
    /// #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    /// #     pub enum Relation {}
    /// #     impl ActiveModelBehavior for ActiveModel {}
    /// # }
    /// # use cakedome::prelude::*;
    /// # struct CustomersDome;
    /// # #[async_trait]
    /// # impl Dome for CustomersDome {
    /// #     type Entity = customers::Entity;
    /// #     async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
    /// #         Ok(true)
    /// #     }
    /// # }
    /// let mut registry = Registry::new();
    /// registry
    ///     .add(CustomersDome)
    ///     .soft_deleted_when_false(orders::Column::IsActive);
    /// ```
    pub fn soft_deleted_when_false(self, column: E::Column) -> Self {
        self.soft_delete(column, false)
    }

    /// Makes `column` the soft-delete flag, for a column that is true in a deleted row, such as
    /// `is_deleted`. Otherwise the same as `soft_deleted_when_false`.
    pub fn soft_deleted_when_true(self, column: E::Column) -> Self {
        self.soft_delete(column, true)
    }

    fn soft_delete(mut self, column: E::Column, deleted: bool) -> Self {
        self.meta().set_lifecycle(Lifecycle::SoftDelete {
            column: column.as_str(),
            deleted,
        });
        self
    }

    /// Makes deletes physical (`Lifecycle::HardDelete`, the default), so no flag is managed.
    ///
    /// Sets the lifecycle like `soft_deleted_when_false` and `soft_deleted_when_true`.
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
    /// see count. Soft-deleted ones do not, unless the group has the primary key: leave them out of
    /// the index too, or index every row to keep a deleted value from being used again, which a
    /// save then reports as `Duplicate`. The soft-delete flag need not be in the group; with it, the
    /// check is the same. A creation or update time in the group is compared as the value that save
    /// writes. Groups add up; an empty group or one already added is ignored.
    pub fn unique(mut self, columns: impl IntoIterator<Item = E::Column>) -> Self {
        let group = columns.into_iter().map(|c| c.as_str()).collect();
        self.meta().add_unique(group);
        self
    }

    /// Sets the default (JSON) of a column that an add leaves out, whether through `Repo::patch` or
    /// from code (`NotSet`). `before_save` sees it.
    ///
    /// Only for a column the caller can write (`column_access`): fill any other one in
    /// `before_save` or with a DB default. A default that does not fit the column makes the add fail
    /// with `Validation`. `Registry::verify` panics on one for the primary key, a creation or update
    /// time or the soft-delete flag, which would not be used.
    pub fn default(mut self, column: E::Column, default: Value) -> Self {
        self.meta().set_default(column.as_str(), default);
        self
    }

    /// Hides a column, such as a password hash, from every user: it is not in the JSON of a row, the
    /// schema or what observers get, and `Repo::patch` refuses it as `unknown`. The code of the
    /// application reads it from the Model and writes it in an ActiveModel like any other column.
    pub fn hidden(mut self, column: E::Column) -> Self {
        self.meta().field_mut(column.as_str()).hidden = true;
        self
    }

    /// Registers an association: a typed declaration (`BelongsToOf` / `HasManyOf` / `HasOneOf` /
    /// `ManyToManyOf`).
    ///
    /// A declaration of another entity than `E` fails to compile. Panics, naming the association,
    /// if the name is reserved (`_joinData`) or equals a column, registered virtual field or
    /// registered association.
    /// `Registry::verify` checks that targets and join tables are registered and that the type of
    /// each foreign key fits the column it refers to.
    ///
    /// ```text
    /// .association(Self::CUSTOMER)
    /// ```
    ///
    /// ```compile_fail,E0271
    /// # mod customers {
    /// #     use sea_orm::entity::prelude::*;
    /// #     #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    /// #     #[sea_orm(table_name = "customers")]
    /// #     pub struct Model {
    /// #         #[sea_orm(primary_key)]
    /// #         pub id: i64,
    /// #     }
    /// #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    /// #     pub enum Relation {}
    /// #     impl ActiveModelBehavior for ActiveModel {}
    /// # }
    /// # mod orders {
    /// #     use sea_orm::entity::prelude::*;
    /// #     #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    /// #     #[sea_orm(table_name = "orders")]
    /// #     pub struct Model {
    /// #         #[sea_orm(primary_key)]
    /// #         pub id: i64,
    /// #         pub customer_id: i64,
    /// #     }
    /// #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    /// #     pub enum Relation {}
    /// #     impl ActiveModelBehavior for ActiveModel {}
    /// # }
    /// # use cakedome::prelude::*;
    /// # struct CustomersDome;
    /// # #[async_trait]
    /// # impl Dome for CustomersDome {
    /// #     type Entity = customers::Entity;
    /// #     async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
    /// #         Ok(true)
    /// #     }
    /// # }
    /// # struct OrdersDome;
    /// # #[async_trait]
    /// # impl Dome for OrdersDome {
    /// #     type Entity = orders::Entity;
    /// #     async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
    /// #         Ok(true)
    /// #     }
    /// # }
    /// const CUSTOMER: BelongsToOf<OrdersDome, CustomersDome> =
    ///     BelongsToOf::new("customer", orders::Column::CustomerId);
    /// let mut registry = Registry::new();
    /// registry.add(CustomersDome).association(CUSTOMER);
    /// ```
    pub fn association<A: Declaration<E>>(mut self, association: A) -> Self {
        let name = association.name();
        self.check_association_name(name);
        let association: Arc<dyn Association> = Arc::new(association);
        let meta = self.meta();
        let table = meta.name.clone();
        if meta.relations.iter().any(|r| r.name() == name) {
            panic!("{table}: association name {name} is duplicated");
        }
        meta.relations.push(association);
        self
    }

    fn check_association_name(&mut self, name: &str) {
        let table = self.meta().name.clone();
        if name == JOIN_DATA_KEY {
            panic!("{table}: association name {name} is reserved");
        }
        if column_named::<E>(name).is_some() {
            panic!("{table}: association name {name} is the same as a column name");
        }
        if self.meta().virtual_fields.iter().any(|v| v.name == name) {
            panic!("{table}: association name {name} is the same as a virtual field name");
        }
    }
}

impl<E: DomeEntity> DomeConfig<'_, E> {
    /// Registers a virtual field: a value computed per row by the `value` function, output in JSON
    /// and shown read-only in the schema after the columns, in registration order. `configure`
    /// receives a `VirtualFieldConfig` and returns it.
    ///
    /// A field of another entity than `E` fails to compile.
    ///
    /// Panics, naming the field, if the name is reserved (`_joinData`) or equals a column, a
    /// registered association or a registered virtual field, if there is no `value`, or if a
    /// `Decimal` or `Option<Decimal>` field has no `decimal(precision, scale)` or one with a
    /// `precision` of 0 or a `scale` over `precision`.
    ///
    /// ```text
    /// .virtual_field(Self::FULL_NAME, |f| f.value(full_name))
    /// .virtual_field(Self::POINTS, |f| f.decimal(10, 2).value(points))
    /// ```
    pub fn virtual_field<T: VirtualType>(
        mut self,
        field: VirtualField<E, T>,
        configure: impl FnOnce(VirtualFieldConfig<E, T>) -> VirtualFieldConfig<E, T>,
    ) -> Self {
        let name = field.name();
        let table = self.meta().name.clone();
        if name == JOIN_DATA_KEY {
            panic!("{table}: virtual field name {name} is reserved");
        }
        if column_named::<E>(name).is_some() {
            panic!("{table}: virtual field name {name} is the same as a column name");
        }
        if self.meta().relations.iter().any(|r| r.name() == name) {
            panic!("{table}: virtual field name {name} is the same as an association name");
        }
        if self.meta().virtual_fields.iter().any(|v| v.name == name) {
            panic!("{table}: virtual field name {name} is duplicated");
        }
        let (meta, typed) = configure(VirtualFieldConfig::new()).build(&table, name);
        let entry = self.entry();
        entry.meta.virtual_fields.push(meta);
        entry
            .virtual_values
            .downcast_mut::<Vec<TypedVirtual<E>>>()
            .expect("set by Registry::add for the entity")
            .push(typed);
        self
    }
}

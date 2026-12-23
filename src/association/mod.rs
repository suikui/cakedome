//! Registered associations: the `Association` trait and its typed implementations (belongsTo,
//! hasMany, hasOne, many-to-many), with the declarations in `typed` and writes in `repo`.
//!
//! The foreign key of a declaration is a column of the owning Entity, so a column of another
//! Entity is a compile error.
//!
//! ```rust
//! # mod customers {
//! #     use sea_orm::entity::prelude::*;
//! #     #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
//! #     #[sea_orm(table_name = "customers")]
//! #     pub struct Model {
//! #         #[sea_orm(primary_key)]
//! #         pub id: i64,
//! #     }
//! #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
//! #     pub enum Relation {}
//! #     impl ActiveModelBehavior for ActiveModel {}
//! # }
//! # mod orders {
//! #     use sea_orm::entity::prelude::*;
//! #     #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
//! #     #[sea_orm(table_name = "orders")]
//! #     pub struct Model {
//! #         #[sea_orm(primary_key)]
//! #         pub id: i64,
//! #         pub customer_id: i64,
//! #     }
//! #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
//! #     pub enum Relation {}
//! #     impl ActiveModelBehavior for ActiveModel {}
//! # }
//! # use cakedome::prelude::*;
//! # struct CustomersDome;
//! # #[async_trait]
//! # impl Dome for CustomersDome {
//! #     type Entity = customers::Entity;
//! #     async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
//! #         Ok(true)
//! #     }
//! # }
//! # struct OrdersDome;
//! # #[async_trait]
//! # impl Dome for OrdersDome {
//! #     type Entity = orders::Entity;
//! #     async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
//! #         Ok(true)
//! #     }
//! # }
//! const CUSTOMER: BelongsToOf<OrdersDome, CustomersDome> =
//!     BelongsToOf::new("customer", orders::Column::CustomerId);
//! ```
//!
//! ```compile_fail,E0271
//! # mod customers {
//! #     use sea_orm::entity::prelude::*;
//! #     #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
//! #     #[sea_orm(table_name = "customers")]
//! #     pub struct Model {
//! #         #[sea_orm(primary_key)]
//! #         pub id: i64,
//! #     }
//! #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
//! #     pub enum Relation {}
//! #     impl ActiveModelBehavior for ActiveModel {}
//! # }
//! # mod orders {
//! #     use sea_orm::entity::prelude::*;
//! #     #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
//! #     #[sea_orm(table_name = "orders")]
//! #     pub struct Model {
//! #         #[sea_orm(primary_key)]
//! #         pub id: i64,
//! #         pub customer_id: i64,
//! #     }
//! #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
//! #     pub enum Relation {}
//! #     impl ActiveModelBehavior for ActiveModel {}
//! # }
//! # use cakedome::prelude::*;
//! # struct CustomersDome;
//! # #[async_trait]
//! # impl Dome for CustomersDome {
//! #     type Entity = customers::Entity;
//! #     async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
//! #         Ok(true)
//! #     }
//! # }
//! # struct OrdersDome;
//! # #[async_trait]
//! # impl Dome for OrdersDome {
//! #     type Entity = orders::Entity;
//! #     async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
//! #         Ok(true)
//! #     }
//! # }
//! const CUSTOMER: BelongsToOf<OrdersDome, CustomersDome> =
//!     BelongsToOf::new("customer", customers::Column::Id);
//! ```

mod belongs_to;
mod built_in;
mod filter;
mod has;
mod load;
mod many_to_many;
pub(crate) mod reference;
mod typed;
pub(crate) mod util;

pub(crate) use built_in::{ReferenceCheck, WrittenKey, reference_check};
pub use filter::{RelationCondition, SortOrder};
pub use has::{Arity, Many, One};
pub use load::{LoadQuery, Loadable};
pub(crate) use load::{registered, resolve};
pub use typed::{
    BelongsToOf, Declaration, Finder, FinderFuture, HasManyOf, HasOf, HasOneOf, ManyToManyOf,
};
pub use util::target_subquery;
pub(crate) use util::{ModelOf, key_value, row_id_of_value};
pub(crate) use util::{primary_column, row_key};

use std::any::Any;
use std::collections::HashSet;
use std::fmt;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{Condition, Order};

use self::built_in::BuiltIn;
use crate::context::Context;
use crate::key::{KeyKind, RowKey};
use crate::meta::FieldKind;
use crate::registry::{EntityMeta, Registry};
use crate::repo::RepoError;

pub(crate) fn unique<K: RowKey>(keys: &[Option<K>]) -> Vec<K> {
    let mut seen: HashSet<K> = HashSet::new();
    keys.iter()
        .flatten()
        .filter(|id| seen.insert((*id).clone()))
        .cloned()
        .collect()
}

/// Kind of an association.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RelationKind {
    BelongsTo,
    HasMany,
    /// The target holds the foreign key; one parent row has zero or one target row.
    HasOne,
    ManyToMany,
    /// A kind added by the application, named by the string.
    Custom(&'static str),
}

/// A value snapshot of a registered association, built from the declaration on each call.
#[derive(Clone, Debug, PartialEq)]
pub struct RelationInfo {
    /// Name used in `contain`.
    pub name: &'static str,
    pub kind: RelationKind,
    /// Name of the target Dome.
    pub target: &'static str,
    /// Join table Dome name (many-to-many).
    pub through: Option<&'static str>,
    /// Own column (belongsTo), child column (hasMany) or join table column to this entity.
    pub foreign_key: &'static str,
    /// Join table column to the target (many-to-many).
    pub target_foreign_key: Option<&'static str>,
    /// `bindingKey`: the target column belongsTo points at; `None` is the primary key.
    pub binding_key: Option<&'static str>,
    /// `bindingKey` on the target side of a many-to-many; `None` is the primary key.
    pub target_binding_key: Option<&'static str>,
    /// Whether a `filter` is set.
    pub filtered: bool,
    /// Whether a `finder` is set.
    pub finder: bool,
    pub sort: Vec<(&'static str, SortOrder)>,
}

/// How an association connects the two tables, whatever its kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssociationType {
    /// Own column points at the target (belongsTo).
    ManyToOne,
    /// Target column points at this entity; one parent has many targets (hasMany).
    OneToMany,
    /// Target column points at this entity; one parent has zero or one target (hasOne).
    OneToOne,
    /// Connected through a join table.
    ManyToMany,
}

/// Number of values an association yields per parent row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cardinality {
    /// One value, or null if absent (belongsTo, hasOne).
    One,
    /// An array.
    Many,
}

/// A registered association, implemented by the typed declarations.
///
/// The Registry holds it as `Arc<dyn Association>`. An application can add its own kind by
/// implementing this trait with `Declaration`, `Related`, `Loadable` and `Containable`, and
/// registering through `DomeConfig::add_association`; `target_subquery`, `repo::typed_contain` and
/// `LoadQuery::into_parts` help with the pieces.
///
/// An association of the application only reads. `Registry::verify` calls its `verify` but does not
/// compare it with the other associations on the same foreign key, and a save does not check the row
/// it points at. Check that in `Dome::before_save` or `Dome::validate`, and write its rows through
/// their own Dome.
#[async_trait]
pub trait Association: Send + Sync + fmt::Debug + 'static {
    /// Name used in `contain` and as the JSON key.
    fn name(&self) -> &'static str;

    /// Registered name of the target (its table name).
    fn target(&self) -> &'static str;

    /// Returns a value snapshot of the association.
    fn info(&self) -> RelationInfo;

    /// Whether a parent row has one value (null if absent) or many (an array).
    fn cardinality(&self) -> Cardinality;

    /// Target-side foreign key column (hasMany); `None` for other kinds.
    fn child_foreign_key(&self) -> Option<&'static str> {
        None
    }

    /// Column name when the association points at a non-primary-key column (`bindingKey`).
    fn binding_key(&self) -> Option<&'static str> {
        None
    }

    /// Checks the association against `owner` after registration and panics if it is invalid.
    /// Implementations call `require_target` first.
    fn verify(&self, owner: &EntityMeta, registry: &Registry);

    /// Returns whether the viewer may use the association.
    ///
    /// Needs `can(View)` on the target (and on the join table for many-to-many); belongsTo also
    /// needs the foreign key column to be readable in every row. Async because a permission method
    /// may read the DB.
    async fn usable(&self, ctx: &Context) -> Result<bool, RepoError>;

    /// Returns how the association connects the tables.
    fn association_type(&self) -> AssociationType;

    /// Returns the order the targets are read in, ahead of the target's default order: the
    /// `finder` order, then `sort`. Empty when neither sets one, which leaves the default order (of
    /// the join table for a many-to-many). Runs the `finder` without reading rows.
    ///
    /// The default is `info().sort`; a kind whose loading adds other orders overrides it.
    async fn read_order(&self, _ctx: &Context) -> Result<Vec<(&'static str, Order)>, RepoError> {
        Ok(self
            .info()
            .sort
            .into_iter()
            .map(|(column, order)| (column, order.order()))
            .collect())
    }

    /// Turns a condition on the target rows into `column IN (subquery)` on the own side.
    ///
    /// The subquery carries the `row_access` and soft delete of the target (and join table) and the
    /// association `filter` and `finder`. Parent rows are not duplicated.
    async fn matching_condition(
        &self,
        ctx: &Context,
        target: Condition,
    ) -> Result<Condition, RepoError>;

    /// Builds the typed contain, boxed as `Arc<dyn TypedDecl<S>>`; the caller downcasts it.
    fn typed_contain(&self) -> Box<dyn Any + Send + Sync>;

    /// Returns the declaration as `Any`, so it can be downcast to its concrete type.
    fn as_any(&self) -> &dyn Any;

    /// What only the built-in declarations have.
    #[doc(hidden)]
    fn built_in(&self) -> Option<&dyn BuiltIn> {
        None
    }
}

pub(crate) fn require_target<'r>(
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

/// A missing column is ignored (checked elsewhere).
pub(crate) fn check_key_type(table: &str, column: &str, meta: &EntityMeta, key: KeyKind) {
    let Some(field) = meta.fields.iter().find(|f| f.name == column) else {
        return;
    };
    if key_kind_of(field.kind) != Some(key) {
        panic!(
            "{table}.{column}: foreign key column type {} does not match the primary key type {} of the target",
            field.kind.as_str(),
            key.as_str()
        );
    }
}

pub(crate) fn check_binding_key_type(
    table: &str,
    column: &str,
    owner: &EntityMeta,
    binding: &str,
    target: &EntityMeta,
    key: KeyKind,
) {
    let Some(binding_field) = target.fields.iter().find(|f| f.name == binding) else {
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
    let Some(field) = owner.fields.iter().find(|f| f.name == column) else {
        return;
    };
    if key_kind_of(field.kind) != Some(binding_kind) {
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

//! Registered associations: the `Association` trait and its typed implementations (belongsTo,
//! hasMany, hasOne, many-to-many), with their writes in `repo`.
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
//!
//! These four kinds are all there are: the traits of a declaration cannot be implemented outside
//! cakedome.
//!
//! ```compile_fail,E0277
//! use cakedome::repo::Related;
//!
//! struct Own;
//!
//! impl Related<()> for Own {
//!     type Value = ();
//!     type Ref<'a> = ();
//!
//!     fn name(&self) -> &'static str {
//!         "own"
//!     }
//!
//!     fn pick(_value: &()) {}
//! }
//! ```

mod arity;
mod belongs_to;
mod declaration;
mod has;
mod keys;
mod load;
mod lookup;
mod many_to_many;
mod query;
pub(crate) mod reference;
mod verify;

pub use arity::{Arity, Many, One};
pub use belongs_to::BelongsToOf;
pub use declaration::{Declaration, Finder, FinderFuture, SortOrder, ToOne};
pub use has::{HasManyOf, HasOf, HasOneOf};
pub(crate) use keys::{ReferenceCheck, WrittenKey};
pub use load::Loadable;
pub(crate) use load::Targets;
pub(crate) use lookup::{registered_association, registered_declaration, require_usable};
pub use many_to_many::ManyToManyOf;
pub use query::LoadQuery;

use std::any::Any;
use std::fmt;

use sea_orm::Condition;
use sea_orm::prelude::async_trait::async_trait;
use serde_json::Value as Json;

use crate::context::Context;
use crate::registry::{EntityMeta, Registry};
use crate::repo::{ContainTree, RepoError};

pub(crate) mod sealed {
    pub trait Sealed {}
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
}

impl RelationKind {
    /// Whether a row has one value (null if absent) instead of an array.
    pub(crate) fn is_single(self) -> bool {
        match self {
            RelationKind::BelongsTo | RelationKind::HasOne => true,
            RelationKind::HasMany | RelationKind::ManyToMany => false,
        }
    }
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
    /// The order set with `sort`; an order the `finder` adds is not in it.
    pub sort: Vec<(&'static str, SortOrder)>,
}

/// A registered association, implemented by the typed declarations.
///
/// The Registry holds it as `Arc<dyn Association>`. Sealed: cannot be implemented outside cakedome.
#[async_trait]
pub trait Association: sealed::Sealed + Send + Sync + fmt::Debug + 'static {
    /// Name used in `contain` and as the JSON key.
    fn name(&self) -> &'static str;

    /// The name of the target's Dome (`Dome::dome_name`), by default its table name.
    fn target(&self) -> &'static str;

    /// Returns a value snapshot of the association.
    fn info(&self) -> RelationInfo;

    /// Column name when the association points at a non-primary-key column (`bindingKey`).
    #[doc(hidden)]
    fn binding_key(&self) -> Option<&'static str> {
        None
    }

    /// Checks the association against `owner` after registration and panics if it is invalid.
    #[doc(hidden)]
    fn verify(&self, owner: &EntityMeta, registry: &Registry);

    /// Returns whether the viewer may use the association.
    ///
    /// Needs `can(View)` on the target (and on the join table for many-to-many); belongsTo also
    /// needs the foreign key column to be readable. Async because a permission method may read the
    /// DB.
    #[doc(hidden)]
    async fn usable(&self, ctx: &Context) -> Result<bool, RepoError>;

    /// Turns a condition on the target rows into `column IN (subquery)` on the own side.
    ///
    /// The subquery carries the `row_access` and soft delete of the target (and join table) and the
    /// association `filter` and `finder`. Parent rows are not duplicated.
    #[doc(hidden)]
    async fn matching_condition(
        &self,
        ctx: &Context,
        target: Condition,
    ) -> Result<Condition, RepoError>;

    /// The contain of this association with the associations of `children` nested: an
    /// `Arc<dyn ErasedContain<S>>`, which the caller downcasts.
    #[doc(hidden)]
    fn contain_tree(&self, children: &ContainTree)
    -> Result<Box<dyn Any + Send + Sync>, RepoError>;

    /// The JSON of what `contain` attached to each row: an object or null, or an array.
    #[doc(hidden)]
    async fn related_json(
        &self,
        ctx: &Context,
        values: &[&(dyn Any + Send + Sync)],
    ) -> Result<Vec<Json>, RepoError>;

    /// Returns the declaration as `Any`, so it can be downcast to its concrete type.
    #[doc(hidden)]
    fn as_any(&self) -> &dyn Any;

    /// The foreign keys an operation or a save through this declaration can write; empty for a
    /// read-only one.
    #[doc(hidden)]
    fn written_keys(&self) -> Vec<WrittenKey>;

    /// The check of the own foreign key in a save; `None` unless this is a belongsTo.
    #[doc(hidden)]
    fn reference_check(&self) -> Option<&dyn ReferenceCheck> {
        None
    }
}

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
//! # use cakedome::DefaultRepo;
//! # use cakedome::association::BelongsToOf;
//! # type CustomersRepo = DefaultRepo<customers::Entity>;
//! # type OrdersRepo = DefaultRepo<orders::Entity>;
//! const CUSTOMER: BelongsToOf<OrdersRepo, CustomersRepo> =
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
//! # use cakedome::DefaultRepo;
//! # use cakedome::association::BelongsToOf;
//! # type CustomersRepo = DefaultRepo<customers::Entity>;
//! # type OrdersRepo = DefaultRepo<orders::Entity>;
//! const CUSTOMER: BelongsToOf<OrdersRepo, CustomersRepo> =
//!     BelongsToOf::new("customer", customers::Column::Id);
//! ```

mod belongs_to;
mod filter;
mod has;
mod load;
mod many_to_many;
pub(crate) mod reference;
mod typed;
pub(crate) mod util;

pub use filter::{RelationCondition, SortOrder};
pub use has::{Arity, Many, One};
pub use load::{LoadQuery, Loadable};
pub(crate) use load::{registered, resolve};
pub use typed::{
    BelongsToOf, Declaration, Finder, FinderFuture, HasManyOf, HasOf, HasOneOf, ManyToManyOf,
};
pub(crate) use util::{ModelOf, handle_of, key_value, row_id_of_value};
pub(crate) use util::{primary_column, row_key};
pub use util::{target_subquery, target_subquery_unchecked};

use std::any::Any;
use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{Condition, DbErr, Order};

use crate::context::Context;
use crate::json::TargetOps;
use crate::key::{KeyKind, RowId, RowKey};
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
    /// Name of the target Repo.
    pub target: &'static str,
    /// Join table Repo name (many-to-many).
    pub through: Option<&'static str>,
    /// Own column (belongsTo), child column (hasMany) or join table column to this entity.
    pub foreign_key: &'static str,
    /// Join table column to the target (many-to-many).
    pub target_foreign_key: Option<&'static str>,
    /// `bindingKey`: the target column belongsTo points at; `None` is the primary key.
    pub binding_key: Option<&'static str>,
    /// `bindingKey` on the target side of a many-to-many; `None` is the primary key.
    pub target_binding_key: Option<&'static str>,
    pub label: Option<&'static str>,
    /// Whether a `filter` is set.
    pub filtered: bool,
    /// Whether a `finder` is set.
    pub finder: bool,
    pub sort: Vec<(&'static str, SortOrder)>,
}

/// How an association connects the two tables, so layers need not know the kind.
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
/// registering through `RepoConfig::add_association`; `target_subquery`, `repo::typed_contain` and
/// `LoadQuery::into_parts` help with the pieces, and `target_subquery_unchecked` with
/// `matching_condition_unchecked`.
#[async_trait]
pub trait Association: Send + Sync + fmt::Debug + 'static {
    /// Name used in `contain` and as the JSON key.
    fn name(&self) -> &'static str;

    /// Registered name of the target (its table name).
    fn target(&self) -> &'static str;

    /// Label of the association, if given; otherwise the target entity's label.
    fn label(&self) -> Option<&'static str> {
        None
    }

    /// Returns a value snapshot of the association.
    fn info(&self) -> RelationInfo;

    /// Whether a parent row has one value (null if absent) or many (an array).
    fn cardinality(&self) -> Cardinality;

    /// Own foreign key column (belongsTo); `None` for other kinds.
    fn owner_foreign_key(&self) -> Option<&'static str> {
        None
    }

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
    /// Needs `can(View)` on the target (and on the join table for many-to-many) and `can_contain`
    /// on the parent; belongsTo also needs the foreign key column to be readable in every row.
    /// Async because a Policy may read the DB.
    async fn usable(&self, ctx: &Context) -> Result<bool, RepoError>;

    /// Returns how the association connects the tables.
    fn association_type(&self) -> AssociationType;

    /// Returns the order the targets are read in, ahead of the target's default order: the
    /// `finder` order, then `sort`. The schema takes `orderBy` of a hasMany from its first entry.
    /// Runs the `finder` without reading rows.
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
    /// The subquery carries the scope and soft delete of the target (and join table) and the
    /// association `filter` and `finder`. Parent rows are not duplicated.
    async fn matching_condition(
        &self,
        ctx: &Context,
        target: Condition,
    ) -> Result<Condition, RepoError>;

    /// Same as `matching_condition`, but reads the target (and the join table for many-to-many)
    /// `unchecked`: the Policy checks and the scope are skipped, while soft delete, the
    /// association `filter` and `finder`, and `before_find` still apply.
    ///
    /// The default returns an error, as the kind does not support it.
    async fn matching_condition_unchecked(
        &self,
        _ctx: &Context,
        _target: Condition,
    ) -> Result<Condition, RepoError> {
        Err(RepoError::Db(DbErr::Custom(format!(
            "association {}: this association kind does not support unchecked matching",
            self.name()
        ))))
    }

    /// Builds the typed contain, boxed as `Arc<dyn TypedDecl<S>>`; the caller downcasts it.
    fn typed_contain(&self) -> Box<dyn Any + Send + Sync>;

    /// Operations on the join table of a many-to-many; `None` for other kinds.
    fn join_ops(&self) -> Option<Arc<dyn TargetOps>> {
        None
    }

    /// Returns whether the foreign key target can be chosen. Called only for kinds whose
    /// `owner_foreign_key` is `Some`.
    async fn check_exists(&self, _ctx: &Context, _id: &RowId) -> Result<bool, RepoError> {
        Ok(true)
    }

    /// Returns `Restricted` with the association name if a row still refers to the locked parent
    /// whose binding value is `parent`, before the parent is deleted. Neither the association's
    /// `filter` and `finder` nor any Policy hides a row from it. Soft-deleted rows count only with
    /// `physical`. The default finds no reference.
    async fn check_parent_delete(
        &self,
        _ctx: &Context,
        _parent: &RowId,
        _physical: bool,
    ) -> Result<(), RepoError> {
        Ok(())
    }

    /// Returns the declaration as `Any`, so it can be downcast to its concrete type.
    fn as_any(&self) -> &dyn Any;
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

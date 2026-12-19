//! Typed association declarations (`BelongsToOf`, `HasManyOf`, `HasOneOf`, `ManyToManyOf`). Declare
//! each as a const on its Repo and list it with `RepoConfig::association`; foreign keys are typed
//! `Column`s, so mixing them up does not compile.

use crate::repo::GuardedRepo;
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;

use sea_orm::{
    ColumnTrait, Condition, EntityTrait, IdenStatic, Iterable, Order, PrimaryKeyToColumn,
};

use super::load::{LoadQuery, QueryParts, query_of, read_query_of};
use super::util::{ColumnOf, primary_column};
use super::{Arity, Many, One, RelationCondition, SortOrder};
use crate::context::Context;
use crate::key::{Key, RowKey};
use crate::registry::RepoConfig;
use crate::repo::{Repo, RepoError};

pub(super) type Marker<X> = PhantomData<fn() -> X>;

/// A typed belongsTo declaration: `S` holds the foreign key and points at one row of `T`.
///
/// `K` is the value type of the foreign key (default: the primary key type of `T`); set it with
/// `.binding_key` when pointing at a non-primary-key column.
///
/// There is no `.label`: the label of a belongsTo is the label of its foreign key field
/// (`RepoConfig::field`), so the association and the field cannot disagree.
///
/// ```text
/// const CUSTOMER: BelongsToOf<OrdersRepo, CustomersRepo> =
///     BelongsToOf::new("customer", orders::Column::CustomerId);
/// ```
pub struct BelongsToOf<S: GuardedRepo, T: GuardedRepo, K: RowKey = Key<T>> {
    pub(super) name: &'static str,
    pub(super) foreign_key: <S::Entity as EntityTrait>::Column,
    pub(super) binding_key: Option<<T::Entity as EntityTrait>::Column>,
    pub(super) finder: Option<Finder<T>>,
    _types: PhantomData<fn() -> (T, K)>,
}

/// A typed declaration of an association whose target holds the foreign key (hasMany, hasOne).
/// Write it with the aliases `HasManyOf` and `HasOneOf`.
///
/// `S` is the parent Repo, `T` the child Repo, `K` the value type of the parent column the foreign
/// key points at (default: the primary key type) and `C` is `Many` or `One`.
pub struct HasOf<S: GuardedRepo, T: GuardedRepo, K: RowKey, C: Arity> {
    pub(super) name: &'static str,
    pub(super) foreign_key: <T::Entity as EntityTrait>::Column,
    pub(super) binding_key: Option<<S::Entity as EntityTrait>::Column>,
    pub(super) label: Option<&'static str>,
    pub(super) filter: Option<fn() -> Condition>,
    pub(super) sort: &'static [(<T::Entity as EntityTrait>::Column, SortOrder)],
    pub(super) finder: Option<Finder<T>>,
    _types: Marker<(S, K, C)>,
}

/// A typed hasMany declaration: a parent row has zero or more children.
///
/// ```text
/// const ITEMS: HasManyOf<OrdersRepo, OrderItemsRepo> =
///     HasManyOf::new("items", order_items::Column::OrderId);
/// ```
pub type HasManyOf<S, T, K = Key<S>> = HasOf<S, T, K, Many>;

/// A typed hasOne declaration: a parent row has zero or one target (the foreign key is unique).
pub type HasOneOf<S, T, K = Key<S>> = HasOf<S, T, K, One>;

/// A typed many-to-many declaration through a join table.
///
/// `S` is this Repo, `J` the join table Repo and `T` the target Repo. The two join table columns
/// point at `S` and at `T`. `K` and `TK` are the value types on each side (default: primary key
/// types); `.binding_key` and `.target_binding_key` point the join table at other columns.
///
/// ```text
/// const TAGS: ManyToManyOf<OrdersRepo, SettingOrderTagsRepo, MasterTagsRepo> = ManyToManyOf::new(
///     "tags", setting_order_tags::Column::OrderId, setting_order_tags::Column::TagId);
/// ```
pub struct ManyToManyOf<
    S: GuardedRepo,
    J: GuardedRepo,
    T: GuardedRepo,
    K: RowKey = Key<S>,
    TK: RowKey = Key<T>,
> {
    pub(super) name: &'static str,
    pub(super) foreign_key: <J::Entity as EntityTrait>::Column,
    pub(super) target_foreign_key: <J::Entity as EntityTrait>::Column,
    pub(super) binding_key: Option<<S::Entity as EntityTrait>::Column>,
    pub(super) target_binding_key: Option<<T::Entity as EntityTrait>::Column>,
    pub(super) label: Option<&'static str>,
    pub(super) filter: Option<fn() -> Condition>,
    pub(super) sort: &'static [(<T::Entity as EntityTrait>::Column, SortOrder)],
    pub(super) finder: Option<Finder<T>>,
    _types: Marker<(S, T, K, TK)>,
}

impl<S: GuardedRepo, T: GuardedRepo> BelongsToOf<S, T> {
    /// Creates the declaration from the name (used in `contain`) and the own foreign key.
    pub const fn new(name: &'static str, foreign_key: <S::Entity as EntityTrait>::Column) -> Self {
        Self {
            name,
            foreign_key,
            binding_key: None,
            finder: None,
            _types: PhantomData,
        }
    }
}

impl<S: GuardedRepo, T: GuardedRepo, K: RowKey> BelongsToOf<S, T, K> {
    /// Points the foreign key at a non-primary-key column of the target. `K2` is the value type of
    /// both columns; `Registry::verify` checks it.
    ///
    /// Both columns must use the same key type, `i64`, `Uuid` or `String`. String columns also need
    /// `Registry::verify_keys` to check how the DB compares them.
    pub const fn binding_key<K2: RowKey>(
        self,
        column: <T::Entity as EntityTrait>::Column,
    ) -> BelongsToOf<S, T, K2> {
        BelongsToOf {
            name: self.name,
            foreign_key: self.foreign_key,
            binding_key: Some(column),
            finder: self.finder,
            _types: PhantomData,
        }
    }

    /// Sets a `finder`, an async function that adds conditions and order to the target `LoadQuery`.
    /// The condition also applies when selecting a target. Order applies only when loading.
    pub const fn finder(mut self, f: Finder<T>) -> Self {
        self.finder = Some(f);
        self
    }

    pub(crate) async fn association_query(
        &self,
        ctx: &Context,
    ) -> Result<QueryParts<T>, RepoError> {
        query_of::<T>(ctx, None, self.finder).await
    }

    pub(crate) fn relation_condition(&self) -> RelationCondition {
        RelationCondition::of::<T>(None, self.finder)
    }

    pub const fn name(&self) -> &'static str {
        self.name
    }

    pub(crate) const fn foreign_key(&self) -> <S::Entity as EntityTrait>::Column {
        self.foreign_key
    }

    pub(crate) fn binding_column(&self) -> ColumnOf<T> {
        self.binding_key.unwrap_or_else(primary_column::<T>)
    }
}

impl<S: GuardedRepo, T: GuardedRepo, C: Arity> HasOf<S, T, Key<S>, C> {
    /// Creates the declaration from the name and the child's foreign key column.
    pub const fn new(name: &'static str, foreign_key: <T::Entity as EntityTrait>::Column) -> Self {
        Self {
            name,
            foreign_key,
            binding_key: None,
            label: None,
            filter: None,
            sort: &[],
            finder: None,
            _types: PhantomData,
        }
    }
}

impl<S: GuardedRepo, T: GuardedRepo, K: RowKey, C: Arity> HasOf<S, T, K, C> {
    /// Points the child foreign key at a non-primary-key column of the parent. `K2` is the value
    /// type of both columns; `Registry::verify` checks it.
    ///
    /// Both columns must use the same key type, `i64`, `Uuid` or `String`. String columns also need
    /// `Registry::verify_keys` to check how the DB compares them.
    pub const fn binding_key<K2: RowKey>(
        self,
        column: <S::Entity as EntityTrait>::Column,
    ) -> HasOf<S, T, K2, C> {
        HasOf {
            name: self.name,
            foreign_key: self.foreign_key,
            binding_key: Some(column),
            label: self.label,
            filter: self.filter,
            sort: self.sort,
            finder: self.finder,
            _types: PhantomData,
        }
    }

    pub(crate) fn binding_column(&self) -> ColumnOf<S> {
        self.binding_key.unwrap_or_else(primary_column::<S>)
    }

    /// Sets the label (default: the target entity's label).
    pub const fn label(mut self, label: &'static str) -> Self {
        self.label = Some(label);
        self
    }

    /// Sets a condition on the children, as a function because `Condition` cannot be a const.
    ///
    /// The condition narrows reads and makes the declaration read-only: its hasMany and hasOne
    /// operations return a `Db` error before writing. Write through a declaration without
    /// `filter` and `finder`.
    pub const fn filter(mut self, f: fn() -> Condition) -> Self {
        self.filter = Some(f);
        self
    }

    /// Sets a `finder`, an async function that adds conditions and order to the target `LoadQuery`
    /// when reading. Like `filter`, it makes the declaration read-only.
    pub const fn finder(mut self, f: Finder<T>) -> Self {
        self.finder = Some(f);
        self
    }

    pub(crate) async fn association_query(
        &self,
        ctx: &Context,
    ) -> Result<QueryParts<T>, RepoError> {
        query_of::<T>(ctx, self.filter, self.finder).await
    }

    pub(crate) async fn read_query(&self, ctx: &Context) -> Result<QueryParts<T>, RepoError> {
        read_query_of::<T>(ctx, self.filter, self.finder, self.sort).await
    }

    pub(crate) fn relation_condition(&self) -> RelationCondition {
        RelationCondition::of::<T>(self.filter, self.finder)
    }

    /// Returns the name of the association.
    pub const fn name(&self) -> &'static str {
        self.name
    }

    pub(crate) fn sort_names(&self) -> Vec<(&'static str, SortOrder)> {
        sort_names(self.sort)
    }

    pub(crate) fn foreign_key(&self) -> <T::Entity as EntityTrait>::Column {
        self.foreign_key
    }
}

impl<S: GuardedRepo, T: GuardedRepo, K: RowKey> HasManyOf<S, T, K> {
    /// Sets the order of the children, placed before the child's default order when reading.
    ///
    /// It only orders reads: the order column is written by `reorder` alone, and the declaration
    /// stays writable.
    pub const fn sort(
        mut self,
        sort: &'static [(<T::Entity as EntityTrait>::Column, SortOrder)],
    ) -> Self {
        self.sort = sort;
        self
    }
}

impl<S: GuardedRepo, J: GuardedRepo, T: GuardedRepo> ManyToManyOf<S, J, T> {
    /// Creates the declaration from the name and the join table columns to `S` and to the target.
    pub const fn new(
        name: &'static str,
        foreign_key: <J::Entity as EntityTrait>::Column,
        target_foreign_key: <J::Entity as EntityTrait>::Column,
    ) -> Self {
        Self {
            name,
            foreign_key,
            target_foreign_key,
            binding_key: None,
            target_binding_key: None,
            label: None,
            filter: None,
            sort: &[],
            finder: None,
            _types: PhantomData,
        }
    }
}

impl<S: GuardedRepo, J: GuardedRepo, T: GuardedRepo, K: RowKey, TK: RowKey>
    ManyToManyOf<S, J, T, K, TK>
{
    /// Points the join table at a non-primary-key column of this entity.
    ///
    /// Both columns must use the same key type, `i64`, `Uuid` or `String`. String columns also need
    /// `Registry::verify_keys` to check how the DB compares them.
    pub const fn binding_key<K2: RowKey>(
        self,
        column: <S::Entity as EntityTrait>::Column,
    ) -> ManyToManyOf<S, J, T, K2, TK> {
        ManyToManyOf {
            name: self.name,
            foreign_key: self.foreign_key,
            target_foreign_key: self.target_foreign_key,
            binding_key: Some(column),
            target_binding_key: self.target_binding_key,
            label: self.label,
            filter: self.filter,
            sort: self.sort,
            finder: self.finder,
            _types: PhantomData,
        }
    }

    /// Points the join table at a non-primary-key column of the target.
    ///
    /// Both columns must use the same key type, `i64`, `Uuid` or `String`.
    pub const fn target_binding_key<TK2: RowKey>(
        self,
        column: <T::Entity as EntityTrait>::Column,
    ) -> ManyToManyOf<S, J, T, K, TK2> {
        ManyToManyOf {
            name: self.name,
            foreign_key: self.foreign_key,
            target_foreign_key: self.target_foreign_key,
            binding_key: self.binding_key,
            target_binding_key: Some(column),
            label: self.label,
            filter: self.filter,
            sort: self.sort,
            finder: self.finder,
            _types: PhantomData,
        }
    }

    pub(crate) fn binding_column(&self) -> ColumnOf<S> {
        self.binding_key.unwrap_or_else(primary_column::<S>)
    }

    pub(crate) fn target_binding_name(&self) -> Option<&'static str> {
        self.target_binding_key.map(|c| c.as_str())
    }

    pub(crate) fn target_binding_column(&self) -> ColumnOf<T> {
        self.target_binding_key.unwrap_or_else(primary_column::<T>)
    }

    /// Sets the label (default: the target entity's label).
    pub const fn label(mut self, label: &'static str) -> Self {
        self.label = Some(label);
        self
    }

    /// Sets a condition on the targets, as a function because `Condition` cannot be a const.
    ///
    /// The condition narrows reads and makes the declaration read-only: its many-to-many
    /// operations return a `Db` error before writing. Write through a declaration without
    /// `filter` and `finder`.
    pub const fn filter(mut self, f: fn() -> Condition) -> Self {
        self.filter = Some(f);
        self
    }

    /// Sets the order of the targets, placed before the target's default order when reading.
    /// Without it targets follow the join table's default order (its order column, else its key).
    ///
    /// It only orders reads: the join table's order column is written by `reorder` alone, and the
    /// declaration stays writable.
    pub const fn sort(
        mut self,
        sort: &'static [(<T::Entity as EntityTrait>::Column, SortOrder)],
    ) -> Self {
        self.sort = sort;
        self
    }

    /// Sets a `finder`, an async function that adds conditions and order to the target `LoadQuery`
    /// when reading. Like `filter`, it makes the declaration read-only.
    pub const fn finder(mut self, f: Finder<T>) -> Self {
        self.finder = Some(f);
        self
    }

    pub(crate) async fn association_query(
        &self,
        ctx: &Context,
    ) -> Result<QueryParts<T>, RepoError> {
        query_of::<T>(ctx, self.filter, self.finder).await
    }

    pub(crate) async fn read_query(&self, ctx: &Context) -> Result<QueryParts<T>, RepoError> {
        read_query_of::<T>(ctx, self.filter, self.finder, self.sort).await
    }

    pub(crate) fn relation_condition(&self) -> RelationCondition {
        RelationCondition::of::<T>(self.filter, self.finder)
    }

    /// Returns the name of the association.
    pub const fn name(&self) -> &'static str {
        self.name
    }

    pub(crate) fn sort_names(&self) -> Vec<(&'static str, SortOrder)> {
        sort_names(self.sort)
    }

    pub(crate) fn through(&self) -> &'static str {
        <J as Repo>::repo_name()
    }

    pub(crate) fn foreign_key(&self) -> <J::Entity as EntityTrait>::Column {
        self.foreign_key
    }

    pub(crate) fn target_foreign_key(&self) -> <J::Entity as EntityTrait>::Column {
        self.target_foreign_key
    }
}

// `derive` would require `Clone`/`Copy` of the type parameters; columns are always `Copy`.
impl<S: GuardedRepo, T: GuardedRepo, K: RowKey> Clone for BelongsToOf<S, T, K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: GuardedRepo, T: GuardedRepo, K: RowKey> Copy for BelongsToOf<S, T, K> {}

impl<S: GuardedRepo, T: GuardedRepo, K: RowKey, C: Arity> Clone for HasOf<S, T, K, C> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: GuardedRepo, T: GuardedRepo, K: RowKey, C: Arity> Copy for HasOf<S, T, K, C> {}

impl<S: GuardedRepo, T: GuardedRepo, K: RowKey, C: Arity> fmt::Debug for HasOf<S, T, K, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(C::NAME)
            .field("name", &self.name)
            .field("foreign_key", &self.foreign_key.as_str())
            .field("binding_key", &self.binding_key.map(|c| c.as_str()))
            .field("target", &<T as Repo>::repo_name())
            .finish()
    }
}

impl<S: GuardedRepo, J: GuardedRepo, T: GuardedRepo, K: RowKey, TK: RowKey> Clone
    for ManyToManyOf<S, J, T, K, TK>
{
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: GuardedRepo, J: GuardedRepo, T: GuardedRepo, K: RowKey, TK: RowKey> Copy
    for ManyToManyOf<S, J, T, K, TK>
{
}

impl<S: GuardedRepo, T: GuardedRepo, K: RowKey> fmt::Debug for BelongsToOf<S, T, K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BelongsToOf")
            .field("name", &self.name)
            .field("foreign_key", &self.foreign_key.as_str())
            .field("binding_key", &self.binding_key.map(|c| c.as_str()))
            .field("target", &<T as Repo>::repo_name())
            .finish()
    }
}

impl<S: GuardedRepo, J: GuardedRepo, T: GuardedRepo, K: RowKey, TK: RowKey> fmt::Debug
    for ManyToManyOf<S, J, T, K, TK>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManyToManyOf")
            .field("name", &self.name)
            .field("foreign_key", &self.foreign_key.as_str())
            .field("target_foreign_key", &self.target_foreign_key.as_str())
            .field("binding_key", &self.binding_key.map(|c| c.as_str()))
            .field(
                "target_binding_key",
                &self.target_binding_key.map(|c| c.as_str()),
            )
            .field("target", &<T as Repo>::repo_name())
            .field("through", &<J as Repo>::repo_name())
            .finish()
    }
}

/// A declaration that `RepoConfig::association` accepts for the Entity `E`.
///
/// Implemented for the declaration types with `S: GuardedRepo<Entity = E>`, so a declaration of
/// another Entity does not compile.
pub trait Declaration<E: EntityTrait> {
    /// Registers the association in `config`.
    fn register(self, config: RepoConfig<'_, E>) -> RepoConfig<'_, E>;
}

impl<E: EntityTrait, S: GuardedRepo<Entity = E>, T: GuardedRepo, K: RowKey> Declaration<E>
    for BelongsToOf<S, T, K>
where
    <S::Entity as EntityTrait>::Column: Send + Sync,
{
    fn register(self, config: RepoConfig<'_, E>) -> RepoConfig<'_, E> {
        let table = <S as Repo>::repo_name();
        require_id_key::<T>(table, self.name, "target");
        config.add_association(self)
    }
}

impl<E: EntityTrait, S: GuardedRepo<Entity = E>, T: GuardedRepo, K: RowKey, C: Arity> Declaration<E>
    for HasOf<S, T, K, C>
where
    <T::Entity as EntityTrait>::Column: Send + Sync,
{
    fn register(self, config: RepoConfig<'_, E>) -> RepoConfig<'_, E> {
        let table = <S as Repo>::repo_name();
        require_id_key::<S>(table, self.name, "parent");
        config.add_association(self)
    }
}

impl<
    E: EntityTrait,
    S: GuardedRepo<Entity = E>,
    J: GuardedRepo,
    T: GuardedRepo,
    K: RowKey,
    TK: RowKey,
> Declaration<E> for ManyToManyOf<S, J, T, K, TK>
where
    <J::Entity as EntityTrait>::Column: Send + Sync,
{
    fn register(self, config: RepoConfig<'_, E>) -> RepoConfig<'_, E> {
        let table = <S as Repo>::repo_name();
        require_id_key::<S>(table, self.name, "parent");
        require_id_key::<T>(table, self.name, "target");
        config.add_association(self)
    }
}

fn sort_names<C: ColumnTrait>(sort: &[(C, SortOrder)]) -> Vec<(&'static str, SortOrder)> {
    sort.iter()
        .map(|(column, order)| (column.as_str(), *order))
        .collect()
}

pub(super) fn order_names<C: ColumnTrait>(orders: Vec<(C, Order)>) -> Vec<(&'static str, Order)> {
    orders
        .into_iter()
        .map(|(column, order)| (column.as_str(), order))
        .collect()
}

pub(super) fn require_id_key<R: GuardedRepo>(table: &str, name: &str, what: &str) {
    let mut keys = <<R::Entity as EntityTrait>::PrimaryKey as Iterable>::iter();
    let is_id = match (keys.next(), keys.next()) {
        (Some(key), None) => key.into_column().as_str() == "id",
        _ => false,
    };
    if !is_id {
        panic!("{table}: the {what} of association {name} must have a single id column");
    }
}

/// Future returned by a `Finder`.
pub type FinderFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<LoadQuery<T>, RepoError>> + Send + 'a>>;

/// Type of an association `finder`: an async function that adds conditions and order to the
/// target `LoadQuery`.
pub type Finder<T> = for<'a> fn(&'a Context, LoadQuery<T>) -> FinderFuture<'a, T>;

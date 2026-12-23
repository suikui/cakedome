//! hasMany and hasOne: the declaration `HasOf`, its registration and its loading. `C` is `Many` or
//! `One`.

use std::any::Any;
use std::fmt;
use std::marker::PhantomData;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, Condition, EntityTrait, IdenStatic, Order};

use super::built_in::{BuiltIn, WrittenKey};
use super::declaration::{Marker, sort_names};
use super::load::read_target;
use super::lookup::resolve;
use super::query::{AssociationQuery, column_subquery};
use super::reference::can_view;
use super::verify::{
    check_foreign_key_type, require_foreign_key, require_single_key, require_target,
};
use super::{
    Arity, Association, AssociationType, Declaration, Finder, LoadQuery, Loadable, Many, One,
    RelationInfo, SortOrder,
};
use crate::context::Context;
use crate::dome::{Dome, DomeConfig};
use crate::key::{Key, RowKey};
use crate::registry::{EntityMeta, Registry};
use crate::repo::{Repo, RepoError, typed_contain};
use crate::row::{ColumnOf, ModelOf, key_value, primary_column, unique};

/// A typed declaration of an association whose target holds the foreign key (hasMany, hasOne).
/// Write it with the aliases `HasManyOf` and `HasOneOf`.
///
/// `S` is the parent Dome, `T` the child Dome, `K` the value type of the parent column the foreign
/// key points at (default: the primary key type) and `C` is `Many` or `One`.
pub struct HasOf<S: Dome, T: Dome, K: RowKey, C: Arity> {
    name: &'static str,
    foreign_key: ColumnOf<T>,
    binding_key: Option<ColumnOf<S>>,
    filter: Option<fn() -> Condition>,
    sort: &'static [(ColumnOf<T>, SortOrder)],
    finder: Option<Finder<T>>,
    _types: Marker<(S, K, C)>,
}

/// A typed hasMany declaration: a parent row has zero or more children.
///
/// ```text
/// const ITEMS: HasManyOf<OrdersDome, OrderItemsDome> =
///     HasManyOf::new("items", order_items::Column::OrderId);
/// ```
pub type HasManyOf<S, T, K = Key<S>> = HasOf<S, T, K, Many>;

/// A typed hasOne declaration: a parent row has zero or one target (the foreign key is unique).
pub type HasOneOf<S, T, K = Key<S>> = HasOf<S, T, K, One>;

impl<S: Dome, T: Dome, C: Arity> HasOf<S, T, Key<S>, C> {
    /// Creates the declaration from the name and the child's foreign key column.
    pub const fn new(name: &'static str, foreign_key: <T::Entity as EntityTrait>::Column) -> Self {
        Self {
            name,
            foreign_key,
            binding_key: None,
            filter: None,
            sort: &[],
            finder: None,
            _types: PhantomData,
        }
    }
}

impl<S: Dome, T: Dome, K: RowKey, C: Arity> HasOf<S, T, K, C> {
    /// Points the child foreign key at a non-primary-key column of the parent. `K2` is the value
    /// type of both columns; `Registry::verify` checks it.
    ///
    /// Both columns must use the same key type, `i64`, `Uuid` or `String`. The DB must compare
    /// string columns exactly; see [`RowKey`].
    pub const fn binding_key<K2: RowKey>(
        self,
        column: <S::Entity as EntityTrait>::Column,
    ) -> HasOf<S, T, K2, C> {
        HasOf {
            name: self.name,
            foreign_key: self.foreign_key,
            binding_key: Some(column),
            filter: self.filter,
            sort: self.sort,
            finder: self.finder,
            _types: PhantomData,
        }
    }

    pub(crate) fn binding_column(&self) -> ColumnOf<S> {
        self.binding_key.unwrap_or_else(primary_column::<S>)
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
    ) -> Result<AssociationQuery<T>, RepoError> {
        AssociationQuery::new(ctx, self.filter, self.finder).await
    }

    async fn read_query(&self, ctx: &Context) -> Result<AssociationQuery<T>, RepoError> {
        Ok(self.association_query(ctx).await?.sorted(self.sort))
    }

    /// Returns the name of the association.
    pub const fn name(&self) -> &'static str {
        self.name
    }

    pub(crate) fn foreign_key(&self) -> ColumnOf<T> {
        self.foreign_key
    }
}

impl<S: Dome, T: Dome, K: RowKey> HasManyOf<S, T, K> {
    /// Sets the order of the children, placed before the child's default order when reading.
    ///
    /// It only orders reads, and the declaration stays writable.
    pub const fn sort(
        mut self,
        sort: &'static [(<T::Entity as EntityTrait>::Column, SortOrder)],
    ) -> Self {
        self.sort = sort;
        self
    }
}

// `derive` would require `Clone`/`Copy` of the type parameters; columns are always `Copy`.
impl<S: Dome, T: Dome, K: RowKey, C: Arity> Clone for HasOf<S, T, K, C> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: Dome, T: Dome, K: RowKey, C: Arity> Copy for HasOf<S, T, K, C> {}

impl<S: Dome, T: Dome, K: RowKey, C: Arity> fmt::Debug for HasOf<S, T, K, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(C::NAME)
            .field("name", &self.name)
            .field("foreign_key", &self.foreign_key.as_str())
            .field("binding_key", &self.binding_key.map(|c| c.as_str()))
            .field("target", &<T as Dome>::dome_name())
            .finish()
    }
}

impl<E: EntityTrait, S: Dome<Entity = E>, T: Dome, K: RowKey, C: Arity> Declaration<E>
    for HasOf<S, T, K, C>
where
    <T::Entity as EntityTrait>::Column: Send + Sync,
{
    fn register(self, config: DomeConfig<'_, E>) -> DomeConfig<'_, E> {
        let table = <S as Dome>::dome_name();
        require_single_key::<S>(table, self.name, "parent");
        config.add_association(self)
    }
}

#[async_trait]
impl<S: Dome, T: Dome, K: RowKey, C: Arity> Association for HasOf<S, T, K, C>
where
    <T::Entity as EntityTrait>::Column: Send + Sync,
{
    fn name(&self) -> &'static str {
        self.name
    }

    fn target(&self) -> &'static str {
        <T as Dome>::dome_name()
    }

    fn child_foreign_key(&self) -> Option<&'static str> {
        Some(self.foreign_key.as_str())
    }

    fn binding_key(&self) -> Option<&'static str> {
        self.binding_key.map(|c| c.as_str())
    }

    fn info(&self) -> RelationInfo {
        RelationInfo {
            name: self.name,
            kind: C::KIND,
            target: Association::target(self),
            through: None,
            foreign_key: self.foreign_key.as_str(),
            target_foreign_key: None,
            binding_key: Association::binding_key(self),
            target_binding_key: None,
            filtered: self.filter.is_some(),
            finder: self.finder.is_some(),
            sort: sort_names(self.sort),
        }
    }

    fn verify(&self, owner: &EntityMeta, registry: &Registry) {
        registry.check_declared_dome::<S>(&owner.name, self.name, "own");
        registry.check_declared_dome::<T>(&owner.name, self.name, "target");
        require_single_key::<S>(&owner.name, self.name, "parent");
        let target = require_target(self, owner, registry);
        let foreign_key = self.foreign_key.as_str();
        require_foreign_key(owner, self.name, target, foreign_key);
        let binding = Association::binding_key(self);
        check_foreign_key_type(target, foreign_key, owner, binding, K::KIND);
    }

    async fn usable(&self, ctx: &Context) -> Result<bool, RepoError> {
        can_view::<T>(ctx).await
    }

    fn association_type(&self) -> AssociationType {
        C::TYPE
    }

    async fn read_order(&self, ctx: &Context) -> Result<Vec<(&'static str, Order)>, RepoError> {
        Ok(self.read_query(ctx).await?.order_names())
    }

    async fn matching_condition(
        &self,
        ctx: &Context,
        target: Condition,
    ) -> Result<Condition, RepoError> {
        let condition = self.association_query(ctx).await?.narrow(target);
        let sub = column_subquery::<T>(ctx, self.foreign_key, condition).await?;
        Ok(Condition::all().add(self.binding_column().in_subquery(sub)))
    }

    fn typed_contain(&self) -> Box<dyn Any + Send + Sync> {
        typed_contain::<S, _>(*self)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn built_in(&self) -> Option<&dyn BuiltIn> {
        Some(self)
    }
}

impl<S: Dome, T: Dome, K: RowKey, C: Arity> BuiltIn for HasOf<S, T, K, C>
where
    <T::Entity as EntityTrait>::Column: Send + Sync,
{
    fn written_keys(&self) -> Vec<WrittenKey> {
        if self.filter.is_some() || self.finder.is_some() {
            return Vec::new();
        }
        vec![WrittenKey::new::<T, S>(
            self.foreign_key,
            self.binding_column(),
        )]
    }
}

#[async_trait]
impl<S: Dome, T: Dome, K: RowKey, C: Arity> Loadable<S> for HasOf<S, T, K, C>
where
    <T::Entity as EntityTrait>::Column: Send + Sync,
{
    type Output = C::Grouped<K, ModelOf<T>>;
    type Target = T;

    async fn load(
        self,
        handle: &Repo<'_, S>,
        rows: &[ModelOf<S>],
        query: LoadQuery<T>,
    ) -> Result<Self::Output, RepoError> {
        let ctx = handle.context();
        let registered = resolve::<S, HasOf<S, T, K, C>>(ctx, self.name)?;
        let foreign_key = registered.foreign_key();
        let parent_column = registered.binding_column();
        if rows.is_empty() {
            return Ok(C::group(&[], Vec::new(), |_: &ModelOf<T>| None));
        }

        let query = registered.read_query(ctx).await?.merge_into(query);
        let parents: Vec<K> = rows
            .iter()
            .filter_map(|r| key_value::<K, _>(r, parent_column))
            .collect();
        let ids = unique(parents.iter().cloned());
        let children = read_target::<T, _>(ctx, foreign_key, &ids, query, true).await?;
        Ok(C::group(&parents, children, |m| {
            key_value::<K, _>(m, foreign_key)
        }))
    }
}

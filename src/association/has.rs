//! hasMany and hasOne: the declaration `HasOf`, its registration and its loading. `C` is `Many` or
//! `One`.

use std::any::Any;
use std::fmt;
use std::marker::PhantomData;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, Condition, EntityTrait, IdenStatic};
use serde_json::Value as Json;

use super::declaration::{Marker, sort_names};
use super::keys::WrittenKey;
use super::load::{Targets, read_target};
use super::lookup::{registered_declaration, require_usable};
use super::query::{AssociationQuery, TargetRows, column_subquery};
use super::reference::can_view;
use super::sealed::Sealed;
use super::verify::check_foreign_key_type;
use super::{
    Arity, Association, Declaration, Finder, LoadQuery, Loadable, Many, One, RelationInfo,
    SortOrder, ToOne,
};
use crate::context::Context;
use crate::dome::Dome;
use crate::json::related_json;
use crate::key::{ColumnKey, Key};
use crate::registry::{EntityMeta, Registry};
use crate::repo::{ContainTree, RepoError, contain_tree};
use crate::row::{ColumnOf, ModelOf, key_value, primary_column, unique};

/// A typed declaration of an association whose target holds the foreign key (hasMany, hasOne).
/// Write it with the aliases `HasManyOf` and `HasOneOf`.
///
/// `S` is the parent Dome, `T` the child Dome, `K` the value type of the parent column the foreign
/// key points at (default: the primary key type; if that has several columns, set one with
/// `.binding_key`) and `C` is `Many` or `One`.
pub struct HasOf<S: Dome, T: Dome, K, C: Arity> {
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

impl<S: Dome, T: Dome, K, C: Arity> HasOf<S, T, K, C> {
    /// Points the child foreign key at a non-primary-key column of the parent, or at one column of a
    /// primary key of several. `K2` is the value type of both columns; `Registry::verify` checks it.
    ///
    /// Both columns must use the same key type, `i32`, `i64`, `u32`, `u64`, `Uuid` or `String`. The
    /// DB must keep the values of the chosen column unique and compare string columns exactly; see
    /// [`ColumnKey`].
    pub const fn binding_key<K2: ColumnKey>(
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

    /// Sets a condition on the children, as a function because `Condition` cannot be a const.
    ///
    /// The condition narrows reads and makes the declaration read-only: its hasMany and hasOne
    /// operations return a `Usage` error before writing. Write through a declaration without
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

impl<S: Dome, T: Dome, K: ColumnKey, C: Arity> HasOf<S, T, K, C> {
    pub(crate) fn binding_column(&self) -> ColumnOf<S> {
        self.binding_key.unwrap_or_else(primary_column::<S>)
    }
}

impl<S: Dome, T: Dome, K> HasManyOf<S, T, K> {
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
impl<S: Dome, T: Dome, K, C: Arity> Clone for HasOf<S, T, K, C> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: Dome, T: Dome, K, C: Arity> Copy for HasOf<S, T, K, C> {}

impl<S: Dome, T: Dome, K, C: Arity> fmt::Debug for HasOf<S, T, K, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(C::NAME)
            .field("name", &self.name)
            .field("foreign_key", &self.foreign_key.as_str())
            .field("binding_key", &self.binding_key.map(|c| c.as_str()))
            .field("target", &<T as Dome>::dome_name())
            .finish()
    }
}

impl<S: Dome, T: Dome, K, C: Arity> Sealed for HasOf<S, T, K, C> {}

impl<E: EntityTrait, S: Dome<Entity = E>, T: Dome, K: ColumnKey, C: Arity> Declaration<E>
    for HasOf<S, T, K, C>
{
}

#[async_trait]
impl<S: Dome, T: Dome, K: ColumnKey, C: Arity> Association for HasOf<S, T, K, C> {
    fn name(&self) -> &'static str {
        self.name
    }

    fn target(&self) -> &'static str {
        <T as Dome>::dome_name()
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
        registry.declared_meta::<S>(&owner.name, self.name, "own");
        let target = registry.declared_meta::<T>(&owner.name, self.name, "target");
        let foreign_key = self.foreign_key.as_str();
        let binding = Association::binding_key(self);
        check_foreign_key_type(target, foreign_key, owner, binding, K::KIND);
    }

    async fn usable(&self, ctx: &Context) -> Result<bool, RepoError> {
        can_view::<T>(ctx).await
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

    async fn target_rows(
        &self,
        ctx: &Context,
        value: Expr,
    ) -> Result<Option<TargetRows>, RepoError> {
        if !C::KIND.is_single() {
            return Ok(None);
        }
        let query = self.read_query(ctx).await?;
        let (key, own) = (self.foreign_key, self.binding_column());
        let rows = TargetRows::new::<S, T>(ctx, query, key, own, value).await?;
        Ok(Some(rows))
    }

    fn contain_tree(
        &self,
        children: &ContainTree,
    ) -> Result<Box<dyn Any + Send + Sync>, RepoError> {
        contain_tree::<S, _>(*self, children)
    }

    async fn related_json(
        &self,
        ctx: &Context,
        values: &[&(dyn Any + Send + Sync)],
    ) -> Result<Vec<Json>, RepoError> {
        related_json::<T>(ctx, self.name, C::KIND, values).await
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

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
impl<S: Dome, T: Dome, K: ColumnKey, C: Arity> Loadable<S> for HasOf<S, T, K, C> {
    type Output = C::Grouped<K, ModelOf<T>>;
    type Target = T;
    type Key = K;

    fn declared(&self, ctx: &Context) -> Result<(), RepoError> {
        registered_declaration::<S, Self>(ctx, self.name).map(drop)
    }

    async fn require_usable(&self, ctx: &Context) -> Result<(), RepoError> {
        require_usable(ctx, registered_declaration::<S, Self>(ctx, self.name)?).await
    }

    async fn read(
        &self,
        ctx: &Context,
        rows: &[&ModelOf<S>],
        query: LoadQuery<T>,
    ) -> Result<Targets<K, ModelOf<T>>, RepoError> {
        let registered = registered_declaration::<S, Self>(ctx, self.name)?;
        let foreign_key = registered.foreign_key();
        let parent_column = registered.binding_column();
        if rows.is_empty() {
            return Ok(Targets::empty());
        }

        let query = registered.read_query(ctx).await?.merge_into(query);
        let keys: Vec<Option<K>> = rows.iter().map(|r| key_value(*r, parent_column)).collect();
        let ids = unique(keys.iter().flatten().cloned());
        let found = read_target::<T, _>(ctx, foreign_key, &ids, query, true).await?;
        let targets = Targets::new(keys, found, |m| key_value(m, foreign_key));
        Ok(if C::KIND.is_single() {
            targets.first_only()
        } else {
            targets
        })
    }

    fn output(targets: Targets<K, ModelOf<T>>) -> Self::Output {
        C::grouped(targets)
    }
}

impl<S: Dome, T: Dome, K: ColumnKey> ToOne<S> for HasOneOf<S, T, K> {}

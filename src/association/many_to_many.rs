//! many-to-many: the declaration `ManyToManyOf`, its registration and its loading.

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::marker::PhantomData;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, Condition, EntityTrait, ExprTrait, IdenStatic, Order};

use super::built_in::{BuiltIn, WrittenKey};
use super::declaration::{Marker, sort_names};
use super::load::{first_by_key, read_in_parts, read_target};
use super::lookup::resolve;
use super::query::{AssociationQuery, column_subquery};
use super::reference::can_view;
use super::verify::{
    check_foreign_key_type, require_foreign_key, require_single_key, require_target,
};
use super::{
    Association, AssociationType, Declaration, Finder, LoadQuery, Loadable, RelationInfo,
    RelationKind, SortOrder,
};
use crate::context::Context;
use crate::dome::{Dome, DomeConfig};
use crate::key::{Key, RowKey};
use crate::meta::default_order;
use crate::registry::{EntityMeta, Registry};
use crate::repo::{Repo, RepoError, typed_contain};
use crate::row::{ColumnOf, ModelOf, key_value, primary_column, unique};

/// A typed many-to-many declaration through a join table.
///
/// `S` is this Dome, `J` the join table Dome and `T` the target Dome. The two join table columns
/// point at `S` and at `T`. `K` and `TK` are the value types on each side (default: primary key
/// types); `.binding_key` and `.target_binding_key` point the join table at other columns.
///
/// ```text
/// const TAGS: ManyToManyOf<OrdersDome, SettingOrderTagsDome, MasterTagsDome> = ManyToManyOf::new(
///     "tags", setting_order_tags::Column::OrderId, setting_order_tags::Column::TagId);
/// ```
pub struct ManyToManyOf<S: Dome, J: Dome, T: Dome, K: RowKey = Key<S>, TK: RowKey = Key<T>> {
    name: &'static str,
    foreign_key: ColumnOf<J>,
    target_foreign_key: ColumnOf<J>,
    binding_key: Option<ColumnOf<S>>,
    pub(crate) target_binding_key: Option<ColumnOf<T>>,
    filter: Option<fn() -> Condition>,
    sort: &'static [(ColumnOf<T>, SortOrder)],
    finder: Option<Finder<T>>,
    _types: Marker<(S, T, K, TK)>,
}

impl<S: Dome, J: Dome, T: Dome> ManyToManyOf<S, J, T> {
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
            filter: None,
            sort: &[],
            finder: None,
            _types: PhantomData,
        }
    }
}

impl<S: Dome, J: Dome, T: Dome, K: RowKey, TK: RowKey> ManyToManyOf<S, J, T, K, TK> {
    /// Points the join table at a non-primary-key column of this entity.
    ///
    /// Both columns must use the same key type, `i64`, `Uuid` or `String`. The DB must compare
    /// string columns exactly; see [`RowKey`].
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
            filter: self.filter,
            sort: self.sort,
            finder: self.finder,
            _types: PhantomData,
        }
    }

    pub(crate) fn binding_column(&self) -> ColumnOf<S> {
        self.binding_key.unwrap_or_else(primary_column::<S>)
    }

    fn target_binding_name(&self) -> Option<&'static str> {
        self.target_binding_key.map(|c| c.as_str())
    }

    pub(crate) fn target_binding_column(&self) -> ColumnOf<T> {
        self.target_binding_key.unwrap_or_else(primary_column::<T>)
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
    /// It only orders reads, and the declaration stays writable.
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

    async fn association_query(&self, ctx: &Context) -> Result<AssociationQuery<T>, RepoError> {
        AssociationQuery::new(ctx, self.filter, self.finder).await
    }

    async fn read_query(&self, ctx: &Context) -> Result<AssociationQuery<T>, RepoError> {
        Ok(self.association_query(ctx).await?.sorted(self.sort))
    }

    /// Returns the name of the association.
    pub const fn name(&self) -> &'static str {
        self.name
    }

    pub(crate) fn foreign_key(&self) -> ColumnOf<J> {
        self.foreign_key
    }

    pub(crate) fn target_foreign_key(&self) -> ColumnOf<J> {
        self.target_foreign_key
    }
}

// `derive` would require `Clone`/`Copy` of the type parameters; columns are always `Copy`.
impl<S: Dome, J: Dome, T: Dome, K: RowKey, TK: RowKey> Clone for ManyToManyOf<S, J, T, K, TK> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: Dome, J: Dome, T: Dome, K: RowKey, TK: RowKey> Copy for ManyToManyOf<S, J, T, K, TK> {}

impl<S: Dome, J: Dome, T: Dome, K: RowKey, TK: RowKey> fmt::Debug for ManyToManyOf<S, J, T, K, TK> {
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
            .field("target", &<T as Dome>::dome_name())
            .field("through", &<J as Dome>::dome_name())
            .finish()
    }
}

impl<E: EntityTrait, S: Dome<Entity = E>, J: Dome, T: Dome, K: RowKey, TK: RowKey> Declaration<E>
    for ManyToManyOf<S, J, T, K, TK>
where
    <J::Entity as EntityTrait>::Column: Send + Sync,
{
    fn register(self, config: DomeConfig<'_, E>) -> DomeConfig<'_, E> {
        let table = <S as Dome>::dome_name();
        require_single_key::<S>(table, self.name, "parent");
        require_single_key::<T>(table, self.name, "target");
        config.add_association(self)
    }
}

/// many-to-many: points at several target rows through a join table, which holds both foreign
/// keys (`foreign_key` to this entity, `target_foreign_key` to the target). Viewing the
/// association needs view permission on the target and on `through`.
#[async_trait]
impl<S: Dome, J: Dome, T: Dome, K: RowKey, TK: RowKey> Association for ManyToManyOf<S, J, T, K, TK>
where
    <J::Entity as EntityTrait>::Column: Send + Sync,
{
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
            kind: RelationKind::ManyToMany,
            target: Association::target(self),
            through: Some(<J as Dome>::dome_name()),
            foreign_key: self.foreign_key.as_str(),
            target_foreign_key: Some(self.target_foreign_key.as_str()),
            binding_key: Association::binding_key(self),
            target_binding_key: self.target_binding_name(),
            filtered: self.filter.is_some(),
            finder: self.finder.is_some(),
            sort: sort_names(self.sort),
        }
    }

    fn verify(&self, owner: &EntityMeta, registry: &Registry) {
        registry.check_declared_dome::<S>(&owner.name, self.name, "own");
        registry.check_declared_dome::<T>(&owner.name, self.name, "target");
        registry.check_declared_dome::<J>(&owner.name, self.name, "join table");
        require_single_key::<S>(&owner.name, self.name, "parent");
        require_single_key::<T>(&owner.name, self.name, "target");
        let target = require_target(self, owner, registry);
        let through = <J as Dome>::dome_name();
        let Some(middle) = registry.meta(through) else {
            panic!(
                "{}: association {}: join table {} is not registered",
                owner.name, self.name, through
            );
        };
        let foreign_key = self.foreign_key.as_str();
        let target_foreign_key = self.target_foreign_key.as_str();
        for column in [foreign_key, target_foreign_key] {
            require_foreign_key(owner, self.name, middle, column);
        }
        let binding = Association::binding_key(self);
        check_foreign_key_type(middle, foreign_key, owner, binding, K::KIND);
        let target_binding = self.target_binding_name();
        check_foreign_key_type(middle, target_foreign_key, target, target_binding, TK::KIND);
    }

    async fn usable(&self, ctx: &Context) -> Result<bool, RepoError> {
        Ok(can_view::<J>(ctx).await? && can_view::<T>(ctx).await?)
    }

    fn association_type(&self) -> AssociationType {
        AssociationType::ManyToMany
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
        let binding = self.target_binding_column();
        let target = column_subquery::<T>(ctx, binding, condition).await?;
        let to_target =
            Condition::all().add(Expr::col(self.target_foreign_key).in_subquery(target));
        let links = column_subquery::<J>(ctx, self.foreign_key, to_target).await?;
        Ok(Condition::all().add(self.binding_column().in_subquery(links)))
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

impl<S: Dome, J: Dome, T: Dome, K: RowKey, TK: RowKey> BuiltIn for ManyToManyOf<S, J, T, K, TK>
where
    <J::Entity as EntityTrait>::Column: Send + Sync,
{
    fn written_keys(&self) -> Vec<WrittenKey> {
        if self.filter.is_some() || self.finder.is_some() {
            return Vec::new();
        }
        vec![
            WrittenKey::new::<J, S>(self.foreign_key, self.binding_column()),
            WrittenKey::new::<J, T>(self.target_foreign_key, self.target_binding_column()),
        ]
    }
}

#[async_trait]
impl<S: Dome, J: Dome, T: Dome, K: RowKey, TK: RowKey> Loadable<S> for ManyToManyOf<S, J, T, K, TK>
where
    <J::Entity as EntityTrait>::Column: Send + Sync,
{
    type Output = HashMap<K, Vec<ModelOf<T>>>;
    type Target = T;

    async fn load(
        self,
        handle: &Repo<'_, S>,
        rows: &[ModelOf<S>],
        query: LoadQuery<T>,
    ) -> Result<Self::Output, RepoError> {
        Ok(self
            .load_linked(handle, rows, query)
            .await?
            .into_iter()
            .map(|(parent, pairs)| (parent, pairs.into_iter().map(|(t, _)| t).collect()))
            .collect())
    }
}

pub(crate) type Linked<T, J> = (ModelOf<T>, ModelOf<J>);

impl<S: Dome, J: Dome, T: Dome, K: RowKey, TK: RowKey> ManyToManyOf<S, J, T, K, TK>
where
    <J::Entity as EntityTrait>::Column: Send + Sync,
{
    /// Loads like `load` but returns each target with the join table row of its pair with that
    /// parent (`_joinData`). A target shared by several parents appears once per parent.
    pub(crate) async fn load_linked(
        self,
        handle: &Repo<'_, S>,
        rows: &[ModelOf<S>],
        query: LoadQuery<T>,
    ) -> Result<HashMap<K, Vec<Linked<T, J>>>, RepoError> {
        let ctx = handle.context();
        let registered = resolve::<S, ManyToManyOf<S, J, T, K, TK>>(ctx, self.name)?;
        let (parent_column, target_column) =
            (registered.foreign_key(), registered.target_foreign_key());
        let (own_column, pk) = (
            registered.binding_column(),
            registered.target_binding_column(),
        );
        if rows.is_empty() {
            return Ok(HashMap::new());
        }

        let query = registered.read_query(ctx).await?.merge_into(query);
        let parents: Vec<K> = rows
            .iter()
            .filter_map(|r| key_value::<K, _>(r, own_column))
            .collect();
        let links = read_in_parts::<J, _>(
            ctx,
            parent_column,
            &unique(parents.iter().cloned()),
            None,
            default_order::<J::Entity>(ctx.registry().registered_meta::<J>()?),
        )
        .await?;
        let pairs: Vec<(K, TK)> = links
            .iter()
            .filter_map(|link| {
                Some((
                    key_value(link, parent_column)?,
                    key_value(link, target_column)?,
                ))
            })
            .collect();
        let target_ids = unique(pairs.iter().map(|(_, t)| t.clone()));
        let mut links_by_parent: HashMap<K, Vec<TK>> = HashMap::new();
        for (parent, target) in pairs {
            links_by_parent.entry(parent).or_default().push(target);
        }
        // Pair to join table row; the first row wins if a pair is duplicated.
        let link_of = first_by_key(links, |link| {
            Some((
                key_value::<K, _>(link, parent_column)?,
                key_value::<TK, _>(link, target_column)?,
            ))
        });
        let ordered = !query.orders.is_empty();
        // An explicit order compares the targets with each other, so they are read in one query.
        let read = read_target::<T, _>(ctx, pk, &target_ids, query, !ordered).await?;
        let position: HashMap<TK, usize> = read
            .iter()
            .enumerate()
            .filter_map(|(i, m)| key_value(m, pk).map(|id| (id, i)))
            .collect();
        let found = first_by_key(read, |m| key_value::<TK, _>(m, pk));
        // With an explicit order, targets follow the target-side order; otherwise the join table order.
        let position = ordered.then_some(&position);
        let grouped: HashMap<K, Vec<Linked<T, J>>> = parents
            .iter()
            .map(|parent| {
                let ids = link_order(
                    &links_by_parent,
                    parent,
                    |id| found.contains_key(id),
                    position,
                );
                let models = ids
                    .iter()
                    .filter_map(|id| {
                        let target = found.get(id)?.clone();
                        let link = link_of.get(&(parent.clone(), id.clone()))?.clone();
                        Some((target, link))
                    })
                    .collect();
                (parent.clone(), models)
            })
            .collect();
        Ok(grouped)
    }
}

/// Orders the targets of `parent` for a many-to-many load.
/// - `links`: parent id to target ids in join-table order
/// - `readable`: whether a target may be shown (others are dropped)
/// - `position`: `Some` re-sorts by read order (association order, then default order); `None`
///   keeps the join-table order
fn link_order<P: RowKey, T: RowKey>(
    links: &HashMap<P, Vec<T>>,
    parent: &P,
    readable: impl Fn(&T) -> bool,
    position: Option<&HashMap<T, usize>>,
) -> Vec<T> {
    let mut ids: Vec<T> = links
        .get(parent)
        .map(|ids| ids.iter().filter(|id| readable(id)).cloned().collect())
        .unwrap_or_default();
    if let Some(position) = position {
        ids.sort_by_key(|id| position.get(id).copied());
    }
    ids
}

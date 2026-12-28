//! many-to-many: the declaration `ManyToManyOf`, its registration and its loading.

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::marker::PhantomData;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, Condition, EntityTrait, ExprTrait, IdenStatic};
use serde_json::Value as Json;

use super::declaration::{Marker, sort_names};
use super::keys::WrittenKey;
use super::load::{Linked, Targets, read_in_parts, read_target};
use super::lookup::{registered_declaration, require_usable};
use super::query::{AssociationQuery, column_subquery};
use super::reference::can_view;
use super::sealed::Sealed;
use super::verify::check_foreign_key_type;
use super::{
    Arity, Association, Declaration, Finder, LoadQuery, Loadable, Many, RelationInfo, RelationKind,
    SortOrder,
};
use crate::context::Context;
use crate::dome::Dome;
use crate::json::related_json;
use crate::key::{ColumnKey, Key};
use crate::meta::default_order;
use crate::registry::{EntityMeta, Registry};
use crate::repo::{ContainTree, JoinRow, RepoError, contain_tree};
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
pub struct ManyToManyOf<S: Dome, J: Dome, T: Dome, K = Key<S>, TK = Key<T>> {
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

impl<S: Dome, J: Dome, T: Dome, K, TK> ManyToManyOf<S, J, T, K, TK> {
    /// Points the join table at a non-primary-key column of this entity, or at one column of a
    /// primary key of several.
    ///
    /// Both columns must use the same key type, `i32`, `i64`, `u32`, `u64`, `Uuid` or `String`. The
    /// DB must keep the values of the chosen column unique and compare string columns exactly; see
    /// [`ColumnKey`].
    pub const fn binding_key<K2: ColumnKey>(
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

    /// Points the join table at a non-primary-key column of the target, or at one column of a
    /// primary key of several.
    ///
    /// The columns have the same requirements as those of `binding_key`.
    pub const fn target_binding_key<TK2: ColumnKey>(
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

    fn target_binding_name(&self) -> Option<&'static str> {
        self.target_binding_key.map(|c| c.as_str())
    }

    /// Sets a condition on the targets, as a function because `Condition` cannot be a const.
    ///
    /// The condition narrows reads and makes the declaration read-only: its many-to-many
    /// operations return a `Usage` error before writing. Write through a declaration without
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

impl<S: Dome, J: Dome, T: Dome, K: ColumnKey, TK: ColumnKey> ManyToManyOf<S, J, T, K, TK> {
    pub(crate) fn binding_column(&self) -> ColumnOf<S> {
        self.binding_key.unwrap_or_else(primary_column::<S>)
    }

    pub(crate) fn target_binding_column(&self) -> ColumnOf<T> {
        self.target_binding_key.unwrap_or_else(primary_column::<T>)
    }
}

// `derive` would require `Clone`/`Copy` of the type parameters; columns are always `Copy`.
impl<S: Dome, J: Dome, T: Dome, K, TK> Clone for ManyToManyOf<S, J, T, K, TK> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: Dome, J: Dome, T: Dome, K, TK> Copy for ManyToManyOf<S, J, T, K, TK> {}

impl<S: Dome, J: Dome, T: Dome, K, TK> fmt::Debug for ManyToManyOf<S, J, T, K, TK> {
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

impl<S: Dome, J: Dome, T: Dome, K, TK> Sealed for ManyToManyOf<S, J, T, K, TK> {}

impl<E: EntityTrait, S: Dome<Entity = E>, J: Dome, T: Dome, K: ColumnKey, TK: ColumnKey>
    Declaration<E> for ManyToManyOf<S, J, T, K, TK>
{
}

/// many-to-many: points at several target rows through a join table, which holds both foreign
/// keys (`foreign_key` to this entity, `target_foreign_key` to the target). Viewing the
/// association needs view permission on the target and on `through`.
#[async_trait]
impl<S: Dome, J: Dome, T: Dome, K: ColumnKey, TK: ColumnKey> Association
    for ManyToManyOf<S, J, T, K, TK>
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
        registry.declared_meta::<S>(&owner.name, self.name, "own");
        let target = registry.declared_meta::<T>(&owner.name, self.name, "target");
        let middle = registry.declared_meta::<J>(&owner.name, self.name, "join table");
        let foreign_key = self.foreign_key.as_str();
        let target_foreign_key = self.target_foreign_key.as_str();
        if foreign_key == target_foreign_key {
            panic!(
                "{}.{}: {}.{foreign_key} is the foreign key of both sides; name two columns of the join table",
                owner.name, self.name, middle.name
            );
        }
        let binding = Association::binding_key(self);
        check_foreign_key_type(middle, foreign_key, owner, binding, K::KIND);
        let target_binding = self.target_binding_name();
        check_foreign_key_type(middle, target_foreign_key, target, target_binding, TK::KIND);
    }

    async fn usable(&self, ctx: &Context) -> Result<bool, RepoError> {
        Ok(can_view::<J>(ctx).await? && can_view::<T>(ctx).await?)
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
        related_json::<T>(ctx, self.name, RelationKind::ManyToMany, values).await
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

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
impl<S: Dome, J: Dome, T: Dome, K: ColumnKey, TK: ColumnKey> Loadable<S>
    for ManyToManyOf<S, J, T, K, TK>
{
    type Output = HashMap<K, Vec<ModelOf<T>>>;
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
        if rows.is_empty() {
            return Ok(Targets::empty());
        }

        let query = registered.read_query(ctx).await?.merge_into(query);
        let own_column = registered.binding_column();
        let keys: Vec<Option<K>> = rows.iter().map(|r| key_value(*r, own_column)).collect();
        let ids = unique(keys.iter().flatten().cloned());
        let links = registered.read_links(ctx, &ids).await?;
        let ordered = !query.orders.is_empty();
        let targets = registered.read_linked(ctx, &links, query, ordered).await?;
        let by_key = by_parent(links, &targets, ordered);
        Ok(Targets { keys, by_key })
    }

    fn output(targets: Targets<K, ModelOf<T>>) -> Self::Output {
        Many::grouped(targets)
    }
}

/// A join table row: the value of the parent, that of the target and the row itself.
type Link<K, TK> = (K, TK, JoinRow);

impl<S: Dome, J: Dome, T: Dome, K: ColumnKey, TK: ColumnKey> ManyToManyOf<S, J, T, K, TK> {
    /// Reads the links of `parents` in the join table's default order, without those that hold a
    /// NULL. A pair in two rows is there twice, each time with the first row.
    async fn read_links(
        &self,
        ctx: &Context,
        parents: &[K],
    ) -> Result<Vec<Link<K, TK>>, RepoError> {
        let order = default_order::<J::Entity>(ctx.registry().registered_meta::<J>()?);
        let rows = read_in_parts::<J, _>(ctx, self.foreign_key, parents, None, order).await?;
        let mut first: HashMap<(K, TK), JoinRow> = HashMap::new();
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let parent: K = key_value(&row, self.foreign_key)?;
                let target: TK = key_value(&row, self.target_foreign_key)?;
                let join = first
                    .entry((parent.clone(), target.clone()))
                    .or_insert_with(|| JoinRow::of::<J>(row))
                    .clone();
                Some((parent, target, join))
            })
            .collect())
    }

    /// Reads the targets of `links` by their value, each with its position in read order. Of two
    /// targets with one value, the first is used.
    async fn read_linked(
        &self,
        ctx: &Context,
        links: &[Link<K, TK>],
        query: LoadQuery<T>,
        ordered: bool,
    ) -> Result<HashMap<TK, (usize, ModelOf<T>)>, RepoError> {
        let column = self.target_binding_column();
        let ids = unique(links.iter().map(|(_, target, _)| target.clone()));
        // An explicit order compares the targets with each other, so they are read in one query.
        let found = read_target::<T, _>(ctx, column, &ids, query, !ordered).await?;
        let mut targets = HashMap::new();
        for (position, target) in found.into_iter().enumerate() {
            if let Some(id) = key_value(&target, column) {
                targets.entry(id).or_insert((position, target));
            }
        }
        Ok(targets)
    }
}

/// The targets of each parent, in the order of `links` or, if `ordered`, in read order. A link
/// whose target was not read is dropped.
fn by_parent<K: ColumnKey, TK: ColumnKey, M: Clone>(
    mut links: Vec<Link<K, TK>>,
    targets: &HashMap<TK, (usize, M)>,
    ordered: bool,
) -> HashMap<K, Vec<Linked<M>>> {
    if ordered {
        links.sort_by_key(|(_, id, _)| targets.get(id).map(|(position, _)| *position));
    }
    let mut by_parent: HashMap<K, Vec<Linked<M>>> = HashMap::new();
    for (parent, id, join) in links {
        if let Some((_, target)) = targets.get(&id) {
            by_parent.entry(parent).or_default().push(Linked {
                target: target.clone(),
                join: Some(join),
            });
        }
    }
    by_parent
}

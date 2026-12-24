//! belongsTo: the declaration `BelongsToOf`, its registration and its loading.

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::marker::PhantomData;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, Condition, EntityTrait, IdenStatic};
use serde_json::Value as Json;

use super::keys::{ReferenceCheck, WrittenKey};
use super::load::{Targets, read_target};
use super::lookup::registered_declaration;
use super::query::{AssociationQuery, column_subquery};
use super::reference::{can_view, selectable, selectable_by};
use super::sealed::Sealed;
use super::verify::{check_foreign_key_type, require_single_key};
use super::{
    Arity, Association, Declaration, Finder, LoadQuery, Loadable, One, RelationInfo, RelationKind,
};
use crate::context::Context;
use crate::dome::Dome;
use crate::json::related_json;
use crate::key::{Key, RowId, RowKey};
use crate::policy::resolve::column_access;
use crate::registry::{EntityMeta, Registry};
use crate::repo::{ContainTree, RepoError, contain_tree};
use crate::row::{ColumnOf, ModelOf, key_value, primary_column, unique};

/// A typed belongsTo declaration: `S` holds the foreign key and points at one row of `T`.
///
/// `K` is the value type of the foreign key (default: the primary key type of `T`); set it with
/// `.binding_key` when pointing at a non-primary-key column.
///
/// ```text
/// const CUSTOMER: BelongsToOf<OrdersDome, CustomersDome> =
///     BelongsToOf::new("customer", orders::Column::CustomerId);
/// ```
pub struct BelongsToOf<S: Dome, T: Dome, K: RowKey = Key<T>> {
    name: &'static str,
    foreign_key: ColumnOf<S>,
    pub(crate) binding_key: Option<ColumnOf<T>>,
    finder: Option<Finder<T>>,
    _types: PhantomData<fn() -> (T, K)>,
}

impl<S: Dome, T: Dome> BelongsToOf<S, T> {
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

impl<S: Dome, T: Dome, K: RowKey> BelongsToOf<S, T, K> {
    /// Points the foreign key at a non-primary-key column of the target. `K2` is the value type of
    /// both columns; `Registry::verify` checks it.
    ///
    /// Both columns must use the same key type, `i64`, `Uuid` or `String`. The DB must compare
    /// string columns exactly; see [`RowKey`].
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
    /// The condition also applies to `Repo::belongs_to(..).select` with this association, but not
    /// to the reference check of a save; check a rule every save must follow in `Dome::validate`.
    /// Order applies only when loading.
    pub const fn finder(mut self, f: Finder<T>) -> Self {
        self.finder = Some(f);
        self
    }

    pub(crate) async fn association_query(
        &self,
        ctx: &Context,
    ) -> Result<AssociationQuery<T>, RepoError> {
        AssociationQuery::new(ctx, None, self.finder).await
    }

    pub const fn name(&self) -> &'static str {
        self.name
    }

    pub(crate) const fn foreign_key(&self) -> ColumnOf<S> {
        self.foreign_key
    }

    pub(crate) fn binding_column(&self) -> ColumnOf<T> {
        self.binding_key.unwrap_or_else(primary_column::<T>)
    }
}

// `derive` would require `Clone`/`Copy` of the type parameters; columns are always `Copy`.
impl<S: Dome, T: Dome, K: RowKey> Clone for BelongsToOf<S, T, K> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: Dome, T: Dome, K: RowKey> Copy for BelongsToOf<S, T, K> {}

impl<S: Dome, T: Dome, K: RowKey> fmt::Debug for BelongsToOf<S, T, K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BelongsToOf")
            .field("name", &self.name)
            .field("foreign_key", &self.foreign_key.as_str())
            .field("binding_key", &self.binding_key.map(|c| c.as_str()))
            .field("target", &<T as Dome>::dome_name())
            .finish()
    }
}

impl<S: Dome, T: Dome, K: RowKey> Sealed for BelongsToOf<S, T, K> {}

impl<E: EntityTrait, S: Dome<Entity = E>, T: Dome, K: RowKey> Declaration<E>
    for BelongsToOf<S, T, K>
{
}

#[async_trait]
impl<S: Dome, T: Dome, K: RowKey> Association for BelongsToOf<S, T, K> {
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
            kind: RelationKind::BelongsTo,
            target: Association::target(self),
            through: None,
            foreign_key: self.foreign_key.as_str(),
            target_foreign_key: None,
            binding_key: Association::binding_key(self),
            target_binding_key: None,
            filtered: false,
            finder: self.finder.is_some(),
            sort: Vec::new(),
        }
    }

    async fn usable(&self, ctx: &Context) -> Result<bool, RepoError> {
        Ok(
            foreign_key_readable::<S>(ctx, self.foreign_key.as_str()).await?
                && can_view::<T>(ctx).await?,
        )
    }

    fn verify(&self, owner: &EntityMeta, registry: &Registry) {
        registry.declared_meta::<S>(&owner.name, self.name, "own");
        let target = registry.declared_meta::<T>(&owner.name, self.name, "target");
        require_single_key::<T>(&owner.name, self.name, "target");
        check_foreign_key_type(
            owner,
            self.foreign_key.as_str(),
            target,
            Association::binding_key(self),
            K::KIND,
        );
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
        related_json::<T>(ctx, self.name, RelationKind::BelongsTo, values).await
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    // `select` writes through a declaration with a `finder` too.
    fn written_keys(&self) -> Vec<WrittenKey> {
        vec![WrittenKey::new::<S, T>(
            self.foreign_key,
            self.binding_column(),
        )]
    }

    fn reference_check(&self) -> Option<&dyn ReferenceCheck> {
        Some(self)
    }

    async fn matching_condition(
        &self,
        ctx: &Context,
        target: Condition,
    ) -> Result<Condition, RepoError> {
        let condition = self.association_query(ctx).await?.narrow(target);
        let sub = column_subquery::<T>(ctx, self.binding_column(), condition).await?;
        Ok(Condition::all().add(self.foreign_key.in_subquery(sub)))
    }
}

#[async_trait]
impl<S: Dome, T: Dome, K: RowKey> ReferenceCheck for BelongsToOf<S, T, K> {
    fn name(&self) -> &'static str {
        self.name
    }

    fn foreign_key(&self) -> &'static str {
        self.foreign_key.as_str()
    }

    async fn check_exists(&self, ctx: &Context, id: &RowId) -> Result<bool, RepoError> {
        match self.binding_key {
            None => selectable::<T>(ctx, id).await,
            Some(binding) => selectable_by::<T, K>(ctx, binding, id).await,
        }
    }
}

#[async_trait]
impl<S: Dome, T: Dome, K: RowKey> Loadable<S> for BelongsToOf<S, T, K> {
    type Output = HashMap<K, ModelOf<T>>;
    type Target = T;
    type Key = K;

    async fn read(
        &self,
        ctx: &Context,
        rows: &[ModelOf<S>],
        query: LoadQuery<T>,
    ) -> Result<Targets<K, ModelOf<T>>, RepoError> {
        let registered = registered_declaration::<S, Self>(ctx, self.name)?;
        let foreign_key = registered.foreign_key();
        let target_column = registered.binding_column();
        if rows.is_empty() {
            return Ok(Targets::empty());
        }
        if !foreign_key_readable::<S>(ctx, foreign_key.as_str()).await? {
            return Err(RepoError::Forbidden);
        }

        let query = registered.association_query(ctx).await?.merge_into(query);
        let keys: Vec<Option<K>> = rows.iter().map(|r| key_value(r, foreign_key)).collect();
        let ids = unique(keys.iter().flatten().cloned());
        let found = read_target::<T, _>(ctx, target_column, &ids, query, true).await?;
        Ok(Targets::new(keys, found, |m| key_value(m, target_column)).first_only())
    }

    fn output(targets: Targets<K, ModelOf<T>>) -> Self::Output {
        One::grouped(targets)
    }
}

/// Whether the viewer may read the foreign key column of `S` in every row: it is not `hidden`,
/// `column_access` lets it be read and sets no `read_where` on it.
///
/// The target's primary key (or binding key) is the foreign key value, so reading the target in a
/// row where the foreign key is hidden would reveal it. A foreign key readable only in some rows therefore makes
/// the association unusable, as one hidden at table level does.
async fn foreign_key_readable<S: Dome>(
    ctx: &Context,
    foreign_key: &str,
) -> Result<bool, RepoError> {
    let Some(source) = ctx.registry().dome::<S>() else {
        return Ok(false);
    };
    let access = column_access(ctx, &*source).await?;
    let hidden = ctx
        .registry()
        .meta_of::<S::Entity>()
        .and_then(|m| m.field(foreign_key))
        .is_some_and(|f| f.hidden);
    Ok(!hidden
        && access.can_read_named(foreign_key)
        && access.read_scope_named(foreign_key).is_none())
}

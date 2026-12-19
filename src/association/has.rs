//! Shared implementation of hasMany and hasOne (`HasOf<S, T, K, C>`); `C` is `Many` or `One`.

use std::any::Any;
use std::collections::HashMap;

use super::typed::{order_names, require_id_key};
use super::util::{can_contain, can_view, target_subquery_of};
use super::{Association, AssociationType, Cardinality, HasOf, RelationInfo, RelationKind};
use super::{check_binding_key_type, check_key_type, require_target};
use crate::context::Context;
use crate::key::{RowId, RowKey};
use crate::registry::{EntityMeta, Registry};
use crate::repo::{GuardedRepo, Repo, RepoError, typed_contain};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, Condition, EntityTrait, IdenStatic, Order};

mod sealed {
    pub trait Sealed {}
}

/// Marker for hasMany.
#[derive(Clone, Copy, Debug)]
pub struct Many;

/// Marker for hasOne.
#[derive(Clone, Copy, Debug)]
pub struct One;

impl sealed::Sealed for Many {}
impl sealed::Sealed for One {}

/// Number of targets of a `HasOf` declaration. Sealed: cannot be implemented outside cakedome.
pub trait Arity: sealed::Sealed + Copy + Send + Sync + 'static {
    const KIND: RelationKind;
    const CARDINALITY: Cardinality;
    const TYPE: AssociationType;
    const NAME: &'static str;

    /// Result shape of `Loadable::load`: parent value to children (`Many`) or to one row (`One`).
    type Grouped<K: RowKey, M: Send>: Send;

    /// Groups the rows `found` by parent value. `Many` seeds every parent with an empty list;
    /// `One` keeps the first row per parent.
    fn group<K: RowKey, M: Send>(
        parents: &[K],
        found: Vec<M>,
        key_of: impl Fn(&M) -> Option<K>,
    ) -> Self::Grouped<K, M>;

    fn rows_of<K: RowKey, M: Clone + Send>(grouped: &Self::Grouped<K, M>, key: &K) -> Vec<M>;

    /// Value stored in `Loaded`: `Vec<X>` for `Many`, `Option<X>` for `One`.
    type Value<X: Send + Sync + 'static>: Send + Sync + 'static;
    /// Type returned by `related`: `&[X]` for `Many`, `Option<&X>` for `One`.
    type Ref<'a, X: Send + Sync + 'static>;

    fn collect<X: Send + Sync + 'static>(rows: Vec<X>) -> Self::Value<X>;

    fn pick<X: Send + Sync + 'static>(value: &Self::Value<X>) -> Self::Ref<'_, X>;
}

impl Arity for Many {
    const KIND: RelationKind = RelationKind::HasMany;
    const CARDINALITY: Cardinality = Cardinality::Many;
    const TYPE: AssociationType = AssociationType::OneToMany;
    const NAME: &'static str = "HasManyOf";

    type Grouped<K: RowKey, M: Send> = HashMap<K, Vec<M>>;

    fn group<K: RowKey, M: Send>(
        parents: &[K],
        found: Vec<M>,
        key_of: impl Fn(&M) -> Option<K>,
    ) -> Self::Grouped<K, M> {
        let mut grouped: HashMap<K, Vec<M>> =
            parents.iter().map(|id| (id.clone(), Vec::new())).collect();
        for m in found {
            if let Some(parent) = key_of(&m)
                && let Some(list) = grouped.get_mut(&parent)
            {
                list.push(m);
            }
        }
        grouped
    }

    fn rows_of<K: RowKey, M: Clone + Send>(grouped: &Self::Grouped<K, M>, key: &K) -> Vec<M> {
        grouped.get(key).cloned().unwrap_or_default()
    }

    type Value<X: Send + Sync + 'static> = Vec<X>;
    type Ref<'a, X: Send + Sync + 'static> = &'a [X];

    fn collect<X: Send + Sync + 'static>(rows: Vec<X>) -> Self::Value<X> {
        rows
    }

    fn pick<X: Send + Sync + 'static>(value: &Self::Value<X>) -> Self::Ref<'_, X> {
        value
    }
}

impl Arity for One {
    const KIND: RelationKind = RelationKind::HasOne;
    const CARDINALITY: Cardinality = Cardinality::One;
    const TYPE: AssociationType = AssociationType::OneToOne;
    const NAME: &'static str = "HasOneOf";

    type Grouped<K: RowKey, M: Send> = HashMap<K, M>;

    fn group<K: RowKey, M: Send>(
        _parents: &[K],
        found: Vec<M>,
        key_of: impl Fn(&M) -> Option<K>,
    ) -> Self::Grouped<K, M> {
        let mut out: HashMap<K, M> = HashMap::new();
        for m in found {
            if let Some(parent) = key_of(&m) {
                out.entry(parent).or_insert(m);
            }
        }
        out
    }

    fn rows_of<K: RowKey, M: Clone + Send>(grouped: &Self::Grouped<K, M>, key: &K) -> Vec<M> {
        grouped.get(key).cloned().into_iter().collect()
    }

    type Value<X: Send + Sync + 'static> = Option<X>;
    type Ref<'a, X: Send + Sync + 'static> = Option<&'a X>;

    fn collect<X: Send + Sync + 'static>(rows: Vec<X>) -> Self::Value<X> {
        rows.into_iter().next()
    }

    fn pick<X: Send + Sync + 'static>(value: &Self::Value<X>) -> Self::Ref<'_, X> {
        value.as_ref()
    }
}

#[async_trait]
impl<S: GuardedRepo, T: GuardedRepo, K: RowKey, C: Arity> Association for HasOf<S, T, K, C>
where
    <T::Entity as EntityTrait>::Column: Send + Sync,
{
    fn name(&self) -> &'static str {
        self.name
    }

    fn target(&self) -> &'static str {
        <T as Repo>::repo_name()
    }

    fn label(&self) -> Option<&'static str> {
        self.label
    }

    fn cardinality(&self) -> Cardinality {
        C::CARDINALITY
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
            label: self.label,
            filtered: self.filter.is_some(),
            finder: self.finder.is_some(),
            sort: self.sort_names(),
        }
    }

    fn verify(&self, owner: &EntityMeta, registry: &Registry) {
        registry.check_declared_repo::<S>(&owner.name, self.name, "own");
        registry.check_declared_repo::<T>(&owner.name, self.name, "target");
        require_id_key::<S>(&owner.name, self.name, "parent");
        let target = require_target(self, owner, registry);
        let foreign_key = self.foreign_key.as_str();
        if !target.fields.iter().any(|f| f.name == foreign_key) {
            panic!(
                "{}: association {}: foreign key column {} does not exist on {}",
                owner.name,
                self.name,
                foreign_key,
                self.target()
            );
        }
        match self.binding_key {
            Some(binding) => check_binding_key_type(
                &target.name,
                foreign_key,
                target,
                binding.as_str(),
                owner,
                K::KIND,
            ),
            None => check_key_type(&target.name, foreign_key, target, owner.key),
        }
    }

    async fn usable(&self, ctx: &Context) -> Result<bool, RepoError> {
        Ok(can_view::<T>(ctx).await? && can_contain::<S>(ctx, self.name).await?)
    }

    fn association_type(&self) -> AssociationType {
        C::TYPE
    }

    async fn read_order(&self, ctx: &Context) -> Result<Vec<(&'static str, Order)>, RepoError> {
        Ok(order_names(self.read_query(ctx).await?.1))
    }

    async fn matching_condition(
        &self,
        ctx: &Context,
        target: Condition,
    ) -> Result<Condition, RepoError> {
        matching(self, ctx, target, false).await
    }

    async fn matching_condition_unchecked(
        &self,
        ctx: &Context,
        target: Condition,
    ) -> Result<Condition, RepoError> {
        matching(self, ctx, target, true).await
    }

    fn typed_contain(&self) -> Box<dyn Any + Send + Sync> {
        typed_contain::<S, _>(*self)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    async fn check_parent_delete(
        &self,
        ctx: &Context,
        parent: &RowId,
        physical: bool,
    ) -> Result<(), RepoError> {
        super::reference::restrict::<T>(ctx, self.name, self.foreign_key, parent, physical).await
    }
}

async fn matching<S: GuardedRepo, T: GuardedRepo, K: RowKey, C: Arity>(
    association: &HasOf<S, T, K, C>,
    ctx: &Context,
    target: Condition,
    unchecked: bool,
) -> Result<Condition, RepoError> {
    let (filter, _) = association.association_query(ctx).await?;
    let mut condition = Condition::all().add(target);
    if let Some(filter) = filter {
        condition = condition.add(filter);
    }
    let column = association.foreign_key.as_str();
    let sub = target_subquery_of::<T>(ctx, unchecked, column, condition).await?;
    Ok(Condition::all().add(association.binding_column().in_subquery(sub)))
}

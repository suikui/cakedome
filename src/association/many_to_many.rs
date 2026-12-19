use crate::repo::GuardedRepo;
use std::any::Any;
use std::sync::Arc;

use super::typed::{order_names, require_id_key};
use super::util::{can_contain, can_view, target_subquery_of};
use super::{
    Association, AssociationType, Cardinality, ManyToManyOf, RelationInfo, RelationKind,
    check_binding_key_type, check_key_type, require_target,
};
use crate::context::Context;
use crate::json::{TargetOps, ops_of};
use crate::key::{RowId, RowKey};
use crate::registry::{EntityMeta, Registry};
use crate::repo::{Repo, RepoError, typed_contain};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::{Alias, Expr};
use sea_orm::{ColumnTrait, Condition, EntityTrait, ExprTrait, IdenStatic, Order};

/// many-to-many: points at several target rows through a join table, which holds both foreign
/// keys (`foreign_key` to this entity, `target_foreign_key` to the target). Viewing the
/// association needs view permission on the target and on `through`.
#[async_trait]
impl<S: GuardedRepo, J: GuardedRepo, T: GuardedRepo, K: RowKey, TK: RowKey> Association
    for ManyToManyOf<S, J, T, K, TK>
where
    <J::Entity as EntityTrait>::Column: Send + Sync,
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
        Cardinality::Many
    }

    fn binding_key(&self) -> Option<&'static str> {
        self.binding_key.map(|c| c.as_str())
    }

    fn info(&self) -> RelationInfo {
        RelationInfo {
            name: self.name,
            kind: RelationKind::ManyToMany,
            target: Association::target(self),
            through: Some(self.through()),
            foreign_key: self.foreign_key.as_str(),
            target_foreign_key: Some(self.target_foreign_key.as_str()),
            binding_key: Association::binding_key(self),
            target_binding_key: self.target_binding_name(),
            label: self.label,
            filtered: self.filter.is_some(),
            finder: self.finder.is_some(),
            sort: self.sort_names(),
        }
    }

    fn verify(&self, owner: &EntityMeta, registry: &Registry) {
        registry.check_declared_repo::<S>(&owner.name, self.name, "own");
        registry.check_declared_repo::<T>(&owner.name, self.name, "target");
        registry.check_declared_repo::<J>(&owner.name, self.name, "join table");
        require_id_key::<S>(&owner.name, self.name, "parent");
        require_id_key::<T>(&owner.name, self.name, "target");
        let target = require_target(self, owner, registry);
        let through = self.through();
        let Some(middle) = registry.meta(through) else {
            panic!(
                "{}: association {}: join table {} is not registered",
                owner.name, self.name, through
            );
        };
        let foreign_key = self.foreign_key.as_str();
        let target_foreign_key = self.target_foreign_key.as_str();
        for column in [foreign_key, target_foreign_key] {
            if !middle.fields.iter().any(|f| f.name == column) {
                panic!(
                    "{}: association {}: foreign key column {} does not exist on {}",
                    owner.name, self.name, column, through
                );
            }
        }
        match self.binding_key {
            Some(binding) => check_binding_key_type(
                &middle.name,
                foreign_key,
                middle,
                binding.as_str(),
                owner,
                K::KIND,
            ),
            None => check_key_type(&middle.name, foreign_key, middle, owner.key),
        }
        match self.target_binding_key {
            Some(binding) => check_binding_key_type(
                &middle.name,
                target_foreign_key,
                middle,
                binding.as_str(),
                target,
                TK::KIND,
            ),
            None => check_key_type(&middle.name, target_foreign_key, middle, target.key),
        }
    }

    async fn usable(&self, ctx: &Context) -> Result<bool, RepoError> {
        Ok(can_view::<J>(ctx).await?
            && can_view::<T>(ctx).await?
            && can_contain::<S>(ctx, self.name).await?)
    }

    fn association_type(&self) -> AssociationType {
        AssociationType::ManyToMany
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

    fn join_ops(&self) -> Option<Arc<dyn TargetOps>> {
        Some(ops_of::<J>())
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
        super::reference::restrict::<J>(ctx, self.name, self.foreign_key, parent, physical).await
    }
}

async fn matching<S: GuardedRepo, J: GuardedRepo, T: GuardedRepo, K: RowKey, TK: RowKey>(
    association: &ManyToManyOf<S, J, T, K, TK>,
    ctx: &Context,
    target: Condition,
    unchecked: bool,
) -> Result<Condition, RepoError> {
    let (filter, _) = association.association_query(ctx).await?;
    let mut condition = Condition::all().add(target);
    if let Some(filter) = filter {
        condition = condition.add(filter);
    }
    let binding = association.target_binding_column().as_str();
    let target = target_subquery_of::<T>(ctx, unchecked, binding, condition).await?;
    let to_target = Condition::all()
        .add(Expr::col(Alias::new(association.target_foreign_key.as_str())).in_subquery(target));
    let column = association.foreign_key.as_str();
    let links = target_subquery_of::<J>(ctx, unchecked, column, to_target).await?;
    Ok(Condition::all().add(association.binding_column().in_subquery(links)))
}

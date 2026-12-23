use std::any::Any;

use super::built_in::{BuiltIn, WrittenKey};
use super::load::narrowed;
use super::typed::{order_names, require_single_key};
use super::util::{can_view, target_subquery};
use super::{
    Association, AssociationType, Cardinality, ManyToManyOf, RelationInfo, RelationKind,
    check_binding_key_type, check_key_type, require_target,
};
use crate::context::Context;
use crate::dome::Dome;
use crate::key::RowKey;
use crate::registry::{EntityMeta, Registry};
use crate::repo::{RepoError, typed_contain};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::{Alias, Expr};
use sea_orm::{ColumnTrait, Condition, EntityTrait, ExprTrait, IdenStatic, Order};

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
            filtered: self.filter.is_some(),
            finder: self.finder.is_some(),
            sort: self.sort_names(),
        }
    }

    fn verify(&self, owner: &EntityMeta, registry: &Registry) {
        registry.check_declared_dome::<S>(&owner.name, self.name, "own");
        registry.check_declared_dome::<T>(&owner.name, self.name, "target");
        registry.check_declared_dome::<J>(&owner.name, self.name, "join table");
        require_single_key::<S>(&owner.name, self.name, "parent");
        require_single_key::<T>(&owner.name, self.name, "target");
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
        Ok(can_view::<J>(ctx).await? && can_view::<T>(ctx).await?)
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
        matching(self, ctx, target).await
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

async fn matching<S: Dome, J: Dome, T: Dome, K: RowKey, TK: RowKey>(
    association: &ManyToManyOf<S, J, T, K, TK>,
    ctx: &Context,
    target: Condition,
) -> Result<Condition, RepoError> {
    let condition = narrowed::<T>(target, association.association_query(ctx).await?);
    let binding = association.target_binding_column().as_str();
    let target = target_subquery::<T>(ctx, binding, condition).await?;
    let to_target = Condition::all()
        .add(Expr::col(Alias::new(association.target_foreign_key.as_str())).in_subquery(target));
    let column = association.foreign_key.as_str();
    let links = target_subquery::<J>(ctx, column, to_target).await?;
    Ok(Condition::all().add(association.binding_column().in_subquery(links)))
}

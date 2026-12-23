use std::any::Any;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, Condition, EntityTrait, IdenStatic, Order};

use super::built_in::{BuiltIn, ReferenceCheck, WrittenKey};
use super::load::narrowed;
use super::reference::{selectable, selectable_by};
use super::typed::{order_names, require_single_key};
use super::util::{can_view, own_column, target_subquery};
use super::{
    Association, AssociationType, BelongsToOf, Cardinality, RelationInfo, RelationKind,
    check_binding_key_type, check_key_type, require_target,
};
use crate::context::Context;
use crate::dome::Dome;
use crate::key::{RowId, RowKey};
use crate::meta::column_named;
use crate::policy::resolve;
use crate::registry::{EntityMeta, Registry};
use crate::repo::{RepoError, typed_contain};

/// Whether the viewer may read the foreign key column of `S` in every row: it exists, is not
/// `hidden`, `column_access` lets it be read and sets no `read_where` on it.
///
/// The target's primary key (or binding key) is the foreign key value, so reading the target in a
/// row where the foreign key is hidden would reveal it. A foreign key readable only in some rows therefore makes
/// the association unusable, as one hidden at table level does.
pub(crate) async fn foreign_key_readable<S: Dome>(
    ctx: &Context,
    foreign_key: &str,
) -> Result<bool, RepoError> {
    let Some(source) = ctx.registry().dome::<S>() else {
        return Ok(false);
    };
    let access = resolve::column_access(ctx, &*source).await?;
    let hidden = ctx
        .registry()
        .meta_of::<S::Entity>()
        .and_then(|m| m.fields.iter().find(|f| f.name == foreign_key))
        .is_some_and(|f| f.hidden);
    Ok(column_named::<S::Entity>(foreign_key).is_some()
        && !hidden
        && access.can_read_named(foreign_key)
        && access.read_scope_named(foreign_key).is_none())
}

#[async_trait]
impl<S: Dome, T: Dome, K: RowKey> Association for BelongsToOf<S, T, K>
where
    <S::Entity as EntityTrait>::Column: Send + Sync,
{
    fn name(&self) -> &'static str {
        self.name
    }

    fn target(&self) -> &'static str {
        <T as Dome>::dome_name()
    }

    fn cardinality(&self) -> Cardinality {
        Cardinality::One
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
        registry.check_declared_dome::<S>(&owner.name, self.name, "own");
        registry.check_declared_dome::<T>(&owner.name, self.name, "target");
        require_single_key::<T>(&owner.name, self.name, "target");
        let target = require_target(self, owner, registry);
        match self.binding_key {
            Some(binding) => check_binding_key_type(
                &owner.name,
                self.foreign_key.as_str(),
                owner,
                binding.as_str(),
                target,
                K::KIND,
            ),
            None => check_key_type(&owner.name, self.foreign_key.as_str(), owner, target.key),
        }
    }

    fn association_type(&self) -> AssociationType {
        AssociationType::ManyToOne
    }

    async fn read_order(&self, ctx: &Context) -> Result<Vec<(&'static str, Order)>, RepoError> {
        Ok(order_names(self.association_query(ctx).await?.1))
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

    async fn matching_condition(
        &self,
        ctx: &Context,
        target: Condition,
    ) -> Result<Condition, RepoError> {
        matching::<S, T, K>(self, ctx, target).await
    }
}

impl<S: Dome, T: Dome, K: RowKey> BuiltIn for BelongsToOf<S, T, K>
where
    <S::Entity as EntityTrait>::Column: Send + Sync,
{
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
}

#[async_trait]
impl<S: Dome, T: Dome, K: RowKey> ReferenceCheck for BelongsToOf<S, T, K>
where
    <S::Entity as EntityTrait>::Column: Send + Sync,
{
    fn name(&self) -> &'static str {
        self.name
    }

    fn foreign_key(&self) -> &'static str {
        self.foreign_key.as_str()
    }

    async fn check_exists(&self, ctx: &Context, id: &RowId) -> Result<bool, RepoError> {
        match self.binding_key {
            None => selectable::<T>(ctx, id).await,
            Some(binding) => selectable_by::<T, K>(ctx, binding, id, None).await,
        }
    }
}

async fn matching<S: Dome, T: Dome, K: RowKey>(
    association: &BelongsToOf<S, T, K>,
    ctx: &Context,
    target: Condition,
) -> Result<Condition, RepoError> {
    let column = association.binding_column().as_str();
    let condition = narrowed::<T>(target, association.association_query(ctx).await?);
    let sub = target_subquery::<T>(ctx, column, condition).await?;
    let foreign_key = own_column::<S>(association.foreign_key.as_str())?;
    Ok(Condition::all().add(foreign_key.in_subquery(sub)))
}

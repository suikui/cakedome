use crate::repo::GuardedRepo;
use std::any::Any;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::ValueType;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DbErr, EntityTrait, IdenStatic, ModelTrait, Order,
};
use serde_json::Value as Json;

use super::reference::{selectable, selectable_by};
use super::typed::{order_names, require_id_key};
use super::util::{can_contain, can_view, own_column, target_subquery_of};
use super::util::{handle_of, primary_column};
use super::{
    Association, AssociationType, BelongsToOf, Cardinality, NestedScope, PreparedChildren,
    PreparedParent, RelationInfo, RelationInput, RelationKind, check_binding_key_type,
    check_key_type, prepare_parent_fn, require_target,
};
use crate::context::Context;
use crate::key::{Key, RowId, RowKey};
use crate::marshal::FieldErrors;
use crate::meta::column_named;
use crate::patch::{PatchError, prepare_parent};
use crate::policy::resolve;
use crate::registry::{EntityMeta, Registry};
use crate::repo::{Repo, RepoEntity, RepoError, RowHooks, typed_contain};

/// Whether the viewer may read the foreign key column of `S` in every row: it exists, is not
/// `hidden`, the column Policy lets it be read and sets no `read_where` on it.
///
/// The target's primary key (or binding key) is the foreign key value, so reading the target in a
/// row where the foreign key is hidden would reveal it. A foreign key readable only in some rows therefore makes
/// the association unusable, as one hidden at table level does.
pub(crate) async fn foreign_key_readable<S: GuardedRepo>(
    ctx: &Context,
    foreign_key: &str,
) -> Result<bool, RepoError> {
    let Some(source) = ctx.registry().repo::<S>() else {
        return Ok(false);
    };
    let access = resolve::columns(ctx, &*source).await?;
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
impl<S: GuardedRepo, T: GuardedRepo, K: RowKey> Association for BelongsToOf<S, T, K>
where
    <S::Entity as EntityTrait>::Column: Send + Sync,
{
    fn name(&self) -> &'static str {
        self.name
    }

    fn target(&self) -> &'static str {
        <T as Repo>::repo_name()
    }

    fn cardinality(&self) -> Cardinality {
        Cardinality::One
    }

    fn owner_foreign_key(&self) -> Option<&'static str> {
        Some(self.foreign_key.as_str())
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
            label: None,
            save: None,
            filtered: false,
            finder: self.finder.is_some(),
            sort: Vec::new(),
            dependent: false,
            cascade_callbacks: true,
        }
    }

    async fn usable(&self, ctx: &Context) -> Result<bool, RepoError> {
        Ok(
            foreign_key_readable::<S>(ctx, self.foreign_key.as_str()).await?
                && can_contain::<S>(ctx, self.name).await?
                && can_view::<T>(ctx).await?,
        )
    }

    fn verify(&self, owner: &EntityMeta, registry: &Registry) {
        registry.check_declared_repo::<S>(&owner.name, self.name, "own");
        registry.check_declared_repo::<T>(&owner.name, self.name, "target");
        require_id_key::<T>(&owner.name, self.name, "target");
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

    fn read_input(
        &self,
        _ctx: &Context,
        value: &Json,
        _errors: &mut FieldErrors,
        scope: &NestedScope,
    ) -> Result<RelationInput, PatchError> {
        if !self.save {
            return Ok(RelationInput::Ignored);
        }
        if value.is_null() {
            return Ok(RelationInput::ReadOnly);
        }
        let row = value
            .as_object()
            .cloned()
            .ok_or_else(|| PatchError::BadRequest(format!("{} is not an object", self.name)))?;
        let (name, column) = (self.name, self.foreign_key.as_str());
        let binding = Association::binding_key(self);
        let scope = scope.clone();
        Ok(RelationInput::WriteParent(prepare_parent_fn(
            move |ctx: &Context| {
                Box::pin(async move {
                    prepare_parent::<T>(ctx, name, column, binding, &row, scope).await
                })
            },
        )))
    }

    async fn check_exists(&self, ctx: &Context, id: &RowId) -> Result<bool, RepoError> {
        // The association `finder` condition applies here too.
        let (extra, _) = self.association_query(ctx).await?;
        match (self.binding_key, extra) {
            (None, None) => selectable::<T>(ctx, id).await,
            (None, extra) => {
                selectable_by::<T, Key<T>>(ctx, primary_column::<T>(), id, extra).await
            }
            (Some(binding), extra) => selectable_by::<T, K>(ctx, binding, id, extra).await,
        }
    }

    async fn matching_condition(
        &self,
        ctx: &Context,
        target: Condition,
    ) -> Result<Condition, RepoError> {
        matching::<S, T, K>(self, ctx, target, false).await
    }

    async fn matching_condition_unchecked(
        &self,
        ctx: &Context,
        target: Condition,
    ) -> Result<Condition, RepoError> {
        matching::<S, T, K>(self, ctx, target, true).await
    }
}

async fn matching<S: GuardedRepo, T: GuardedRepo, K: RowKey>(
    association: &BelongsToOf<S, T, K>,
    ctx: &Context,
    target: Condition,
    unchecked: bool,
) -> Result<Condition, RepoError> {
    let column = association.binding_column().as_str();
    let (extra, _) = association.association_query(ctx).await?;
    let mut condition = Condition::all().add(target);
    if let Some(extra) = extra {
        condition = condition.add(extra);
    }
    let sub = target_subquery_of::<T>(ctx, unchecked, column, condition).await?;
    let foreign_key = own_column::<S>(association.foreign_key.as_str())?;
    Ok(Condition::all().add(foreign_key.in_subquery(sub)))
}

pub(crate) struct ParentRow<T: GuardedRepo> {
    pub(crate) name: &'static str,
    pub(crate) foreign_key: &'static str,
    pub(crate) binding_key: Option<&'static str>,
    pub(crate) am: <T::Entity as EntityTrait>::ActiveModel,
    pub(crate) parents: Vec<Box<dyn PreparedParent>>,
    /// Written after the target row.
    pub(crate) prepared: Vec<Box<dyn PreparedChildren>>,
}

#[async_trait]
impl<T, E> PreparedParent for ParentRow<T>
where
    T: GuardedRepo<Entity = E>,
    E: RepoEntity,
{
    fn foreign_key(&self) -> &'static str {
        self.foreign_key
    }

    async fn write(
        self: Box<Self>,
        ctx: &Context,
        unchecked: bool,
        errors: &mut FieldErrors,
    ) -> Result<Option<sea_orm::Value>, RepoError> {
        let ParentRow {
            name,
            binding_key,
            am,
            parents,
            prepared,
            ..
        } = *self;
        let adding = matches!(am.get(primary_column::<T>()), sea_orm::ActiveValue::NotSet);
        match handle_of::<T>(ctx, unchecked)
            .save_associated(
                am,
                None,
                parents,
                prepared,
                adding,
                RowHooks::WithAssociations,
            )
            .await
        {
            Ok(model) => {
                if let Some(binding) = binding_key {
                    let column = column_named::<E>(binding)
                        .ok_or_else(|| DbErr::Custom(format!("column {binding} does not exist")))?;
                    return Ok(Some(model.get(column)));
                }
                let key = <Key<T> as ValueType>::try_from(model.get(primary_column::<T>()))
                    .map_err(|_| DbErr::Custom("cannot read the primary key".to_string()))?;
                Ok(Some(sea_orm::Value::from(&key.into_row_id())))
            }
            Err(RepoError::Validation(e)) => {
                errors.merge_prefixed(name, e);
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}

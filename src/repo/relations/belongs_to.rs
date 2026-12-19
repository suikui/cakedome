//! belongsTo operations on the parent of a `RelationEdit`: `select` and `clear` of the row its
//! foreign key points at.

use std::marker::PhantomData;

use sea_orm::sea_query::IntoCondition;
use sea_orm::{ActiveModelTrait, ColumnTrait, Condition, ModelTrait};

use super::{RelationEdit, validation};
use crate::association::reference::{binding_values, matching_by, selectable};
use crate::association::util::{ColumnOf, ModelOf, row_id_of};
use crate::association::{Association, BelongsToOf, RelationCondition, resolve};
use crate::context::Context;
use crate::key::{Key, RowId, RowKey};
use crate::marshal::FieldErrors;
use crate::repo::{GuardedRepo, RepoEntity, RepoError, RepoHandle};

impl<'c, R, E> RepoHandle<'c, R>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
{
    /// Returns the belongsTo operations of `association` on the row `parent_id`.
    ///
    /// Each operation runs in its own edit: `edit_relations(parent_id)`, the operation of
    /// `BelongsToEdit`, then `finish`, or a rollback and the operation's error. The handle can run
    /// any number of operations; `unchecked` and `option` carry over to the edits.
    pub fn belongs_to<T: GuardedRepo, K: RowKey>(
        &self,
        association: BelongsToOf<R, T, K>,
        parent_id: Key<R>,
    ) -> BelongsToHandle<'c, R, T, K> {
        BelongsToHandle {
            handle: self.with_context(self.context()),
            association,
            parent_id,
            condition: None,
        }
    }
}

/// The belongsTo operations of one association on the parent of a `RelationEdit`. They only set
/// the parent's foreign key; add or change the target row through its own Repo first.
///
/// The declaration must match the registered one (`Db` error). Without `unchecked`, the
/// association must be `usable` (`Forbidden`). The parent is written like `RelationEdit::update`,
/// so its Edit policy, column permissions, `can_edit`, hooks and observers apply, and the write
/// replaces the touch at `finish`. Any `Err` makes the edit's `finish` fail.
pub struct BelongsToEdit<'e, R: GuardedRepo, T: GuardedRepo, K: RowKey> {
    edit: &'e mut RelationEdit<R>,
    association: BelongsToOf<R, T, K>,
}

impl<'e, R, E, T, K> BelongsToEdit<'e, R, T, K>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
    T: GuardedRepo,
    K: RowKey,
{
    pub(super) fn new(edit: &'e mut RelationEdit<R>, association: BelongsToOf<R, T, K>) -> Self {
        Self { edit, association }
    }

    /// Points the parent at the target `target` and returns the parent row: its foreign key gets
    /// the target's `binding_key` column, or its primary key. Writes nothing if it already points
    /// there.
    ///
    /// A target that is missing, does not match the association's `finder`, or (without
    /// `unchecked`) is not `selectable` is `invalid_ref` under `name`. The `finder` applies also
    /// when `unchecked`.
    pub async fn select(&mut self, target: Key<T>) -> Result<ModelOf<R>, RepoError> {
        let result = self.point_at(target).await;
        self.edit.record(result)
    }

    /// Sets the parent's foreign key to NULL and returns the parent row. Writes nothing if it is
    /// already NULL. A foreign key that is not nullable is `required` under `name`.
    pub async fn clear(&mut self) -> Result<ModelOf<R>, RepoError> {
        let result = self.unset().await;
        self.edit.record(result)
    }

    async fn point_at(&mut self, target: Key<T>) -> Result<ModelOf<R>, RepoError> {
        let edit = &mut *self.edit;
        let reference = Reference::open(&edit.tx, edit.unchecked, self.association).await?;
        let Some(value) = reference.target_value(target.into_row_id()).await? else {
            let messages = reference.ctx.registry().messages();
            let mut errors = FieldErrors::default();
            errors.add(
                reference.name,
                "invalid_ref",
                &messages.text("invalid_ref", &[]),
            );
            return Err(RepoError::Validation(errors));
        };
        if row_id_of(&edit.parent, reference.fk).as_ref() == Some(&value) {
            return Ok(edit.parent.clone());
        }
        let mut changes = <E::ActiveModel as ActiveModelTrait>::default();
        changes.try_set(reference.fk, (&value).into())?;
        edit.update_parent(changes).await
    }

    async fn unset(&mut self) -> Result<ModelOf<R>, RepoError> {
        let edit = &mut *self.edit;
        let reference = Reference::open(&edit.tx, edit.unchecked, self.association).await?;
        if !reference.fk.def().is_null() {
            let messages = reference.ctx.registry().messages();
            let mut errors = FieldErrors::default();
            errors.add(reference.name, "required", &messages.text("required", &[]));
            validation(errors)?;
        }
        if row_id_of(&edit.parent, reference.fk).is_none() {
            return Ok(edit.parent.clone());
        }
        let null = edit.parent.get(reference.fk).as_null();
        let mut changes = <E::ActiveModel as ActiveModelTrait>::default();
        changes.try_set(reference.fk, null)?;
        edit.update_parent(changes).await
    }
}

// The registered declaration of a belongsTo.
struct Reference<'a, R: GuardedRepo, T: GuardedRepo, K: RowKey> {
    ctx: &'a Context,
    unchecked: bool,
    name: &'static str,
    fk: ColumnOf<R>,
    binding: ColumnOf<T>,
    binds: bool,
    condition: RelationCondition,
    _key: PhantomData<fn() -> K>,
}

impl<'a, R: GuardedRepo, T: GuardedRepo, K: RowKey> Reference<'a, R, T, K> {
    async fn open(
        ctx: &'a Context,
        unchecked: bool,
        association: BelongsToOf<R, T, K>,
    ) -> Result<Self, RepoError> {
        let name = association.name();
        let registered = resolve::<R, BelongsToOf<R, T, K>>(ctx, name)?;
        if !unchecked && !Association::usable(registered, ctx).await? {
            return Err(RepoError::Forbidden);
        }
        Ok(Self {
            ctx,
            unchecked,
            name,
            fk: registered.foreign_key(),
            binding: registered.binding_column(),
            binds: Association::binding_key(registered).is_some(),
            condition: registered.relation_condition(),
            _key: PhantomData,
        })
    }

    // The foreign key value for the target `id`, checked like a new target of a many-to-many:
    // `None` if the target is missing, its `binding_key` value is NULL, it does not match the
    // association's condition, or (without `unchecked`) it is not `selectable`.
    async fn target_value(&self, id: RowId) -> Result<Option<RowId>, RepoError> {
        let value = if self.binds {
            let found =
                binding_values::<T>(self.ctx, self.binding, std::slice::from_ref(&id)).await?;
            match found.get(&id) {
                Some(value) => value.clone(),
                None => return Ok(None),
            }
        } else {
            id.clone()
        };
        // The condition applies also when `unchecked`, because it defines the association.
        if let Some(condition) = self.condition.condition(self.ctx).await? {
            let matched = matching_by::<T, K>(
                self.ctx,
                self.binding,
                std::slice::from_ref(&value),
                condition,
            )
            .await?;
            if !matched.contains(&value) {
                return Ok(None);
            }
        }
        if !self.unchecked && !selectable::<T>(self.ctx, &id).await? {
            return Ok(None);
        }
        Ok(Some(value))
    }
}

/// The belongsTo operations of one association on one parent row, from `RepoHandle::belongs_to`.
/// Each operation opens and finishes its own edit; see `BelongsToEdit` for what it does.
pub struct BelongsToHandle<'c, R: GuardedRepo, T: GuardedRepo, K: RowKey> {
    handle: RepoHandle<'c, R>,
    association: BelongsToOf<R, T, K>,
    parent_id: Key<R>,
    condition: Option<Condition>,
}

impl<'c, R, E, T, K> BelongsToHandle<'c, R, T, K>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
    T: GuardedRepo,
    K: RowKey,
{
    /// Makes each operation open its edit with `edit_relations_if`, so it fails with `Conflict`
    /// unless the parent meets `condition` when the operation starts.
    pub fn only_if(mut self, condition: impl IntoCondition) -> Self {
        self.condition = Some(condition.into_condition());
        self
    }

    /// Runs `BelongsToEdit::select` in its own edit.
    pub async fn select(&self, target: Key<T>) -> Result<ModelOf<R>, RepoError> {
        let mut edit = self.open().await?;
        let result = edit.belongs_to(self.association).select(target).await;
        edit.conclude(result).await
    }

    /// Runs `BelongsToEdit::clear` in its own edit.
    pub async fn clear(&self) -> Result<ModelOf<R>, RepoError> {
        let mut edit = self.open().await?;
        let result = edit.belongs_to(self.association).clear().await;
        edit.conclude(result).await
    }

    async fn open(&self) -> Result<RelationEdit<R>, RepoError> {
        match &self.condition {
            Some(condition) => {
                self.handle
                    .edit_relations_if(self.parent_id.clone(), condition.clone())
                    .await
            }
            None => self.handle.edit_relations(self.parent_id.clone()).await,
        }
    }
}

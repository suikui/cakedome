//! belongsTo operations: `select` and `clear` of the row the foreign key points at, written as an
//! update of the row that holds the foreign key.

use std::marker::PhantomData;

use sea_orm::{ActiveModelTrait, ColumnTrait, Value};

use crate::association::reference::{binding_values, matching_by, selectable};
use crate::association::util::{ColumnOf, ModelOf};
use crate::association::{Association, BelongsToOf, RelationCondition, primary_column, resolve};
use crate::context::Context;
use crate::key::{Key, RowId, RowKey};
use crate::marshal::FieldErrors;
use crate::policy::Action;
use crate::repo::guard::{authorize, registered};
use crate::repo::{Repo, RepoEntity, RepoError, RepoHandle};

impl<'c, R, E> RepoHandle<'c, R>
where
    R: Repo<Entity = E>,
    E: RepoEntity,
{
    /// Returns the belongsTo operations of `association` on the row `id`, which holds the foreign
    /// key.
    pub fn belongs_to<T: Repo, K: RowKey>(
        &self,
        association: BelongsToOf<R, T, K>,
        id: Key<R>,
    ) -> BelongsToHandle<'c, R, T, K> {
        BelongsToHandle {
            handle: self.with_context(self.context()),
            association,
            id,
        }
    }
}

/// The belongsTo operations of one association on one row, from `RepoHandle::belongs_to`. They
/// only set the row's foreign key; add or change the target row through its own Repo first.
///
/// The declaration must match the registered one (`Db` error), and the association must be
/// `usable` (`Forbidden`). The row is updated like `RepoHandle::update`, in its own transaction (a
/// savepoint inside one): its `can(Edit)`, `row_access(Edit)` and `before_find` (`NotFound` if
/// missing), the column permission of the foreign key, validation (the reference check
/// included), hooks and observers apply. The target row is never changed.
pub struct BelongsToHandle<'c, R: Repo, T: Repo, K: RowKey> {
    handle: RepoHandle<'c, R>,
    association: BelongsToOf<R, T, K>,
    id: Key<R>,
}

impl<'c, R, E, T, K> BelongsToHandle<'c, R, T, K>
where
    R: Repo<Entity = E>,
    E: RepoEntity,
    T: Repo,
    K: RowKey,
{
    /// Points the row at the target `target` and returns the row: its foreign key gets the
    /// target's `binding_key` column, or its primary key. Writes nothing if it already points
    /// there.
    ///
    /// A target that is missing, does not match the association's `finder`, or is not
    /// `selectable` is `invalid_ref` under `name`.
    pub async fn select(&self, target: Key<T>) -> Result<ModelOf<R>, RepoError> {
        let ctx = self.handle.context();
        registered::<R>(ctx)?;
        let tx = ctx.begin_write().await?;
        let result = async {
            authorize::<R>(&tx, Action::Edit).await?;
            let reference = Reference::open(&tx, self.association).await?;
            let Some(value) = reference.target_value(target.into_row_id()).await? else {
                return Err(reference.error("invalid_ref"));
            };
            self.set_key(&tx, reference.fk, Value::from(&value)).await
        }
        .await;
        tx.finish(result).await
    }

    /// Sets the row's foreign key to NULL and returns the row. Writes nothing if it is already
    /// NULL. A foreign key that is not nullable is `required` under `name`.
    pub async fn clear(&self) -> Result<ModelOf<R>, RepoError> {
        let ctx = self.handle.context();
        registered::<R>(ctx)?;
        let tx = ctx.begin_write().await?;
        let result = async {
            authorize::<R>(&tx, Action::Edit).await?;
            let reference = Reference::open(&tx, self.association).await?;
            if !reference.fk.def().is_null() {
                return Err(reference.error("required"));
            }
            self.set_key(&tx, reference.fk, K::null()).await
        }
        .await;
        tx.finish(result).await
    }

    // Updates the foreign key like `RepoHandle::update`, but writes nothing if it already has
    // `value`.
    async fn set_key(
        &self,
        ctx: &Context,
        fk: ColumnOf<R>,
        value: Value,
    ) -> Result<ModelOf<R>, RepoError> {
        let mut changes = <E::ActiveModel as ActiveModelTrait>::default();
        changes.try_set(primary_column::<R>(), self.id.clone().into())?;
        changes.try_set(fk, value)?;
        self.handle
            .with_context(ctx)
            .save_patch_row(changes, None, false)
            .await
    }
}

// The registered declaration of a belongsTo.
struct Reference<'a, R: Repo, T: Repo, K: RowKey> {
    ctx: &'a Context,
    name: &'static str,
    fk: ColumnOf<R>,
    binding: ColumnOf<T>,
    binds: bool,
    condition: RelationCondition,
    _key: PhantomData<fn() -> K>,
}

impl<'a, R: Repo, T: Repo, K: RowKey> Reference<'a, R, T, K> {
    async fn open(ctx: &'a Context, association: BelongsToOf<R, T, K>) -> Result<Self, RepoError> {
        let name = association.name();
        let registered = resolve::<R, BelongsToOf<R, T, K>>(ctx, name)?;
        if !Association::usable(registered, ctx).await? {
            return Err(RepoError::Forbidden);
        }
        Ok(Self {
            ctx,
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
    // association's condition, or it is not `selectable`.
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
        if !selectable::<T>(self.ctx, &id).await? {
            return Ok(None);
        }
        Ok(Some(value))
    }

    fn error(&self, code: &'static str) -> RepoError {
        let mut errors = FieldErrors::default();
        errors.add(
            self.name,
            code,
            &self.ctx.registry().messages().text(code, &[]),
        );
        RepoError::Validation(errors)
    }
}

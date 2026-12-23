//! belongsTo operations: `select` and `clear` of the row the foreign key points at, written as an
//! update of the row that holds the foreign key.

use sea_orm::{ActiveModelTrait, ColumnTrait, Value};

use crate::association::reference::{binding_values, matching_by, selectable};
use crate::association::util::{ColumnOf, ModelOf};
use crate::association::{Association, BelongsToOf, primary_column, resolve};
use crate::context::Context;
use crate::dome::{Dome, DomeEntity};
use crate::key::{Key, RowId, RowKey};
use crate::policy::Action;
use crate::repo::guard::authorize;
use crate::repo::{Repo, RepoError};

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    /// Returns the belongsTo operations of `association` on the row `id`, which holds the foreign
    /// key.
    pub fn belongs_to<T: Dome, K: RowKey>(
        &self,
        association: BelongsToOf<D, T, K>,
        id: Key<D>,
    ) -> BelongsToHandle<'c, D, T, K> {
        BelongsToHandle {
            handle: self.with_context(self.context()),
            association,
            id,
        }
    }
}

/// The belongsTo operations of one association on one row, from `Repo::belongs_to`. They
/// only set the row's foreign key; add or change the target row through its own Dome first.
///
/// The declaration must match the registered one (`Db` error), and the association must be
/// `usable` (`Forbidden`). The row is updated like `Repo::update`, in its own transaction or the
/// one it is called in, which an `Err` fails: its `can(Edit)`, `row_access(Edit)` and `before_find`
/// (`NotFound` if missing), the column permission of the foreign key, validation (the reference
/// check of a save included, which applies no `finder`), hooks and observers apply. The target row
/// is never changed.
pub struct BelongsToHandle<'c, D: Dome, T: Dome, K: RowKey> {
    handle: Repo<'c, D>,
    association: BelongsToOf<D, T, K>,
    id: Key<D>,
}

impl<'c, D, E, T, K> BelongsToHandle<'c, D, T, K>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
    T: Dome,
    K: RowKey,
{
    /// Points the row at the target `target` and returns the row: its foreign key gets the
    /// target's `binding_key` column, or its primary key. Writes nothing if it already points
    /// there.
    ///
    /// A target that is missing, does not match the association's `finder`, or is not
    /// `selectable` is `invalid_ref` under `name`. Only this association's `finder` applies, not
    /// that of another association on the same foreign key.
    pub async fn select(&self, target: Key<T>) -> Result<ModelOf<D>, RepoError> {
        self.handle
            .write(async |repo| {
                authorize::<D>(repo.context(), Action::Edit).await?;
                let reference = Reference::open(repo.context(), self.association).await?;
                let Some(value) = reference.target_value(target.into_row_id()).await? else {
                    return Err(reference.error("invalid_ref"));
                };
                let fk = reference.association.foreign_key();
                self.set_key(&repo, fk, Value::from(&value)).await
            })
            .await
    }

    /// Sets the row's foreign key to NULL and returns the row. Writes nothing if it is already
    /// NULL. A foreign key that is not nullable is `required` under `name`.
    pub async fn clear(&self) -> Result<ModelOf<D>, RepoError> {
        self.handle
            .write(async |repo| {
                authorize::<D>(repo.context(), Action::Edit).await?;
                let reference = Reference::open(repo.context(), self.association).await?;
                let fk = reference.association.foreign_key();
                if !fk.def().is_null() {
                    return Err(reference.error("required"));
                }
                self.set_key(&repo, fk, K::null()).await
            })
            .await
    }

    // Updates the foreign key like `Repo::update`, but writes nothing if it already has
    // `value`.
    async fn set_key(
        &self,
        repo: &Repo<'_, D>,
        fk: ColumnOf<D>,
        value: Value,
    ) -> Result<ModelOf<D>, RepoError> {
        let mut changes = <E::ActiveModel as ActiveModelTrait>::default();
        changes.try_set(primary_column::<D>(), self.id.clone().into())?;
        changes.try_set(fk, value)?;
        repo.save_patch_row(changes, None, false).await
    }
}

// The registered declaration of a belongsTo.
struct Reference<'a, D: Dome, T: Dome, K: RowKey> {
    ctx: &'a Context,
    association: &'a BelongsToOf<D, T, K>,
}

impl<'a, D: Dome, T: Dome, K: RowKey> Reference<'a, D, T, K> {
    async fn open(ctx: &'a Context, association: BelongsToOf<D, T, K>) -> Result<Self, RepoError> {
        let association = resolve::<D, BelongsToOf<D, T, K>>(ctx, association.name())?;
        if !Association::usable(association, ctx).await? {
            return Err(RepoError::Forbidden);
        }
        Ok(Self { ctx, association })
    }

    // The foreign key value for the target `id`, checked like a new target of a many-to-many:
    // `None` if the target is missing, its `binding_key` value is NULL, it does not match the
    // association's condition, or it is not `selectable`.
    async fn target_value(&self, id: RowId) -> Result<Option<RowId>, RepoError> {
        let binding = self.association.binding_column();
        let value = if Association::binding_key(self.association).is_some() {
            let found = binding_values::<T>(self.ctx, binding, std::slice::from_ref(&id)).await?;
            match found.get(&id) {
                Some(value) => value.clone(),
                None => return Ok(None),
            }
        } else {
            id.clone()
        };
        if let Some(condition) = self.association.association_query(self.ctx).await?.0 {
            let matched =
                matching_by::<T, K>(self.ctx, binding, std::slice::from_ref(&value), condition)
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
        RepoError::invalid(
            self.ctx.registry().messages(),
            self.association.name(),
            code,
        )
    }
}

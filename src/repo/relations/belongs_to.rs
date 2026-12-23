//! belongsTo operations: `select` and `clear` of the row the foreign key points at, written as an
//! update of the row that holds the foreign key.

use sea_orm::{ActiveModelTrait, ColumnTrait, Value};

use crate::association::reference::selectable_row;
use crate::association::{Association, BelongsToOf, resolve};
use crate::context::Context;
use crate::dome::{Dome, DomeEntity};
use crate::key::{Key, RowId, RowKey};
use crate::policy::Action;
use crate::repo::guard::authorize;
use crate::repo::{Repo, RepoError, UpdateOptions};
use crate::row::{ColumnOf, ModelOf, check_key, primary_column, row_id_of};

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
    /// that of another association on the same foreign key. A foreign key that is also the primary
    /// key cannot be changed: a target with another value is `ManagedColumn`.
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
        changes.try_set(fk, value)?;
        // The foreign key may itself be the primary key.
        let key: Value = self.id.clone().into();
        check_key::<D>(&changes, &key)?;
        changes.try_set(primary_column::<D>(), key)?;
        repo.update_row(changes, UpdateOptions::skip_unchanged())
            .await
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

    // The foreign key value for the target `id`: `None` if the target is missing, does not match
    // the association's condition or is not `selectable`, or if its `binding_key` value is NULL.
    //
    // All of it is read from the row `id`, as other rows can have the same `binding_key` value.
    async fn target_value(&self, id: RowId) -> Result<Option<RowId>, RepoError> {
        let query = self.association.association_query(self.ctx).await?;
        let row = selectable_row::<T>(self.ctx, &id, query.condition).await?;
        Ok(row.and_then(|row| row_id_of(&row, self.association.binding_column())))
    }

    fn error(&self, code: &'static str) -> RepoError {
        RepoError::invalid(
            self.ctx.registry().messages(),
            self.association.name(),
            code,
        )
    }
}

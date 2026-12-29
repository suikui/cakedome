//! belongsTo operations: `select` and `clear` of the row the foreign key points at, written as an
//! update of the row that holds the foreign key.

use sea_orm::{ActiveModelTrait, Value};

use super::takes_null;
use crate::association::reference::selectable_row;
use crate::association::{BelongsToOf, registered_declaration};
use crate::context::Context;
use crate::dome::{Dome, DomeEntity};
use crate::key::{ColumnKey, Key, RowId, RowKey};
use crate::marshal::WriteMode;
use crate::policy::Action;
use crate::repo::entry::Opened;
use crate::repo::guard::DeletedRows;
use crate::repo::{Checked, Repo, RepoError};
use crate::row::{ModelOf, is_primary, row_id_of};

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    /// Returns the belongsTo operations of `association` on the row `id`, which holds the foreign
    /// key.
    pub fn belongs_to<T: Dome, K: ColumnKey>(
        &self,
        association: BelongsToOf<D, T, K>,
        id: Key<D>,
    ) -> BelongsToHandle<'c, D, T, K> {
        BelongsToHandle {
            repo: self.with_context(self.context()),
            association,
            id,
        }
    }
}

/// The belongsTo operations of one association on one row, from `Repo::belongs_to`. They
/// only set the row's foreign key; add or change the target row through its own Dome first.
///
/// The declaration must match the registered one: otherwise it is a `Usage` error, before the write
/// begins. The row is then updated like `Repo::update`, which also tells what stays after an `Err`.
/// It checks in this order: `can(Edit)` and that the association is usable (`Forbidden`), the row
/// within `row_access(Edit)` and `before_find` (`NotFound` if missing), the column permission of the
/// foreign key (`Forbidden`), then the target of `select`. Validation (the reference check of a save
/// included, which applies no `finder`), hooks and observers follow. The target row is never changed.
///
/// With a `binding_key`, `select` reads the target's value of that column once, when it begins. Do
/// not give the value to another row in a hook that runs in it: it succeeds, and the row refers to
/// that other row.
pub struct BelongsToHandle<'c, D: Dome, T: Dome, K: ColumnKey> {
    repo: Repo<'c, D>,
    association: BelongsToOf<D, T, K>,
    id: Key<D>,
}

impl<'c, D, E, T, K> BelongsToHandle<'c, D, T, K>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
    T: Dome,
    K: ColumnKey,
{
    /// Points the row at the target `target` and returns the row: its foreign key gets the
    /// target's `binding_key` column, or its primary key. Writes nothing if it already points
    /// there.
    ///
    /// A target that is missing, does not match the association's `finder`, or is not
    /// `selectable` is `invalid_ref` under `name`. Only this association's `finder` applies, not
    /// that of another association on the same foreign key. A foreign key that is also the primary
    /// key, or one of its columns, cannot be changed: a target with another value is `ManagedColumn`.
    pub async fn select(&self, target: Key<T>) -> Result<ModelOf<D>, RepoError> {
        self.write(async |reference| {
            let value = reference.target_value(target.into_row_id()).await?;
            match value {
                Some(value) => Ok(value.column_value()),
                None => Err(reference.error("invalid_ref")),
            }
        })
        .await
    }

    /// Sets the row's foreign key to NULL and returns the row. Writes nothing if it is already
    /// NULL. A foreign key that is not nullable, in the table or by its Rust type, is `required` under
    /// `name`.
    pub async fn clear(&self) -> Result<ModelOf<D>, RepoError> {
        self.write(async |reference| {
            if !takes_null::<D>(reference.ctx, reference.association.foreign_key())? {
                return Err(reference.error("required"));
            }
            Ok(K::null())
        })
        .await
    }

    // Updates the foreign key to `value`, found once the row is read and its foreign key may be
    // written.
    async fn write(
        &self,
        value: impl AsyncFnOnce(Reference<'_, D, T, K>) -> Result<Value, RepoError>,
    ) -> Result<ModelOf<D>, RepoError> {
        let ctx = self.repo.context();
        let none = <E::ActiveModel as ActiveModelTrait>::default();
        let mut changes = Checked::new(ctx, none, WriteMode::Edit)?;
        let association =
            registered_declaration::<D, BelongsToOf<D, T, K>>(ctx, self.association.name())?;
        let fk = association.foreign_key();
        self.repo
            .write(async |repo| {
                let ctx = repo.context();
                let id = self.id.clone();
                let Opened { guard, row, .. } = repo
                    .open(Action::Edit, Some(association), id, DeletedRows::Without)
                    .await?;
                // As in any update, the primary key takes no column permission.
                if !is_primary::<D>(fk) && !guard.column_access(ctx).await?.can_write(fk) {
                    return Err(RepoError::Forbidden);
                }
                changes.set_key(fk, value(Reference { ctx, association }).await?)?;
                changes.check_key(&self.id)?;
                repo.write_changes(guard, row, changes, None).await
            })
            .await
    }
}

// The registered declaration of a belongsTo.
struct Reference<'a, D: Dome, T: Dome, K: ColumnKey> {
    ctx: &'a Context,
    association: &'a BelongsToOf<D, T, K>,
}

impl<D: Dome, T: Dome, K: ColumnKey> Reference<'_, D, T, K> {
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

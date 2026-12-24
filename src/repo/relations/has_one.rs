//! hasOne operations: `insert`, `update`, `delete` and `nullify` of the one current row.

use sea_orm::EntityTrait;

use super::children::{Children, checked_child, run_on_children};
use crate::association::HasOneOf;
use crate::dome::{Dome, DomeEntity};
use crate::key::{Key, RowId, RowKey};
use crate::marshal::WriteMode;
use crate::repo::{Checked, Repo, RepoError};
use crate::row::{ModelOf, row_key};

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    /// Returns the hasOne operations of `association` on the row `parent_id`.
    ///
    /// Each operation checks the parent like those of `has_many`, in its own transaction or the one
    /// it is called in: the parent needs only `can(View)` and `row_access(View)`, and is not
    /// written. As described there, an `Err` fails the transaction it joined, and a unique index on
    /// the foreign key keeps the row single.
    pub fn has_one<C: Dome, K: RowKey>(
        &self,
        association: HasOneOf<D, C, K>,
        parent_id: Key<D>,
    ) -> HasOneHandle<'c, D, C, K> {
        HasOneHandle {
            repo: self.with_context(self.context()),
            association,
            parent_id,
        }
    }
}

/// The hasOne operations of one association on one parent row, from `Repo::has_one`.
///
/// The declaration must match the registered one and have no `filter` or `finder`: such a
/// declaration is read-only, and every operation returns a `Usage` error before writing. The
/// association must be usable (`Forbidden`). The row is read and written through the child
/// Dome, so its permissions, validation, hooks and observers apply; the foreign key is set from
/// the parent and a `Set` one is a `ManagedColumn`. Validation error keys of the row are its
/// column names, without a prefix; an error of the association itself, such as `duplicate`, is
/// under `name`.
///
/// Every operation first tells the current row: the row with the parent's value in the foreign
/// key that is not soft-deleted, read from the table itself. More than one such row is a `Usage`
/// error. A row hidden by the child Dome's `row_access(View)` or `before_find` makes the operation
/// `Forbidden`. `update`, `delete` and `nullify` then read the row again and are `NotFound` if it
/// is no longer the parent's.
pub struct HasOneHandle<'c, D: Dome, C: Dome, K: RowKey> {
    repo: Repo<'c, D>,
    association: HasOneOf<D, C, K>,
    parent_id: Key<D>,
}

impl<'c, D, E, C, K> HasOneHandle<'c, D, C, K>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
    C: Dome,
    K: RowKey,
{
    /// Inserts the row with the parent's value in the foreign key and returns it. The caller needs no
    /// permission to write that column.
    ///
    /// A current row is `duplicate` under `name`, and a NULL parent `binding_key` value is
    /// `invalid` under `name`. With a unique index on the foreign key, a row saved at the same time
    /// makes it `Duplicate`.
    pub async fn insert(
        &self,
        am: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let am = checked_child(&self.repo, self.association, am, WriteMode::Add)?;
        self.run(async |children| children.insert_one(am).await)
            .await
    }

    /// Updates the current row and returns it.
    ///
    /// Every column set in `changes` is checked against the child Dome's column permissions, even
    /// one equal to the current row (`Forbidden`). Then values equal to the current row are left
    /// out: if none differ, nothing is written, no hook or observer runs and the current row is
    /// returned.
    ///
    /// Without a current row it is `NotFound`; a primary key other than the current row's is a
    /// `ManagedColumn`.
    pub async fn update(
        &self,
        changes: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let changes = checked_child(&self.repo, self.association, changes, WriteMode::Edit)?;
        self.run(async |children| children.update_one(changes).await)
            .await
    }

    /// Deletes the current row like the child Dome's `Repo::delete`, soft or hard as its lifecycle
    /// says. Without a current row it is `NotFound`.
    pub async fn delete(&self) -> Result<(), RepoError> {
        self.run(async |children| {
            let id = children.require_current().await?;
            children.delete(id).await
        })
        .await
    }

    /// Sets the foreign key of the current row to NULL through the child Dome's `Repo::update` and
    /// keeps the row, so its Edit permission and column permissions apply. Without a current row
    /// it is `NotFound`.
    ///
    /// A foreign key that is not nullable is `required` under `name`; the row is not deleted
    /// instead. If `before_save` sets the foreign key to another value or leaves it `NotSet`, the
    /// save goes on and its result is the app's responsibility.
    pub async fn nullify(&self) -> Result<(), RepoError> {
        self.run(async |children| {
            let id = children.require_current().await?;
            children.release(id).await
        })
        .await
    }

    async fn run<R>(
        &self,
        op: impl AsyncFnOnce(Children<'_, C>) -> Result<R, RepoError>,
    ) -> Result<R, RepoError> {
        run_on_children(&self.repo, self.association, &self.parent_id, op).await
    }
}

impl<C: Dome> Children<'_, C> {
    // The one current row of a hasOne. Every row the association has must be current, so a hidden
    // row is `Forbidden` without telling whether one is hidden. A row committed between the two
    // reads is only among the current ones, and is not a hidden one.
    async fn the_one(&self, parent: &RowId) -> Result<Option<ModelOf<C>>, RepoError> {
        let several = || {
            RepoError::usage(format!(
                "{}: association {} has more than one row for the parent",
                self.parent.dome, self.parent.name
            ))
        };
        let all = self.all(parent).await?;
        if all.len() > 1 {
            return Err(several());
        }
        let current = self.current(parent, None).await?;
        if !all.iter().all(|id| current.contains_key(id)) {
            return Err(RepoError::Forbidden);
        }
        if current.len() > 1 {
            return Err(several());
        }
        Ok(current.into_values().next())
    }

    async fn require_current(&self) -> Result<Key<C>, RepoError> {
        let parent = self.parent.value.as_ref().ok_or(RepoError::NotFound)?;
        let now = self.the_one(parent).await?.ok_or(RepoError::NotFound)?;
        row_key::<C>(&now).ok_or_else(|| RepoError::usage("the current row has no id"))
    }

    async fn insert_one(&self, am: Checked<C>) -> Result<ModelOf<C>, RepoError> {
        let parent = self.parent.require()?;
        if self.the_one(&parent).await?.is_some() {
            return Err(self.parent.error("duplicate"));
        }
        self.add(&parent, am).await
    }

    async fn update_one(&self, changes: Checked<C>) -> Result<ModelOf<C>, RepoError> {
        let id = self.require_current().await?;
        changes.check_key(&id)?;
        self.update(id, changes).await
    }
}

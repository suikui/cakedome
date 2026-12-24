//! hasMany operations: `insert`, `update`, `delete` and `nullify` of one child, and `delete_all`.
//! Children left out of an operation are kept as they are.

use sea_orm::EntityTrait;

use super::children::{Children, checked_child, run_on_children};
use crate::association::HasManyOf;
use crate::dome::{Dome, DomeEntity};
use crate::key::{Key, RowKey};
use crate::marshal::WriteMode;
use crate::repo::{Repo, RepoError};
use crate::row::ModelOf;

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    /// Returns the hasMany operations of `association` on the row `parent_id`.
    ///
    /// Each operation first checks the declaration (`Usage`) and the columns given
    /// (`ManagedColumn`). The rest runs in its own transaction and rolls back on `Err`. Inside a
    /// transaction it joins it, and after an `Err` that transaction can only be rolled back (see
    /// `Context::begin`). It checks the parent's `can(View)` and that the association is usable
    /// (`Forbidden`), then reads the parent row within `row_access(View)`, soft delete and
    /// `before_find` (`NotFound` if missing). The parent's Edit permission, save hooks and observers
    /// are not involved and the parent is not written; to change it as well, call `update`,
    /// `update_if` or `touch` in the same transaction. Values passed with `option` reach the read of
    /// the parent.
    ///
    /// No row is locked, so operations on the same parent do not wait for each other. When the
    /// result depends on their order, as that of `sync` does, or the parent must not be deleted
    /// meanwhile, read the parent with `Find::lock_exclusive` first in the same transaction. On
    /// SQLite an operation waits for another connection that is writing, or fails, like `Repo::update`.
    ///
    /// Put a unique index on the foreign key of a hasOne and on the two keys of a many-to-many: the
    /// second of two rows saved at the same time is then `Duplicate`.
    ///
    /// On MySQL, an operation in a transaction that has already read something sees the parent, the
    /// children and the join rows as they were at that first read, unless the transaction is READ
    /// COMMITTED. With a foreign key constraint there, two transactions that each add a child and
    /// then update the same parent end in a deadlock, unless they lock the parent first.
    ///
    /// ```text
    /// let tx = ctx.begin().await?;
    /// let orders = tx.repo::<OrdersDome>();
    /// orders.has_many(OrdersDome::ITEMS, 42).update(11, changes).await?;
    /// orders.belongs_to_many(OrdersDome::TAGS, 42).sync(vec![5, 8]).await?;
    /// tx.commit().await?;
    /// ```
    pub fn has_many<C: Dome, K: RowKey>(
        &self,
        association: HasManyOf<D, C, K>,
        parent_id: Key<D>,
    ) -> HasManyHandle<'c, D, C, K> {
        HasManyHandle {
            repo: self.with_context(self.context()),
            association,
            parent_id,
        }
    }
}

/// The hasMany operations of one association on one parent row, from `Repo::has_many`.
///
/// The declaration must match the registered one and have no `filter` or `finder`: such a
/// declaration is read-only, and every operation returns a `Usage` error before writing. The
/// association must be usable (`Forbidden`). Children are read and written through the child
/// Dome, so its permissions, validation, hooks and observers apply; the foreign key is set from
/// the parent and a `Set` one is a `ManagedColumn`.
///
/// Current children have the parent's value in the foreign key, are not soft-deleted and are within
/// the child Dome's `row_access(View)` and `before_find`. A child of another parent is
/// `NotFound`.
pub struct HasManyHandle<'c, D: Dome, C: Dome, K: RowKey> {
    repo: Repo<'c, D>,
    association: HasManyOf<D, C, K>,
    parent_id: Key<D>,
}

impl<'c, D, E, C, K> HasManyHandle<'c, D, C, K>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
    C: Dome,
    K: RowKey,
{
    /// Inserts one child with the parent's value in the foreign key and returns it. The caller needs
    /// no permission to write that column.
    ///
    /// A NULL parent `binding_key` value is `invalid` under `name`. Validation error keys of the
    /// child have no prefix.
    pub async fn insert(
        &self,
        am: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let am = checked_child(&self.repo, self.association, am, WriteMode::Add)?;
        self.run(async |children| children.insert(am).await).await
    }

    /// Updates the current child `id` and returns it.
    ///
    /// Every column set in `changes` is checked against the child Dome's column permissions, even
    /// one equal to the current row (`Forbidden`). Then values equal to the current row are left
    /// out: if none differ, nothing is written, no hook or observer runs and the current row is
    /// returned.
    ///
    /// A `Set` foreign key, or a primary key other than `id`, is a `ManagedColumn`. A child that is
    /// not current is `NotFound`. Validation error keys have no prefix.
    pub async fn update(
        &self,
        id: Key<C>,
        changes: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let changes = checked_child(&self.repo, self.association, changes, WriteMode::Edit)?;
        changes.check_key(&id)?;
        self.run(async |children| children.update(id, changes).await)
            .await
    }

    /// Deletes the current child `id` like the child Dome's `Repo::delete`, soft or hard as its
    /// lifecycle says. Any other id is `NotFound`.
    pub async fn delete(&self, id: Key<C>) -> Result<(), RepoError> {
        self.run(async |children| children.delete(id).await).await
    }

    /// Deletes every current child in primary key order, each like `delete`.
    ///
    /// A child hidden by the child Dome's `row_access(View)` or `before_find` makes it `Forbidden`
    /// before anything is deleted. The children are those of the start: if a hook of an earlier
    /// child or another transaction moves a later one away from the parent, it is a `Usage` error,
    /// and if it deletes one, it is `NotFound`. Children they add are kept.
    pub async fn delete_all(&self) -> Result<(), RepoError> {
        self.run(async |children| children.delete_all().await).await
    }

    /// Sets the foreign key of the current child `id` to NULL through the child Dome's
    /// `Repo::update` and keeps the row, so its Edit permission and column permissions apply. Any
    /// other id is `NotFound`.
    ///
    /// A foreign key that is not nullable is `required` under `name`; the child is not deleted
    /// instead. If `before_save` sets the foreign key to another value or leaves it `NotSet`, the
    /// save goes on and its result is the app's responsibility.
    pub async fn nullify(&self, id: Key<C>) -> Result<(), RepoError> {
        self.run(async |children| children.release(id).await).await
    }

    async fn run<R>(
        &self,
        op: impl AsyncFnOnce(Children<'_, C>) -> Result<R, RepoError>,
    ) -> Result<R, RepoError> {
        run_on_children(&self.repo, self.association, &self.parent_id, op).await
    }
}

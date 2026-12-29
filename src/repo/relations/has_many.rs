//! hasMany operations: `insert`, `update`, `delete` and `nullify` of one child, and `delete_all`.
//! Children left out of an operation are kept as they are.

use sea_orm::EntityTrait;

use super::children::{Children, checked_child, run_on_children};
use crate::association::HasManyOf;
use crate::dome::{Dome, DomeEntity};
use crate::key::{ColumnKey, Key};
use crate::marshal::WriteMode;
use crate::repo::{Checked, Repo, RepoError};
use crate::row::{ActiveModelOf, ModelOf};

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    /// Returns the hasMany operations of `association` on the row `parent_id`.
    ///
    /// Each operation first checks the declaration (`Usage`) and the columns given
    /// (`ManagedColumn`), except a foreign key that refers to a `binding_key`, which is checked after
    /// the parent is read. Then it checks the parent's `can(View)` and that the association is usable
    /// (`Forbidden`), and reads the parent row within `row_access(View)`, soft delete and
    /// `before_find` (`NotFound` if missing). The parent's Edit permission, save hooks and observers
    /// are not involved and the parent is not written; to change it as well, call `update`,
    /// `update_if` or `touch` in the same transaction. Values passed with `option` reach the read of
    /// the parent.
    ///
    /// An operation begins no transaction. Outside one, the rows it wrote before an `Err` stay, such
    /// as the children that `delete_all` deleted before one that is refused. To undo them, call it in a
    /// transaction from `Context::begin` and roll back; see there for what can go on after an `Err`.
    ///
    /// No row is locked, so operations on the same parent do not wait for each other. When the
    /// result depends on their order, as that of `sync` and `sync_with` does, or the parent must not be
    /// deleted meanwhile, read the parent with `Find::lock_exclusive` first in the same transaction. On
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
    pub fn has_many<C: Dome, K: ColumnKey>(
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
/// the parent, and a `Set` one other than the parent's is a `ManagedColumn`.
///
/// Current children have the parent's value in the foreign key, are not soft-deleted and are within
/// the child Dome's `row_access(View)` and `before_find`. A child of another parent is
/// `NotFound`, also if a `before_find` moves it there just before it is written.
///
/// With a `binding_key`, an operation reads the parent's value of that column once, when it begins.
/// Do not give the value to another row in a hook that runs in the operation, nor soft-delete the
/// parent and add a row with the same value there: the operation succeeds, and the child it wrote
/// refers to that other row instead of the parent whose id you gave. Do so before or after the
/// operation.
pub struct HasManyHandle<'c, D: Dome, C: Dome, K: ColumnKey> {
    repo: Repo<'c, D>,
    association: HasManyOf<D, C, K>,
    parent_id: Key<D>,
}

impl<'c, D, E, C, K> HasManyHandle<'c, D, C, K>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
    C: Dome,
    K: ColumnKey,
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
        let am = self.checked(am, WriteMode::Add)?;
        self.run(async |children| children.insert(am).await).await
    }

    /// Updates the current child `id` and returns it.
    ///
    /// Every column set in `changes` but the foreign key is checked against the child Dome's column
    /// permissions, even one equal to the current row (`Forbidden`). Then values equal to the current
    /// row are left out: if none differ, nothing is written, no hook or observer runs and the current
    /// row is returned.
    ///
    /// A `Set` foreign key other than the parent's, or a primary key other than `id`, is a
    /// `ManagedColumn`. A child that is not current is `NotFound`. Validation error keys have no
    /// prefix.
    ///
    /// If the database computes the foreign key, as in a generated column, the change can move the
    /// child to another parent, or to none. If the child Dome has a belongsTo on that column, a new
    /// parent that the caller cannot view is `invalid_ref` on it, after the write: only a rollback
    /// moves the child back. Without a belongsTo the new parent is not checked.
    ///
    /// The same goes for a child that another connection moves after it was read and before it is
    /// written: unless that check refuses it, it is updated and stays with the parent it was moved
    /// to. To hold others back, read the child with `Find::lock_exclusive` first in the same
    /// transaction.
    pub async fn update(
        &self,
        id: Key<C>,
        changes: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let changes = self.checked(changes, WriteMode::Edit)?;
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
    /// and if it deletes one, it is `NotFound`. Children they add are kept. One that another
    /// transaction moves or deletes just as the children are read can count as hidden (`Forbidden`).
    pub async fn delete_all(&self) -> Result<(), RepoError> {
        self.run(async |children| children.delete_all().await).await
    }

    /// Sets the foreign key of the current child `id` to NULL through the child Dome's
    /// `Repo::update` and keeps the row, so its Edit permission and column permissions apply. Any
    /// other id is `NotFound`.
    ///
    /// A foreign key that is not nullable, in the table or by its Rust type, is `required` under
    /// `name`; the child is not deleted instead. If `before_save` sets the foreign key to another
    /// value or leaves it `NotSet`, the save goes on and its result is the app's responsibility.
    pub async fn nullify(&self, id: Key<C>) -> Result<(), RepoError> {
        self.run(async |children| children.nullify(id).await).await
    }

    fn checked(&self, am: ActiveModelOf<C>, mode: WriteMode) -> Result<Checked<C>, RepoError> {
        checked_child(&self.repo, self.association, &self.parent_id, am, mode)
    }

    async fn run<R>(
        &self,
        op: impl AsyncFnOnce(Children<'_, C>) -> Result<R, RepoError>,
    ) -> Result<R, RepoError> {
        run_on_children(&self.repo, self.association, &self.parent_id, op).await
    }
}

//! `RepoHandle::begin_delete`: releasing the rows that refer to a parent before deleting it. It
//! starts from the parent's Delete permission, so it offers no operation that edits the parent or
//! adds rows to it.

use super::{HasManyEdit, HasOneEdit, ManyToManyEdit, RelationEdit};
use crate::association::{HasManyOf, HasOneOf, ManyToManyOf};
use crate::key::{Key, RowKey};
use crate::repo::{GuardedRepo, RepoError, RepoHandle};
use sea_orm::DbErr;

impl<R: GuardedRepo> RepoHandle<'_, R> {
    /// Starts the deletion of the row `id`, so that the rows referring to it can be deleted,
    /// have their foreign key cleared, or be detached before it is deleted.
    ///
    /// Opens a transaction (a savepoint inside one) and checks and locks the row as `delete` does:
    /// `can(Delete)`, `scope(Delete)` and `before_find` with `SELECT … FOR UPDATE` (`NotFound` if
    /// missing), `can_delete` (`Forbidden`), then `before_delete` once. An `Activatable` row is
    /// `NotDeletable`. Edit on the row is not needed. Release the references with `has_many`,
    /// `has_one` and `belongs_to_many` of `RelationDelete`, each checked against the Policy of the
    /// child or join Repo, then call `finish`.
    ///
    /// If an operation or `finish` fails, or the deletion is dropped without `finish`, everything
    /// is rolled back, the changes to children and join rows included.
    ///
    /// ```text
    /// let mut deletion = ctx.repo::<OrdersRepo>().begin_delete(order_id).await?;
    /// deletion.has_many(OrdersRepo::ITEMS).delete_all().await?;
    /// deletion.belongs_to_many(OrdersRepo::TAGS).detach_all().await?;
    /// deletion.finish().await?;
    /// ```
    pub async fn begin_delete(&self, id: Key<R>) -> Result<RelationDelete<R>, RepoError> {
        self.context().registry().registered_meta::<R>()?;
        let tx = self.context().begin_write().await?;
        let model = self.with_context(&tx).lock_for_delete(id, false).await;
        match model {
            Ok(parent) => Ok(RelationDelete(RelationEdit::new(tx, parent, self, false))),
            Err(e) => tx.finish(Err(e)).await,
        }
    }
}

/// A locked row awaiting deletion, from `RepoHandle::begin_delete`. It offers only operations that
/// release the rows referring to it.
#[derive(Debug)]
#[must_use = "finish the deletion to commit the changes"]
pub struct RelationDelete<R: GuardedRepo>(RelationEdit<R>);

impl<R: GuardedRepo> RelationDelete<R> {
    /// Returns the hasMany operations that release children: `delete`, `delete_all` and
    /// `nullify`.
    pub fn has_many<C: GuardedRepo, K: RowKey>(
        &mut self,
        association: HasManyOf<R, C, K>,
    ) -> DeleteMany<'_, R, C, K> {
        DeleteMany(self.0.has_many(association))
    }

    /// Returns the hasOne operations that release the current row: `delete` and `nullify`.
    pub fn has_one<C: GuardedRepo, K: RowKey>(
        &mut self,
        association: HasOneOf<R, C, K>,
    ) -> DeleteOne<'_, R, C, K> {
        DeleteOne(self.0.has_one(association))
    }

    /// Returns the many-to-many operation that releases the join rows: `detach_all`.
    pub fn belongs_to_many<J: GuardedRepo, T: GuardedRepo, K: RowKey, TK: RowKey>(
        &mut self,
        association: ManyToManyOf<R, J, T, K, TK>,
    ) -> DeleteLinks<'_, R, J, T, K, TK> {
        DeleteLinks(self.0.belongs_to_many(association))
    }

    /// Deletes the row and commits.
    ///
    /// Checks the references as `delete` does (`Restricted` while a row of a registered hasMany,
    /// hasOne or many-to-many still refers to the row), deletes it as its lifecycle says without
    /// running `before_delete` again, then runs `after_delete` and the observers. The row's
    /// `modified` is not advanced for the changes to its children. If an operation of the
    /// deletion returned `Err`, it rolls back and returns a `Db` error. Commit hooks run after the
    /// outermost commit.
    pub async fn finish(self) -> Result<(), RepoError> {
        let edit = self.0;
        let result = if edit.failed {
            Err(
                DbErr::Custom("an association operation failed; deletion rolled back".into())
                    .into(),
            )
        } else {
            edit.handle()
                .finish_delete(edit.parent.clone(), false)
                .await
        };
        edit.tx.finish(result).await
    }
}

/// The hasMany operations of a deletion; see `HasManyEdit` for what each does.
pub struct DeleteMany<'a, R: GuardedRepo, C: GuardedRepo, K: RowKey>(HasManyEdit<'a, R, C, K>);

impl<R: GuardedRepo, C: GuardedRepo, K: RowKey> DeleteMany<'_, R, C, K> {
    /// Deletes the current child `id`, like `HasManyEdit::delete`.
    pub async fn delete(&mut self, id: Key<C>) -> Result<(), RepoError> {
        self.0.delete(id).await
    }

    /// Deletes every current child, like `HasManyEdit::delete_all`.
    pub async fn delete_all(&mut self) -> Result<(), RepoError> {
        self.0.delete_all().await
    }

    /// Keeps the child `id` and sets its foreign key to NULL, like `HasManyEdit::nullify`.
    pub async fn nullify(&mut self, id: Key<C>) -> Result<(), RepoError> {
        self.0.nullify(id).await
    }
}

/// The hasOne operations of a deletion; see `HasOneEdit` for what each does.
pub struct DeleteOne<'a, R: GuardedRepo, C: GuardedRepo, K: RowKey>(HasOneEdit<'a, R, C, K>);

impl<R: GuardedRepo, C: GuardedRepo, K: RowKey> DeleteOne<'_, R, C, K> {
    /// Deletes the current row, like `HasOneEdit::delete`.
    pub async fn delete(&mut self) -> Result<(), RepoError> {
        self.0.delete().await
    }

    /// Keeps the current row and sets its foreign key to NULL, like `HasOneEdit::nullify`.
    pub async fn nullify(&mut self) -> Result<(), RepoError> {
        self.0.nullify().await
    }
}

/// The many-to-many operation of a deletion. Targets are never changed.
pub struct DeleteLinks<'a, R: GuardedRepo, J: GuardedRepo, T: GuardedRepo, K: RowKey, TK: RowKey>(
    ManyToManyEdit<'a, R, J, T, K, TK>,
);

impl<R: GuardedRepo, J: GuardedRepo, T: GuardedRepo, K: RowKey, TK: RowKey>
    DeleteLinks<'_, R, J, T, K, TK>
{
    /// Deletes every join row of the parent through the join Repo's `delete`, in primary key
    /// order, also those whose target is missing or soft-deleted.
    ///
    /// A join row hidden by the join Repo's View scope or `before_find` makes it `Forbidden`
    /// before anything is deleted, also `unchecked`. If a hook moves a join row away before it is
    /// deleted, it is a `Db` error.
    pub async fn detach_all(&mut self) -> Result<(), RepoError> {
        self.0.detach_all().await
    }
}

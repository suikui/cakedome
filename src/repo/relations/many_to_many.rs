//! Many-to-many operations: `attach`, `detach`, `update_join`, the whole-set `sync`, and
//! `detach_all`, which releases every join row of the parent. They change join rows only, never
//! the targets.

use sea_orm::EntityTrait;

use self::links::Links;
use super::{checked_member, read_parent, writable};
use crate::association::ManyToManyOf;
use crate::dome::{Dome, DomeEntity};
use crate::key::{Key, RowKey};
use crate::marshal::WriteMode;
use crate::repo::{Repo, RepoError};
use crate::row::ModelOf;

mod links;
mod pairs;
mod targets;

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    /// Returns the many-to-many operations of `association` on the row `parent_id`.
    ///
    /// Each operation checks the parent like those of `has_many`, in its own transaction or the one
    /// it is called in: the parent needs only `can(View)` and `row_access(View)`, and is not
    /// written. As described there, an `Err` fails the transaction it joined, and a unique index on
    /// the two keys of the join table keeps each pair single.
    ///
    /// To delete a row, release its join rows first in the same transaction:
    ///
    /// ```text
    /// let tx = ctx.begin().await?;
    /// let orders = tx.repo::<OrdersDome>();
    /// orders.has_many(OrdersDome::ITEMS, 42).delete_all().await?;
    /// orders.belongs_to_many(OrdersDome::TAGS, 42).detach_all().await?;
    /// orders.delete(42).await?;
    /// tx.commit().await?;
    /// ```
    pub fn belongs_to_many<J: Dome, T: Dome, K: RowKey, TK: RowKey>(
        &self,
        association: ManyToManyOf<D, J, T, K, TK>,
        parent_id: Key<D>,
    ) -> ManyToManyHandle<'c, D, J, T, K, TK> {
        ManyToManyHandle {
            repo: self.with_context(self.context()),
            association,
            parent_id,
        }
    }
}

/// The many-to-many operations of one association on one parent row, from
/// `Repo::belongs_to_many`.
///
/// The declaration must match the registered one and have no `filter` or `finder`: such a
/// declaration is read-only, and every operation returns a `Usage` error before writing. The
/// association must be usable (`Forbidden`). Join rows are read and written through the join
/// table's Dome, so its permissions, validation, hooks and observers apply; target rows are never
/// changed.
///
/// Current pairs are the join rows of the parent within the join Dome's `row_access(View)` and
/// `before_find` whose target is within the target Dome's `row_access(View)` and `before_find`. A
/// pair whose target is missing or soft-deleted is not a pair of the association.
pub struct ManyToManyHandle<'c, D: Dome, J: Dome, T: Dome, K: RowKey, TK: RowKey> {
    repo: Repo<'c, D>,
    association: ManyToManyOf<D, J, T, K, TK>,
    parent_id: Key<D>,
}

impl<'c, D, E, J, T, K, TK> ManyToManyHandle<'c, D, J, T, K, TK>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
    J: Dome,
    T: Dome,
    K: RowKey,
    TK: RowKey,
{
    /// Links the parent to the targets `ids` it is not linked to yet. Pairs that exist are left as
    /// they are, attributes and order included. A repeated id counts once, at its first position.
    ///
    /// Before writing: a NULL parent `binding_key` value is a `Validation` error `invalid` under
    /// `name`, and a new target that is not `selectable` is `invalid_ref` in a
    /// `RepoError::IndexedValidation` with the position of the id in `ids` (counting the ids
    /// already linked) and no `field`. A new join row gets only the two key columns, which the caller
    /// needs no permission to write, before its Dome's hooks run; its validation errors are in an
    /// `IndexedValidation` with the position of the id and the column as `field`, one per error.
    ///
    /// A pair hidden by the join Dome's `row_access(View)` or `before_find` is not a current pair,
    /// nor is one that another transaction is adding, so its target gets a second pair. A unique
    /// index on the parent and target columns refuses that (`Duplicate`). A pair whose target the
    /// caller cannot select, such as a soft-deleted one, does exist and is left as it is, although
    /// `sync` refuses that target.
    ///
    /// The targets are checked before the first join row is written, and not again if a hook of a
    /// join row changes one: a target that it soft-deletes is still linked. Only a belongsTo of the
    /// join Dome to another Dome or column than the association's is checked for each row.
    pub async fn attach(&self, ids: Vec<Key<T>>) -> Result<(), RepoError> {
        self.run(async |links| links.attach(ids).await).await
    }

    /// Unlinks the parent from the targets `ids` by deleting their current pairs in order,
    /// through the join Dome's `Repo::delete`. A target without a current pair is left as it is,
    /// and a repeated id counts once.
    ///
    /// A NULL parent `binding_key` value is a `Validation` error `invalid` under `name`. The pairs
    /// are those of the start: if a hook of an earlier pair or another transaction moves a later
    /// one away from the parent or its target, it is a `Usage` error, and if it deletes one, it is
    /// `NotFound`. Pairs a hook adds are kept.
    pub async fn detach(&self, ids: Vec<Key<T>>) -> Result<(), RepoError> {
        self.run(async |links| links.detach(ids).await).await
    }

    /// Deletes every join row of the parent through the join Dome's `Repo::delete`, in primary
    /// key order, also those whose target is missing or soft-deleted.
    ///
    /// A join row hidden by the join Dome's `row_access(View)` or `before_find` makes it
    /// `Forbidden` before anything is deleted. The join rows are those of the start: if a hook of
    /// an earlier row or another transaction moves a later one away from the parent, it is a
    /// `Usage` error, and if it deletes one, it is `NotFound`. Join rows they add are kept.
    pub async fn detach_all(&self) -> Result<(), RepoError> {
        self.run(async |links| links.detach_all().await).await
    }

    /// Makes `ids` the targets of the parent. It first deletes the current pairs of other targets,
    /// in primary key order, through the join Dome's `Repo::delete`, then adds the missing pairs
    /// in order like `attach`. Kept pairs are left as they are, attributes and order included.
    ///
    /// It needs every pair of the parent to be a current pair: a pair or a target hidden by the
    /// `row_access(View)` or `before_find` of its Dome makes it `Forbidden`. A pair whose target
    /// is missing or soft-deleted is not one of its pairs and is kept, so `sync(vec![])` does not
    /// release every join row; `detach_all` does. The ids are checked like `attach`.
    ///
    /// The pairs to delete and add are decided at the start, and the pairs are not read again at
    /// the end: pairs that a hook or another transaction adds or removes are the app's, such as
    /// those of another `sync` at the same time. If one of them moves a pair to delete away from the
    /// parent or its target, it is a `Usage` error, and if it deletes one, it is `NotFound`. Adding
    /// a pair that another transaction has saved is `Duplicate` with the unique index described for
    /// `attach`.
    pub async fn sync(&self, ids: Vec<Key<T>>) -> Result<(), RepoError> {
        self.run(async |links| links.sync(ids).await).await
    }

    /// Updates the current pair of the target `target` and returns it.
    ///
    /// Every column set in `changes` is checked against the join Dome's column permissions, even
    /// one equal to the current row (`Forbidden`). Then values equal to the current row are left
    /// out: if none differ, nothing is written, no hook or observer runs and the current row is
    /// returned.
    ///
    /// A `Set` key column to the parent or the target, or a primary key other than the pair's, is
    /// a `ManagedColumn`. A target without a current pair is `NotFound`. Validation error keys have
    /// no prefix.
    pub async fn update_join(
        &self,
        target: Key<T>,
        changes: <J::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<J>, RepoError> {
        let registered = self.registered()?;
        let keys = [registered.foreign_key(), registered.target_foreign_key()];
        let ctx = self.repo.context();
        let changes = checked_member::<J>(ctx, &keys, changes, WriteMode::Edit)?;
        self.run(async |links| links.update_join(target, changes).await)
            .await
    }

    // Runs `op` on the registered declaration in the transaction that reads the parent.
    async fn run<R>(
        &self,
        op: impl AsyncFnOnce(Links<'_, J, T, TK>) -> Result<R, RepoError>,
    ) -> Result<R, RepoError> {
        let registered = self.registered()?;
        self.repo
            .write(async |repo| {
                let parent = read_parent(&repo, registered, &self.parent_id).await?;
                op(Links::of(repo.context(), registered, &parent)).await
            })
            .await
    }

    fn registered(&self) -> Result<&'c ManyToManyOf<D, J, T, K, TK>, RepoError> {
        writable::<D, _>(self.repo.context(), self.association.name())
    }
}

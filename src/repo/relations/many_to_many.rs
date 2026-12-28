//! Many-to-many operations: `attach`, `detach`, `update_join`, the whole-set `sync`, `attach_with`
//! and `sync_with`, which also take values for the join rows, and `detach_all`, which releases every
//! join row of the parent. They change join rows only, never the targets.

use sea_orm::EntityTrait;

use self::links::Links;
use self::targets::{Input, distinct};
use super::{agree_with_id, read_parent, writable};
use crate::association::ManyToManyOf;
use crate::dome::{Dome, DomeEntity};
use crate::key::{ColumnKey, Key, RowKey};
use crate::marshal::WriteMode;
use crate::repo::{Checked, Repo, RepoError};
use crate::row::{ActiveModelOf, ModelOf};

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
    /// Each operation checks the parent like those of `has_many`: the parent needs only `can(View)`
    /// and `row_access(View)`, and is not written. As described there, an operation begins no
    /// transaction, so the join rows written or deleted before an `Err` stay outside one, and a unique
    /// index on the two keys of the join table keeps each pair single.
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
    pub fn belongs_to_many<J: Dome, T: Dome, K: ColumnKey, TK: ColumnKey>(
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
///
/// `attach_with` and `sync_with` are `attach` and `sync` with values for the other columns of the
/// join rows, such as the role of a member. `attach_with` keeps the pairs of the targets not given,
/// and `sync_with` deletes them.
///
/// With a `binding_key` or `target_binding_key`, an operation reads the value of that column once,
/// when it begins. Do not give the value to another row in a hook that runs in the operation, nor
/// soft-delete the parent or a target and add a row with the same value there: the operation
/// succeeds, and the join row it wrote refers to that other row instead of the one whose id you
/// gave. Do so before or after the operation.
pub struct ManyToManyHandle<'c, D: Dome, J: Dome, T: Dome, K: ColumnKey, TK: ColumnKey> {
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
    K: ColumnKey,
    TK: ColumnKey,
{
    /// Links the parent to the targets `ids` it is not linked to yet. Pairs that exist are left as
    /// they are, attributes and order included. A repeated id counts once, at its first position. To
    /// give values for the join rows, use `attach_with`.
    ///
    /// Before writing: a NULL parent `binding_key` value is a `Validation` error `invalid` under
    /// `name`, and a new target that is not `selectable` is `invalid_ref` in a
    /// `RepoError::IndexedValidation` with the position of the id in `ids` (counting the ids
    /// already linked) and no `field`. A new join row gets only the two key columns, which the caller
    /// needs no permission to write, before its Dome's hooks run; its validation errors are in an
    /// `IndexedValidation` with the position of the id and the column as `field`, one per error. The
    /// other rows are still written, so that all errors are returned at once, and stay unless the
    /// application rolls back its transaction. Those after a row in whose hook a statement failed are
    /// not, as that fails the transaction. The errors of an `attach` or `sync` in a hook of the row get
    /// the position of the row. An error other than a validation error is returned at once, without the
    /// rows after it.
    ///
    /// A pair hidden by the join Dome's `row_access(View)` or `before_find` is not a current pair,
    /// nor is one that another transaction is adding, so its target gets a second pair. A unique
    /// index on the parent and target columns refuses that (`Duplicate`). If they are the primary key
    /// of the join table, a hidden pair is found before the write: a `unique` error of the join row.
    /// So is a pair that was detached with the soft delete of the join Dome; `Repo::restore` of the
    /// join Dome links it again.
    /// A pair whose target the caller cannot select, such as a soft-deleted one, does exist and is
    /// left as it is, although `sync` refuses that target. With a `target_binding_key`, such a target
    /// is `invalid_ref` like a missing one, as the answer would tell its value of that column.
    ///
    /// The targets are checked before the first join row is written. The parent is checked once before
    /// the first pair is added, if the join Dome has a belongsTo to it. Neither is checked again if a
    /// hook of a join row changes it: when the hook soft-deletes the parent or a target, or takes it
    /// out of the caller's view, the other pairs are still added. Do that after the operation, or
    /// insert the rows one by one with the Repo of a join Dome that has a belongsTo to both.
    ///
    /// A belongsTo of the join Dome is checked for each row added only if it is to another Dome or
    /// column than the association's, or if it is to the target by a `target_binding_key` that is no
    /// column of its primary key. A target that the caller can no longer select is then `invalid_ref`
    /// in the `IndexedValidation`, with the foreign key as `field`. A key that `before_save` or the
    /// database changes to another row is always checked by its belongsTo.
    pub async fn attach(&self, ids: Vec<Key<T>>) -> Result<(), RepoError> {
        let inputs = distinct(ids);
        self.run(async |links| links.attach(inputs).await).await
    }

    /// Links the parent to targets like `attach`, each with values for the columns of its join row.
    ///
    /// A new pair is added with its values, which need the Add permission of the join Dome and its
    /// column permissions. Of a pair that exists, only the columns given change, as in `update_join`
    /// and with its permissions; if none is `Set` besides the two key columns and the primary key, the
    /// row is not written and needs no Edit permission. Of two join rows of one pair, the one with the
    /// lower primary key changes.
    ///
    /// ```text
    /// let leader = project_members::ActiveModel {
    ///     role: Set("leader".into()),
    ///     ..Default::default()
    /// };
    /// members.attach_with(vec![(sato, leader), (suzuki, Default::default())]).await?;
    /// ```
    ///
    /// The errors are those of `attach`, with the position in `pairs`, and these, all found before
    /// anything is written:
    ///
    /// - A target given twice, or with the `target_binding_key` value of an earlier one, is
    ///   `duplicate` in the `IndexedValidation` at each later position, even with equal values.
    /// - A target that the caller cannot see is `invalid_ref` also if its pair exists, when a column
    ///   of the pair is to change. With a `target_binding_key` it always is, like a missing one.
    /// - A `Set` key column other than that of the parent or the target, or a primary key other than
    ///   that of the pair that exists, is a `ManagedColumn`. A new pair takes the primary key given.
    ///
    /// A pair to change that a hook of an earlier row moved away from the parent or its target is a
    /// `Usage` error, and one it deleted is `NotFound`. If the database computes one of the two key
    /// columns, as in a generated column, the values given can move the pair as in `update_join`. The
    /// `invalid_ref` described there is then at the position of the pair, with the column as `field`.
    pub async fn attach_with(
        &self,
        pairs: Vec<(Key<T>, <J::Entity as EntityTrait>::ActiveModel)>,
    ) -> Result<(), RepoError> {
        let inputs = self.with_values(pairs)?;
        self.run(async |links| links.attach(inputs).await).await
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
    /// `Usage` error, and if it deletes one, it is `NotFound`. Join rows they add are kept. One that
    /// another transaction moves or deletes just as the rows are read can count as hidden
    /// (`Forbidden`).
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
    /// release every join row; `detach_all` does. The ids are checked like `attach`, before anything is
    /// deleted. A new join row that is refused later leaves the other changes in place, the deleted
    /// pairs included, unless the application rolls back its transaction.
    ///
    /// The pairs to delete and add are decided at the start, and the pairs are not read again at
    /// the end: pairs that a hook or another transaction adds or removes are the app's, such as
    /// those of another `sync` at the same time. If one of them moves a pair to delete away from the
    /// parent or its target, it is a `Usage` error, and if it deletes one, it is `NotFound`. A pair
    /// that another transaction moves or deletes just as the pairs are read can count as hidden
    /// (`Forbidden`). Adding a pair that another transaction has saved is `Duplicate` with the unique
    /// index described for `attach`.
    pub async fn sync(&self, ids: Vec<Key<T>>) -> Result<(), RepoError> {
        let inputs = distinct(ids);
        self.run(async |links| links.sync(inputs).await).await
    }

    /// Makes the targets of `pairs` the targets of the parent, each with values for the columns of its
    /// join row. It first deletes the current pairs of other targets like `sync`, then adds or changes
    /// the pairs given, in order, like `attach_with`.
    ///
    /// It needs every pair of the parent to be a current pair, as `sync` does, and has the errors of
    /// `attach_with`. An empty `pairs` deletes every current pair, like `sync(vec![])`.
    pub async fn sync_with(
        &self,
        pairs: Vec<(Key<T>, <J::Entity as EntityTrait>::ActiveModel)>,
    ) -> Result<(), RepoError> {
        let inputs = self.with_values(pairs)?;
        self.run(async |links| links.sync(inputs).await).await
    }

    /// Updates the current pair of the target `target` and returns it.
    ///
    /// Every column set in `changes` but the two key columns is checked against the join Dome's
    /// column permissions, even one equal to the current row (`Forbidden`). Then values equal to the
    /// current row are left out: if none differ, nothing is written, no hook or observer runs and the
    /// current row is returned.
    ///
    /// A `Set` key column other than that of the parent or the target, or a primary key other than
    /// the pair's, is a `ManagedColumn`. A target without a current pair is `NotFound`, also if a
    /// `before_find` moves the pair away just before it is written. Validation error keys have no
    /// prefix.
    ///
    /// If the database computes one of the two key columns, as in a generated column, the change can
    /// move the pair to another parent or target, or to none. If the join Dome has a belongsTo on that
    /// column, a new parent or target that the caller cannot view is `invalid_ref` on it, after the
    /// write: only a rollback moves the pair back. Without a belongsTo it is not checked.
    ///
    /// The same goes for a pair that another connection moves after it was read and before it is
    /// written: unless that check refuses it, it is updated and stays where it was moved to. To hold
    /// others back, read the join row with `Find::lock_exclusive` first in the same transaction.
    pub async fn update_join(
        &self,
        target: Key<T>,
        changes: <J::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<J>, RepoError> {
        let changes = self.checked(&target, changes, WriteMode::Edit)?;
        self.run(async |links| links.update_join(target, changes).await)
            .await
    }

    fn with_values(
        &self,
        pairs: Vec<(Key<T>, ActiveModelOf<J>)>,
    ) -> Result<Vec<Input<J>>, RepoError> {
        let inputs = pairs.into_iter().enumerate();
        inputs
            .map(|(index, (target, am))| {
                let given = Some(self.checked(&target, am, WriteMode::Add)?);
                let id = target.into_row_id();
                Ok(Input { index, id, given })
            })
            .collect()
    }

    // The input for the join row of `target`, whose two keys can only be those of the pair.
    fn checked(
        &self,
        target: &Key<T>,
        am: ActiveModelOf<J>,
        mode: WriteMode,
    ) -> Result<Checked<J>, RepoError> {
        let registered = self.registered()?;
        let mut checked = Checked::new(self.repo.context(), am, mode)?;
        let (key, binding) = (registered.foreign_key(), registered.binding_column());
        agree_with_id::<J, D>(&mut checked, key, binding, &self.parent_id)?;
        let key = registered.target_foreign_key();
        let binding = registered.target_binding_column();
        agree_with_id::<J, T>(&mut checked, key, binding, target)?;
        Ok(checked)
    }

    // Reads the parent and runs `op` on the registered declaration, as one write.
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

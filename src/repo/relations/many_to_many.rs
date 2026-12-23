//! Many-to-many operations: `attach`, `detach`, `update_join`, the whole-set `sync`, and
//! `detach_all`, which releases every join row of the parent. They change join rows only, never
//! the targets.

use std::collections::HashSet;
use std::marker::PhantomData;

use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, EntityTrait, IdenStatic, ModelTrait, QueryFilter,
    Value,
};
use serde_json::Map;

use super::{rows_of_parent, writable};
use crate::association::reference::{binding_values, selectable_among};
use crate::association::util::{
    ActiveModelOf, ColumnOf, IN_LIST_MAX, ModelOf, check_key, left_the_association, require_parent,
    row_id_of,
};
use crate::association::{
    BelongsToOf, ManyToManyOf, ReferenceCheck, primary_column, reference_check, row_key,
};
use crate::context::Context;
use crate::dome::{Dome, DomeEntity};
use crate::key::{Key, RowId, RowKey};
use crate::marshal::{FieldError, FieldErrors};
use crate::meta::not_deleted;
use crate::repo::{IndexedFieldError, Repo, RepoError, all_shared};

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    /// Returns the many-to-many operations of `association` on the row `parent_id`.
    ///
    /// Each operation checks and locks the parent like those of `has_many`, in its own transaction
    /// or the one it is called in: the parent needs only `can(View)` and `row_access(View)`, and is
    /// not written. As described there, an `Err` fails the transaction it joined, and a unique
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
    pub fn belongs_to_many<J: Dome, T: Dome, K: RowKey, TK: RowKey>(
        &self,
        association: ManyToManyOf<D, J, T, K, TK>,
        parent_id: Key<D>,
    ) -> ManyToManyHandle<'c, D, J, T, K, TK> {
        ManyToManyHandle {
            handle: self.with_context(self.context()),
            association,
            parent_id,
        }
    }
}

/// The many-to-many operations of one association on one parent row, from
/// `Repo::belongs_to_many`.
///
/// The declaration must match the registered one and have no `filter` or `finder`: such a
/// declaration is read-only, and every operation returns a `Db` error before writing. The
/// association must be `usable` (`Forbidden`). Join rows are read and written through the join
/// table's Dome, so its permissions, validation, hooks and observers apply; target rows are never
/// changed.
///
/// Current pairs are the join rows of the parent within the join Dome's `row_access(View)` and
/// `before_find` whose target is within the target Dome's `row_access(View)` and `before_find`. A
/// pair whose target is missing or soft-deleted is not a pair of the association.
pub struct ManyToManyHandle<'c, D: Dome, J: Dome, T: Dome, K: RowKey, TK: RowKey> {
    handle: Repo<'c, D>,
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
    /// they are, attributes and order included.
    ///
    /// Before writing: a NULL parent `binding_key` value is a `Validation` error `invalid` under
    /// `name`. A repeated id is `duplicate` and a new target that is not `selectable` is
    /// `invalid_ref`, both in a `RepoError::IndexedValidation` with the position of the id in
    /// `ids` (counting the ids already linked) and no `field`. A new join row gets only the two key
    /// columns before its Dome's hooks run; its validation errors are in an `IndexedValidation`
    /// with the position of the id and the column as `field`, one per error.
    ///
    /// A pair hidden by the join Dome's `row_access(View)` or `before_find` is not a current pair,
    /// nor is one another transaction is saving through the join Dome's Repo, so its target gets a
    /// second pair. A unique index on the parent and target columns refuses that (`Duplicate`).
    pub async fn attach(&self, ids: Vec<Key<T>>) -> Result<(), RepoError> {
        self.run(async |links| links.attach(ids).await).await
    }

    /// Unlinks the parent from the targets `ids` by deleting their current pairs in order,
    /// through the join Dome's `Repo::delete`. A target without a current pair is left as it is.
    ///
    /// Before writing: a NULL parent `binding_key` value is a `Validation` error `invalid` under
    /// `name`, and a repeated id is `duplicate` in a `RepoError::IndexedValidation` with its
    /// position in `ids`. The pairs are those of the start, locked: if a hook of an earlier pair
    /// moves a later one away from the parent or its target, it is a `Db` error, and if it deletes
    /// one, it is `NotFound`. Pairs a hook adds are kept.
    pub async fn detach(&self, ids: Vec<Key<T>>) -> Result<(), RepoError> {
        self.run(async |links| links.detach(ids).await).await
    }

    /// Deletes every join row of the parent through the join Dome's `Repo::delete`, in primary
    /// key order, also those whose target is missing or soft-deleted.
    ///
    /// A join row hidden by the join Dome's `row_access(View)` or `before_find` makes it
    /// `Forbidden` before anything is deleted. The join rows are those of the start: if a hook of
    /// an earlier row or another transaction moves a later one away from the parent, it is a `Db`
    /// error, and if it deletes one, it is `NotFound`. Join rows they add are kept.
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
    /// the end: pairs that a hook, or another transaction through the join Dome's Repo, adds or
    /// removes are the app's. If one of them moves a pair to delete away from the parent or its
    /// target, it is a `Db` error, and if it deletes one, it is `NotFound`. Adding a pair that
    /// another transaction has saved is `Duplicate` with the unique index described for `attach`.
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
        self.run(async |links| links.update_join(target, changes).await)
            .await
    }

    // Runs `op` on the registered declaration in the transaction that locks the parent.
    async fn run<R>(
        &self,
        op: impl AsyncFnOnce(Links<'_, J, T, TK>) -> Result<R, RepoError>,
    ) -> Result<R, RepoError> {
        self.handle
            .write(async |repo| {
                let parent = repo.read_parent(self.parent_id.clone()).await?;
                op(Links::open(repo.context(), self.association, &parent).await?).await
            })
            .await
    }
}

fn row_ids<K: RowKey>(ids: Vec<K>) -> Vec<RowId> {
    ids.into_iter().map(RowKey::into_row_id).collect()
}

// The first belongsTo registered on `foreign_key` of the join row, which is the one a save checks,
// if it is to `binding` of `T`. One to another Dome of the same table may let the caller view other
// rows and is left to the save of each row.
fn reference_to<J: Dome, T: Dome, K: RowKey>(
    ctx: &Context,
    foreign_key: ColumnOf<J>,
    binding: ColumnOf<T>,
) -> Option<&dyn ReferenceCheck> {
    let relation = ctx
        .registry()
        .relations_of::<J::Entity>()?
        .iter()
        .find(|relation| {
            reference_check(relation.as_ref())
                .is_some_and(|check| check.foreign_key() == foreign_key.as_str())
        })?;
    let belongs_to = relation.as_any().downcast_ref::<BelongsToOf<J, T, K>>()?;
    (belongs_to.binding_column().as_str() == binding.as_str()).then_some(belongs_to)
}

// The registered declaration of a many-to-many, with the parent's value of its binding column.
struct Links<'a, J: Dome, T: Dome, TK: RowKey> {
    ctx: &'a Context,
    dome: &'static str,
    name: &'static str,
    binding: &'static str,
    parent_column: ColumnOf<J>,
    target_column: ColumnOf<J>,
    target_binding: ColumnOf<T>,
    binds_target: bool,
    parent: Option<RowId>,
    // The belongsTo of the join row to the parent and to the target, if it is the same declaration
    // from the other side.
    parent_ref: Option<&'a dyn ReferenceCheck>,
    target_ref: Option<&'a dyn ReferenceCheck>,
    _key: PhantomData<fn() -> TK>,
}

impl<'a, J: Dome, T: Dome, TK: RowKey> Links<'a, J, T, TK> {
    async fn open<D: Dome, K: RowKey>(
        ctx: &'a Context,
        association: ManyToManyOf<D, J, T, K, TK>,
        parent: &ModelOf<D>,
    ) -> Result<Self, RepoError> {
        let name = association.name();
        let (registered, info) = writable::<D, ManyToManyOf<D, J, T, K, TK>>(ctx, name).await?;
        let binding = registered.binding_column();
        let parent_column = registered.foreign_key();
        let target_column = registered.target_foreign_key();
        let target_binding = registered.target_binding_column();
        Ok(Self {
            ctx,
            dome: <D as Dome>::dome_name(),
            name,
            binding: binding.as_str(),
            parent_column,
            target_column,
            target_binding,
            binds_target: info.target_binding_key.is_some(),
            parent: row_id_of(parent, binding),
            parent_ref: reference_to::<J, D, K>(ctx, parent_column, binding),
            target_ref: reference_to::<J, T, TK>(ctx, target_column, target_binding),
            _key: PhantomData,
        })
    }

    fn join(&self) -> Repo<'a, J> {
        self.ctx.repo::<J>()
    }

    async fn attach<K: RowKey>(&self, ids: Vec<K>) -> Result<(), RepoError> {
        let mut errors = FieldErrors::default();
        let Some(parent) = self.require_parent(!ids.is_empty(), &mut errors) else {
            return errors.into_result();
        };
        if ids.is_empty() {
            return Ok(());
        }
        let ids = row_ids(ids);
        let mut inputs = Vec::new();
        let repeated = self.repeated(&ids, &mut inputs);
        let values = self.target_values(&ids).await?;
        let mut linked: HashSet<RowId> = self
            .pairs(&parent, None)
            .await?
            .iter()
            .filter_map(|pair| self.target_of(pair))
            .collect();
        let adding = self
            .new_targets(&ids, values, &repeated, &mut linked, &mut inputs)
            .await?;
        self.indexed(inputs)?;
        self.add(&parent, adding).await
    }

    async fn detach<K: RowKey>(&self, ids: Vec<K>) -> Result<(), RepoError> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut errors = FieldErrors::default();
        let Some(parent) = self.require_parent(true, &mut errors) else {
            return errors.into_result();
        };
        let ids = row_ids(ids);
        let mut inputs = Vec::new();
        self.repeated(&ids, &mut inputs);
        self.indexed(inputs)?;
        let mut seen = HashSet::new();
        let values: Vec<RowId> = self
            .target_values(&ids)
            .await?
            .into_iter()
            .flatten()
            .filter(|value| seen.insert(value.clone()))
            .collect();
        if values.is_empty() {
            return Ok(());
        }
        let pairs = self.current(&parent, Some(values.as_slice())).await?;
        for value in values {
            for id in self.keys_of(&pairs, &value) {
                self.remove_pair(id, &parent, Some(value.clone())).await?;
            }
        }
        Ok(())
    }

    // Concerns the join rows themselves, independent of the targets.
    async fn detach_all(&self) -> Result<(), RepoError> {
        let Some(parent) = self.parent.as_ref() else {
            return Ok(());
        };
        let all = rows_of_parent::<J>(self.ctx, self.parent_column, parent)?
            .all(&self.ctx.repo_conn().await?)
            .await?;
        let mut ids: Vec<_> = all.iter().filter_map(row_key::<J>).collect();
        let visible: HashSet<_> = self
            .pairs(parent, None)
            .await?
            .iter()
            .filter_map(row_key::<J>)
            .collect();
        if ids.len() != all.len() || !ids.iter().all(|id| visible.contains(id)) {
            return Err(RepoError::Forbidden);
        }
        ids.sort();
        for id in ids {
            self.remove_pair(id, parent, None).await?;
        }
        Ok(())
    }

    async fn sync<K: RowKey>(&self, ids: Vec<K>) -> Result<(), RepoError> {
        let mut errors = FieldErrors::default();
        let Some(parent) = self.require_parent(!ids.is_empty(), &mut errors) else {
            return errors.into_result();
        };
        let current = self.whole_set(&parent).await?;
        let ids = row_ids(ids);
        let mut inputs = Vec::new();
        let repeated = self.repeated(&ids, &mut inputs);
        let values = self.target_values(&ids).await?;
        let wanted: HashSet<RowId> = values.iter().flatten().cloned().collect();
        let mut linked: HashSet<RowId> = current
            .iter()
            .filter_map(|pair| self.target_of(pair))
            .collect();
        let adding = self
            .new_targets(&ids, values, &repeated, &mut linked, &mut inputs)
            .await?;
        self.indexed(inputs)?;
        let mut left_out: Vec<(Key<J>, RowId)> = current
            .iter()
            .filter_map(|pair| Some((row_key::<J>(pair)?, self.target_of(pair)?)))
            .filter(|(_, value)| !wanted.contains(value))
            .collect();
        left_out.sort();
        for (id, value) in left_out {
            self.remove_pair(id, &parent, Some(value)).await?;
        }
        self.add(&parent, adding).await
    }

    async fn update_join<K: RowKey>(
        &self,
        target: K,
        mut changes: ActiveModelOf<J>,
    ) -> Result<ModelOf<J>, RepoError> {
        self.check_changes(&changes)?;
        let Some(parent) = self.parent.clone() else {
            return Err(RepoError::NotFound);
        };
        let Some(value) = self
            .target_values(&[target.into_row_id()])
            .await?
            .pop()
            .flatten()
        else {
            return Err(RepoError::NotFound);
        };
        let now = self
            .current(&parent, Some(std::slice::from_ref(&value)))
            .await?
            .into_iter()
            .min_by_key(row_key::<J>)
            .ok_or(RepoError::NotFound)?;
        let pk = primary_column::<J>();
        let key: Value = now.get(pk);
        check_key::<J>(&changes, &key)?;
        changes.try_set(pk, key)?;
        self.join().update_child_row(changes).await
    }

    fn target_of(&self, pair: &ModelOf<J>) -> Option<RowId> {
        row_id_of(pair, self.target_column)
    }

    // The primary keys of the pairs of the target `value`, in ascending order.
    fn keys_of(&self, pairs: &[ModelOf<J>], value: &RowId) -> Vec<Key<J>> {
        let mut keys: Vec<Key<J>> = pairs
            .iter()
            .filter(|pair| self.target_of(pair).as_ref() == Some(value))
            .filter_map(row_key::<J>)
            .collect();
        keys.sort();
        keys
    }

    fn require_parent(&self, has_input: bool, errors: &mut FieldErrors) -> Option<RowId> {
        require_parent(
            self.ctx.registry().messages(),
            self.parent.clone(),
            self.name,
            self.binding,
            has_input,
            errors,
        )
    }

    fn check_changes(&self, am: &ActiveModelOf<J>) -> Result<(), RepoError> {
        for column in [self.parent_column, self.target_column] {
            if matches!(am.get(column), ActiveValue::Set(_)) {
                return Err(RepoError::ManagedColumn(column.as_str().to_string()));
            }
        }
        Ok(())
    }

    // Adds `duplicate` for an id seen before, and returns which ids repeat one.
    fn repeated(&self, ids: &[RowId], errors: &mut Vec<IndexedFieldError>) -> Vec<bool> {
        let mut seen: HashSet<&RowId> = HashSet::new();
        let repeated: Vec<bool> = ids.iter().map(|id| !seen.insert(id)).collect();
        for (index, _) in repeated.iter().enumerate().filter(|(_, r)| **r) {
            errors.push(self.input_error(index, "duplicate"));
        }
        repeated
    }

    fn input_error(&self, index: usize, code: &'static str) -> IndexedFieldError {
        IndexedFieldError {
            index,
            field: None,
            error: FieldError {
                code,
                params: Map::new(),
                message: self.ctx.registry().messages().text(code, &[]),
            },
        }
    }

    // The errors of the inputs, in input order, as `IndexedValidation` under the association name.
    fn indexed(&self, mut errors: Vec<IndexedFieldError>) -> Result<(), RepoError> {
        if errors.is_empty() {
            return Ok(());
        }
        errors.sort_by_key(|e| e.index);
        Err(RepoError::IndexedValidation {
            association: self.name,
            errors,
        })
    }

    // The value for the join table's target column of each id: the target's `binding_key` column
    // if set (`None` if the target is missing or the value is null), else the id.
    async fn target_values(&self, ids: &[RowId]) -> Result<Vec<Option<RowId>>, RepoError> {
        if !self.binds_target {
            return Ok(ids.iter().cloned().map(Some).collect());
        }
        let found = binding_values::<T>(self.ctx, self.target_binding, ids).await?;
        Ok(ids.iter().map(|id| found.get(id).cloned()).collect())
    }

    // The join rows of the parent within the join Dome's `row_access(View)` and `before_find`.
    // `only` narrows them to the given target values and locks them, as they are about to be
    // written. The whole list is not locked, for the reason given at `Children::current`.
    async fn pairs(
        &self,
        parent: &RowId,
        only: Option<&[RowId]>,
    ) -> Result<Vec<ModelOf<J>>, RepoError> {
        let find = || {
            self.join()
                .find()
                .for_association()
                .filter(self.parent_column.eq(Value::from(parent)))
        };
        let Some(values) = only else {
            return find().all().await;
        };
        let mut pairs = Vec::new();
        for values in values.chunks(IN_LIST_MAX) {
            let among = self.target_column.is_in(values.iter().map(Value::from));
            pairs.extend(find().filter(among).lock_exclusive().all().await?);
        }
        Ok(pairs)
    }

    // The pairs whose target is within the target Dome's `row_access(View)` and `before_find`. The
    // targets are read with a shared lock, so that MySQL does not take them from an older snapshot.
    async fn current(
        &self,
        parent: &RowId,
        only: Option<&[RowId]>,
    ) -> Result<Vec<ModelOf<J>>, RepoError> {
        let pairs = self.pairs(parent, only).await?;
        let mut targets: Vec<TK> = pairs
            .iter()
            .filter_map(|pair| TK::from_row_id(&self.target_of(pair)?))
            .collect();
        targets.sort();
        targets.dedup();
        let mut visible: HashSet<RowId> = HashSet::new();
        for targets in targets.chunks(IN_LIST_MAX) {
            let rows = self
                .ctx
                .repo::<T>()
                .find()
                .for_association()
                .filter(self.target_binding.is_in(targets.iter().cloned()))
                .lock_shared()
                .all()
                .await?;
            visible.extend(
                rows.iter()
                    .filter_map(|target| row_id_of(target, self.target_binding)),
            );
        }
        Ok(pairs
            .into_iter()
            .filter(|pair| self.target_of(pair).is_some_and(|v| visible.contains(&v)))
            .collect())
    }

    // Every pair of the parent, read from the join table itself so that neither Dome's `row_access`
    // nor `before_find` leaves one out, with a target that exists and is not soft-deleted.
    async fn all(&self, parent: &RowId) -> Result<Vec<ModelOf<J>>, RepoError> {
        let pairs = rows_of_parent::<J>(self.ctx, self.parent_column, parent)?
            .all(&self.ctx.repo_conn().await?)
            .await?;
        let targets: Vec<RowId> = pairs
            .iter()
            .filter_map(|pair| self.target_of(pair))
            .collect();
        let alive = self.alive_targets(&targets).await?;
        Ok(pairs
            .into_iter()
            .filter(|pair| self.target_of(pair).is_some_and(|v| alive.contains(&v)))
            .collect())
    }

    // Join rows are deleted one by one from a list read first, and a hook of an earlier row may
    // have moved the join row `id` away from the parent or, if `target` is given, that target.
    async fn remove_pair(
        &self,
        id: Key<J>,
        parent: &RowId,
        target: Option<RowId>,
    ) -> Result<(), RepoError> {
        let mut member = vec![(self.parent_column, parent.clone())];
        member.extend(target.map(|value| (self.target_column, value)));
        self.join()
            .remove_member_without_transaction(id, &member, || {
                left_the_association(self.dome, self.name)
            })
            .await
    }

    // The `values` whose target exists and is not soft-deleted, read from the target table itself
    // without its Dome's `row_access` or `before_find`, with a shared lock like `current`.
    async fn alive_targets(&self, values: &[RowId]) -> Result<HashSet<RowId>, RepoError> {
        let mut keys: Vec<TK> = values.iter().filter_map(TK::from_row_id).collect();
        keys.sort();
        keys.dedup();
        let kept = not_deleted::<T::Entity>(self.ctx.registry().registered_meta::<T>()?)?;
        let mut alive = HashSet::new();
        for keys in keys.chunks(IN_LIST_MAX) {
            let mut select = <T::Entity as EntityTrait>::find()
                .filter(self.target_binding.is_in(keys.iter().cloned()));
            if let Some(kept) = &kept {
                select = select.filter(kept.clone());
            }
            let rows = all_shared(self.ctx, select).await?;
            alive.extend(
                rows.iter()
                    .filter_map(|target| row_id_of(target, self.target_binding)),
            );
        }
        Ok(alive)
    }

    // The current pairs, if every pair of the parent is one. Otherwise `Forbidden`, without telling
    // which or how many are hidden. A pair committed between the two reads is only among the
    // current ones, and is not a hidden one.
    async fn whole_set(&self, parent: &RowId) -> Result<Vec<ModelOf<J>>, RepoError> {
        let all: HashSet<Key<J>> = self
            .all(parent)
            .await?
            .iter()
            .filter_map(row_key::<J>)
            .collect();
        let current = self.current(parent, None).await?;
        let visible: HashSet<Key<J>> = current.iter().filter_map(row_key::<J>).collect();
        if !all.is_subset(&visible) {
            return Err(RepoError::Forbidden);
        }
        Ok(current)
    }

    // Checks the targets of `ids` that have no pair in `linked` and returns them with their
    // index: one that is not `selectable` is `invalid_ref`. Repeated ids are skipped.
    async fn new_targets(
        &self,
        ids: &[RowId],
        values: Vec<Option<RowId>>,
        repeated: &[bool],
        linked: &mut HashSet<RowId>,
        errors: &mut Vec<IndexedFieldError>,
    ) -> Result<Vec<(usize, RowId)>, RepoError> {
        let candidates: Vec<RowId> = ids
            .iter()
            .zip(&values)
            .zip(repeated)
            .filter(|((_, value), repeated)| {
                !**repeated && value.as_ref().is_some_and(|value| !linked.contains(value))
            })
            .map(|((id, _), _)| id.clone())
            .collect();
        let selectable = selectable_among::<T>(self.ctx, &candidates).await?;
        let mut adding = Vec::new();
        for (index, (id, value)) in ids.iter().zip(values).enumerate() {
            if repeated[index] {
                continue;
            }
            if let Some(value) = &value
                && linked.contains(value)
            {
                continue;
            }
            match value {
                Some(value) if selectable.contains(id) => {
                    linked.insert(value.clone());
                    adding.push((index, value));
                }
                _ => errors.push(self.input_error(index, "invalid_ref")),
            }
        }
        Ok(adding)
    }

    // The references of the join rows to `adding` that their saves need not check: the parent,
    // checked here once, and the targets. `new_targets` checked those by their primary key, so a
    // value of another column, read before that, may have changed since.
    async fn checked_refs(
        &self,
        parent: &RowId,
        adding: &[(usize, RowId)],
    ) -> Result<HashSet<(&'static str, RowId)>, RepoError> {
        let mut checked = HashSet::new();
        if let Some(check) = self.parent_ref
            && check.check_exists(self.ctx, parent).await?
        {
            checked.insert((check.name(), parent.clone()));
        }
        if let Some(check) = self.target_ref
            && self.target_binding.as_str() == primary_column::<T>().as_str()
        {
            let targets = adding.iter().map(|(_, value)| value.clone());
            checked.extend(targets.map(|value| (check.name(), value)));
        }
        Ok(checked)
    }

    // Adds a join row with only the two key columns for each target, in order. Validation errors
    // of a row are collected with its index and column, and the other rows are still written;
    // other errors return at once.
    async fn add(&self, parent: &RowId, adding: Vec<(usize, RowId)>) -> Result<(), RepoError> {
        if adding.is_empty() {
            return Ok(());
        }
        let checked = self.checked_refs(parent, &adding).await?;
        let join = self.join().with_known_refs(checked);
        let mut errors = Vec::new();
        for (index, value) in adding {
            let mut am = <ActiveModelOf<J> as ActiveModelTrait>::default();
            am.try_set(self.parent_column, Value::from(parent))?;
            am.try_set(self.target_column, Value::from(&value))?;
            match join.save_row(am, None, true).await {
                Ok(_) => {}
                Err(RepoError::Validation(e)) => {
                    errors.extend(e.0.into_iter().flat_map(|(field, list)| {
                        list.into_iter().map(move |error| IndexedFieldError {
                            index,
                            field: Some(field.clone()),
                            error,
                        })
                    }));
                }
                Err(e) => return Err(e),
            }
        }
        self.indexed(errors)
    }
}

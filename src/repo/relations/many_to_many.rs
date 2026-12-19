//! Many-to-many operations on the parent of a `RelationEdit`: `attach`, `detach`, `update_join`,
//! the whole-set `sync` and `reorder`, and `detach_all` for a parent deletion. They change join
//! rows only, never the targets.

use std::collections::{HashMap, HashSet};
use std::marker::PhantomData;

use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, ConnectionTrait, DbErr, EntityTrait, IdenStatic,
    ModelTrait, QueryFilter, QuerySelect, Select, Value,
};

use super::{Positions, RelationEdit, in_given_order, not_writable, validation};
use crate::association::reference::{binding_values, matching_by, selectable};
use crate::association::util::{
    ColumnOf, ModelOf, handle_of, left_the_association, require_parent, row_id_of,
    strip_same_values,
};
use crate::association::{
    Association, ManyToManyOf, RelationCondition, primary_column, resolve, row_key,
};
use crate::context::Context;
use crate::key::{Key, RowId, RowKey};
use crate::marshal::FieldErrors;
use crate::meta::{Lifecycle, active_column};
use crate::repo::{GuardedRepo, Repo, RepoEntity, RepoError, RepoHandle, shared_lock};

impl<'c, R, E> RepoHandle<'c, R>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
{
    /// Returns the many-to-many operations of `association` on the row `parent_id`.
    ///
    /// Each operation runs in its own edit: `edit_relations(parent_id, ..)`, the operation of
    /// `ManyToManyEdit`, then `finish`, or a rollback and the operation's error. The handle can run
    /// any number of operations; `unchecked` and `option` carry over to the edits.
    pub fn belongs_to_many<J: GuardedRepo, T: GuardedRepo, K: RowKey, TK: RowKey>(
        &self,
        association: ManyToManyOf<R, J, T, K, TK>,
        parent_id: Key<R>,
    ) -> ManyToManyHandle<'c, R, J, T, K, TK> {
        ManyToManyHandle {
            handle: self.with_context(self.context()),
            association,
            parent_id,
            expected: None,
        }
    }
}

/// The many-to-many operations of one association on the parent of a `RelationEdit`.
///
/// The declaration must match the registered one and have no `filter` or `finder`: such a
/// declaration is read-only, and every operation returns a `Db` error before writing. Without
/// `unchecked`, the association must be `usable` (`Forbidden`). Join rows are read and written
/// through the join table's Repo, so its Policy, validation, hooks and observers apply; target
/// rows are never changed. Any `Err` makes the edit's `finish` fail.
///
/// Current pairs are the join rows of the parent within the join Repo's View scope and
/// `before_find` whose target is within the target Repo's View scope and `before_find`. A pair
/// whose target is missing or soft-deleted is not a pair of the association. In an edit from
/// `insert_relations` only `attach` and `sync` that leaves no pair out are allowed (`Forbidden`
/// otherwise).
pub struct ManyToManyEdit<'e, R: GuardedRepo, J: GuardedRepo, T: GuardedRepo, K: RowKey, TK: RowKey>
{
    edit: &'e mut RelationEdit<R>,
    association: ManyToManyOf<R, J, T, K, TK>,
}

impl<'e, R, E, J, T, K, TK> ManyToManyEdit<'e, R, J, T, K, TK>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
    J: GuardedRepo,
    T: GuardedRepo,
    K: RowKey,
    TK: RowKey,
{
    pub(super) fn new(
        edit: &'e mut RelationEdit<R>,
        association: ManyToManyOf<R, J, T, K, TK>,
    ) -> Self {
        Self { edit, association }
    }

    /// Links the parent to the targets `ids` it is not linked to yet. Pairs that exist are left as
    /// they are, attributes and order included.
    ///
    /// Before writing: a NULL parent `binding_key` value is `invalid` under `name`, a repeated id
    /// is `duplicate` under `name.index`, and a new target that is not `selectable` (checked
    /// unless `unchecked`) is `invalid_ref` under `name.index`. A new join row gets only the two
    /// key columns before its Repo's hooks run; its validation errors are under
    /// `name.index._joinData`.
    ///
    /// A pair hidden by the join Repo's View scope or `before_find` is not a current pair, so its
    /// target gets a second pair. If join rows can be hidden, a unique index on the parent and
    /// target columns refuses that.
    pub async fn attach(&mut self, ids: Vec<Key<T>>) -> Result<(), RepoError> {
        let result = self.attach_targets(ids).await;
        self.edit.record(result)
    }

    /// Unlinks the parent from the targets `ids` by deleting their current pairs in order,
    /// through the join Repo's `delete`. A target without a current pair is left as it is.
    ///
    /// Before writing: a NULL parent `binding_key` value is `invalid` under `name`, and a repeated
    /// id is `duplicate` under `name.index`. If a hook moves a pair away from the parent or its
    /// target before it is deleted, it is a `Db` error.
    pub async fn detach(&mut self, ids: Vec<Key<T>>) -> Result<(), RepoError> {
        let result = self.detach_targets(ids).await;
        self.edit.record(result)
    }

    /// Makes `ids` the targets of the parent. It first deletes the current pairs of other targets,
    /// in primary key order, through the join Repo's `delete`, then adds the missing pairs in
    /// order like `attach`. Kept pairs are left as they are, attributes and order included.
    ///
    /// It needs every pair of the parent to be a current pair: a pair or a target hidden by the
    /// View scope or `before_find` of its Repo makes it `Forbidden`, also `unchecked`. A pair whose
    /// target is missing or soft-deleted is not one of its pairs and is kept, so `sync(vec![])`
    /// does not release every join row; `detach_all` of `RepoHandle::begin_delete` does. The ids
    /// are checked like `attach`. If hooks move a pair away before it is deleted, or add or remove
    /// pairs, it is a `Db` error.
    pub async fn sync(&mut self, ids: Vec<Key<T>>) -> Result<(), RepoError> {
        let result = self.sync_pairs(ids).await;
        self.edit.record(result)
    }

    /// Updates the current pair of the target `target` and returns it, writing only values that
    /// differ from the current row (no write and the current row if none do).
    ///
    /// A `Set` key column to the parent or the target, or a primary key other than the pair's, is
    /// a `ManagedColumn`. A target without a current pair is `NotFound`. Validation error keys have
    /// no prefix.
    pub async fn update_join(
        &mut self,
        target: Key<T>,
        changes: <J::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<J>, RepoError> {
        let result = self.update_pair(target, changes).await;
        self.edit.record(result)
    }

    /// Numbers the pairs from 1 in the order of their targets `targets`, in the order column of
    /// the join Repo (`RepoConfig::order_column`). The pairs and the targets' own order do not
    /// change.
    ///
    /// `targets` must name the target of every pair exactly once: a repeated id is `duplicate`
    /// and an id without a current pair is `not_found`, under `name.index`; if they are all valid,
    /// a pair left out is `incomplete` under `name`. Like `sync`, it needs every pair and its
    /// target to be visible (`Forbidden`). A join Repo without an order column, or more than one
    /// pair with the same target, is a `Db` error, and in an edit from `insert_relations` it is
    /// `Forbidden`.
    ///
    /// Only pairs whose number changes are written, in the order of `targets`, through the join
    /// Repo as an update of the order column, with its Policy, column permissions, validation,
    /// hooks and observers. Each of them must be within the join Repo's Edit scope and
    /// `before_find` (`Forbidden` otherwise, before anything is written). They are first moved
    /// past the positions in use with a bare UPDATE, so that a unique index on the parent and the
    /// position does not stop them; hooks and observers see the row as it was before. If hooks
    /// leave a row at another number or move it away, it is a `Db` error. Without a change it
    /// writes nothing.
    pub async fn reorder(&mut self, targets: Vec<Key<T>>) -> Result<(), RepoError> {
        let result = self.reorder_pairs(targets).await;
        self.edit.record(result)
    }

    pub(super) async fn detach_all(&mut self) -> Result<(), RepoError> {
        let result = self.delete_join_rows().await;
        self.edit.record(result)
    }

    // A parent deletion concerns the join rows themselves, independent of the targets.
    async fn delete_join_rows(&mut self) -> Result<(), RepoError> {
        let edit = &mut *self.edit;
        let links = Links::open(&edit.tx, edit.unchecked, self.association, &edit.parent).await?;
        let Some(parent) = links.parent.as_ref() else {
            return Ok(());
        };
        let all = links
            .every_join_row(parent)?
            .all(links.ctx.repo_conn().await?.db())
            .await?;
        let mut ids: Vec<_> = all.iter().filter_map(row_key::<J>).collect();
        let visible: HashSet<_> = links
            .pairs(parent, None)
            .await?
            .iter()
            .filter_map(row_key::<J>)
            .collect();
        if ids.len() != all.len()
            || ids.len() != visible.len()
            || !ids.iter().all(|id| visible.contains(id))
        {
            return Err(RepoError::Forbidden);
        }
        ids.sort();
        for id in ids {
            let value: Value = id.clone().into();
            if links
                .every_join_row(parent)?
                .filter(primary_column::<J>().eq(value))
                .one(links.ctx.repo_conn().await?.db())
                .await?
                .is_none()
            {
                return Err(left_the_association(links.repo, links.name));
            }
            links.join().remove_without_transaction(id, false).await?;
        }
        Ok(())
    }

    async fn attach_targets(&mut self, ids: Vec<Key<T>>) -> Result<(), RepoError> {
        let edit = &mut *self.edit;
        let links = Links::open(&edit.tx, edit.unchecked, self.association, &edit.parent).await?;
        let mut errors = FieldErrors::default();
        let Some(parent) = links.require_parent(!ids.is_empty(), &mut errors) else {
            return validation(errors);
        };
        if ids.is_empty() {
            return Ok(());
        }
        let ids = row_ids(ids);
        let repeated = links.repeated(&ids, &mut errors);
        let values = links.target_values(&ids).await?;
        let mut linked: HashSet<RowId> = links
            .pairs(&parent, None)
            .await?
            .iter()
            .filter_map(|pair| links.target_of(pair))
            .collect();
        let adding = links
            .new_targets(&ids, values, &repeated, &mut linked, &mut errors)
            .await?;
        validation(errors)?;
        links.add(&parent, adding, &mut edit.changed).await
    }

    async fn detach_targets(&mut self, ids: Vec<Key<T>>) -> Result<(), RepoError> {
        let edit = &mut *self.edit;
        let links = Links::open(&edit.tx, edit.unchecked, self.association, &edit.parent).await?;
        if edit.new {
            return Err(RepoError::Forbidden);
        }
        if ids.is_empty() {
            return Ok(());
        }
        let mut errors = FieldErrors::default();
        let Some(parent) = links.require_parent(true, &mut errors) else {
            return validation(errors);
        };
        let ids = row_ids(ids);
        links.repeated(&ids, &mut errors);
        validation(errors)?;
        let mut seen = HashSet::new();
        let values: Vec<RowId> = links
            .target_values(&ids)
            .await?
            .into_iter()
            .flatten()
            .filter(|value| seen.insert(value.clone()))
            .collect();
        if values.is_empty() {
            return Ok(());
        }
        let pairs = links.current(&parent, Some(values.as_slice())).await?;
        let join = links.join();
        for value in &values {
            for id in links.keys_of(&pairs, value) {
                links.check_still_linked(&parent, &id, value).await?;
                join.remove_without_transaction(id, false).await?;
                edit.changed = true;
            }
        }
        Ok(())
    }

    async fn sync_pairs(&mut self, ids: Vec<Key<T>>) -> Result<(), RepoError> {
        let edit = &mut *self.edit;
        let links = Links::open(&edit.tx, edit.unchecked, self.association, &edit.parent).await?;
        let mut errors = FieldErrors::default();
        let Some(parent) = links.require_parent(!ids.is_empty(), &mut errors) else {
            return validation(errors);
        };
        let current = links.whole_set(&parent).await?;
        let ids = row_ids(ids);
        let repeated = links.repeated(&ids, &mut errors);
        let values = links.target_values(&ids).await?;
        let wanted: HashSet<RowId> = values.iter().flatten().cloned().collect();
        let mut linked: HashSet<RowId> = current
            .iter()
            .filter_map(|pair| links.target_of(pair))
            .collect();
        let adding = links
            .new_targets(&ids, values, &repeated, &mut linked, &mut errors)
            .await?;
        validation(errors)?;
        let mut left_out: Vec<(Key<J>, RowId)> = current
            .iter()
            .filter_map(|pair| Some((row_key::<J>(pair)?, links.target_of(pair)?)))
            .filter(|(_, value)| !wanted.contains(value))
            .collect();
        left_out.sort();
        if !left_out.is_empty() {
            if edit.new {
                return Err(RepoError::Forbidden);
            }
            let join = links.join();
            for (id, value) in left_out {
                links.check_still_linked(&parent, &id, &value).await?;
                join.remove_without_transaction(id, false).await?;
                edit.changed = true;
            }
        }
        links.add(&parent, adding, &mut edit.changed).await?;
        // Delete and save hooks may have added or removed pairs.
        let now: HashSet<RowId> = links
            .all(&parent)
            .await?
            .iter()
            .filter_map(|pair| links.target_of(pair))
            .collect();
        if now != wanted {
            return Err(links.set_changed("the pairs changed while being synced"));
        }
        Ok(())
    }

    async fn update_pair(
        &mut self,
        target: Key<T>,
        mut changes: <J::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<J>, RepoError> {
        let edit = &mut *self.edit;
        let links = Links::open(&edit.tx, edit.unchecked, self.association, &edit.parent).await?;
        if edit.new {
            return Err(RepoError::Forbidden);
        }
        links.check_changes(&changes)?;
        let Some(parent) = links.parent.clone() else {
            return Err(RepoError::NotFound);
        };
        let Some(value) = links
            .target_values(&[target.into_row_id()])
            .await?
            .pop()
            .flatten()
        else {
            return Err(RepoError::NotFound);
        };
        let now = links
            .current(&parent, Some(std::slice::from_ref(&value)))
            .await?
            .into_iter()
            .min_by_key(row_key::<J>)
            .ok_or(RepoError::NotFound)?;
        let pk = primary_column::<J>();
        let key: Value = now.get(pk);
        if changes
            .get(pk)
            .into_value()
            .is_some_and(|value| value != key)
        {
            return Err(RepoError::ManagedColumn(pk.as_str().to_string()));
        }
        changes.try_set(pk, key)?;
        strip_same_values::<J>(&mut changes, &now);
        let (model, written) = links.join().save_row_written(changes, false).await?;
        edit.changed |= written;
        Ok(model)
    }

    async fn reorder_pairs(&mut self, targets: Vec<Key<T>>) -> Result<(), RepoError> {
        let edit = &mut *self.edit;
        let links = Links::open(&edit.tx, edit.unchecked, self.association, &edit.parent).await?;
        let positions = Positions::<J>::open(
            links.ctx,
            edit.unchecked,
            links.repo,
            links.name,
            links.parent_column,
        )?;
        if edit.new {
            return Err(RepoError::Forbidden);
        }
        let mut errors = FieldErrors::default();
        let Some(parent) = links.require_parent(!targets.is_empty(), &mut errors) else {
            return validation(errors);
        };
        let mut current: HashMap<RowId, ModelOf<J>> = HashMap::new();
        for pair in links.whole_set(&parent).await? {
            let Some(value) = links.target_of(&pair) else {
                continue;
            };
            if current.insert(value, pair).is_some() {
                return Err(RepoError::Db(DbErr::Custom(format!(
                    "{}: association {} has more than one pair with the same target, so its pairs cannot be reordered",
                    links.repo, links.name
                ))));
            }
        }
        let ids = row_ids(targets);
        let values = links.target_values(&ids).await?;
        let rows = in_given_order(
            links.ctx.registry().messages(),
            links.name,
            ids.into_iter().zip(values).collect(),
            current,
        )?;
        positions.renumber(&parent, rows, &mut edit.changed).await
    }
}

fn row_ids<K: RowKey>(ids: Vec<K>) -> Vec<RowId> {
    ids.into_iter().map(RowKey::into_row_id).collect()
}

// The registered declaration of a many-to-many, with the parent's value of its binding column.
struct Links<'a, J: GuardedRepo, T: GuardedRepo, TK: RowKey> {
    ctx: &'a Context,
    unchecked: bool,
    repo: &'static str,
    name: &'static str,
    binding_key: Option<&'static str>,
    parent_column: ColumnOf<J>,
    target_column: ColumnOf<J>,
    target_binding: ColumnOf<T>,
    binds_target: bool,
    filter: RelationCondition,
    parent: Option<RowId>,
    _key: PhantomData<fn() -> TK>,
}

impl<'a, J: GuardedRepo, T: GuardedRepo, TK: RowKey> Links<'a, J, T, TK> {
    async fn open<R: GuardedRepo, K: RowKey>(
        ctx: &'a Context,
        unchecked: bool,
        association: ManyToManyOf<R, J, T, K, TK>,
        parent: &ModelOf<R>,
    ) -> Result<Self, RepoError> {
        let name = association.name();
        let registered = resolve::<R, ManyToManyOf<R, J, T, K, TK>>(ctx, name)?;
        let info = Association::info(registered);
        if info.filtered || info.finder {
            return Err(not_writable::<R>(name));
        }
        if !unchecked && !Association::usable(registered, ctx).await? {
            return Err(RepoError::Forbidden);
        }
        Ok(Self {
            ctx,
            unchecked,
            repo: <R as Repo>::repo_name(),
            name,
            binding_key: info.binding_key,
            parent_column: registered.foreign_key(),
            target_column: registered.target_foreign_key(),
            target_binding: registered.target_binding_column(),
            binds_target: info.target_binding_key.is_some(),
            filter: registered.relation_condition(),
            parent: row_id_of(parent, registered.binding_column()),
            _key: PhantomData,
        })
    }

    fn join(&self) -> RepoHandle<'a, J> {
        handle_of::<J>(self.ctx, self.unchecked)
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
            self.binding_key,
            has_input,
            errors,
        )
    }

    fn set_changed(&self, what: &str) -> RepoError {
        RepoError::Db(DbErr::Custom(format!(
            "{}: association {}: {what}",
            self.repo, self.name
        )))
    }

    fn check_changes(&self, am: &<J::Entity as EntityTrait>::ActiveModel) -> Result<(), RepoError> {
        for column in [self.parent_column, self.target_column] {
            if matches!(am.get(column), ActiveValue::Set(_)) {
                return Err(RepoError::ManagedColumn(column.as_str().to_string()));
            }
        }
        Ok(())
    }

    // Adds `duplicate` under `name.index` for an id seen before, and returns which ids repeat one.
    fn repeated(&self, ids: &[RowId], errors: &mut FieldErrors) -> Vec<bool> {
        let messages = self.ctx.registry().messages();
        let mut seen: HashSet<&RowId> = HashSet::new();
        let repeated: Vec<bool> = ids.iter().map(|id| !seen.insert(id)).collect();
        for (index, _) in repeated.iter().enumerate().filter(|(_, r)| **r) {
            errors.add(
                &format!("{}.{index}", self.name),
                "duplicate",
                &messages.text("duplicate", &[]),
            );
        }
        repeated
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

    // The join rows of the parent within the join Repo's View scope and `before_find`, locked so
    // that MySQL does not read them from an older snapshot. `only` narrows them to the given
    // target values.
    async fn pairs(
        &self,
        parent: &RowId,
        only: Option<&[RowId]>,
    ) -> Result<Vec<ModelOf<J>>, RepoError> {
        let mut find = self
            .join()
            .find()
            .for_association()
            .filter(self.parent_column.eq(Value::from(parent)))
            .lock_exclusive();
        if let Some(values) = only {
            find = find.filter(self.target_column.is_in(values.iter().map(Value::from)));
        }
        find.all().await
    }

    // The pairs whose target is within the target Repo's View scope and `before_find` and matches
    // the association's condition. The targets are read with a shared lock, so that MySQL does not
    // take them from an older snapshot.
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
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        targets.sort();
        targets.dedup();
        let mut find = handle_of::<T>(self.ctx, self.unchecked)
            .find()
            .for_association()
            .filter(self.target_binding.is_in(targets))
            .lock_shared();
        if let Some(condition) = self.filter.condition(self.ctx).await? {
            find = find.filter(condition);
        }
        let visible: HashSet<RowId> = find
            .all()
            .await?
            .iter()
            .filter_map(|target| row_id_of(target, self.target_binding))
            .collect();
        Ok(pairs
            .into_iter()
            .filter(|pair| self.target_of(pair).is_some_and(|v| visible.contains(&v)))
            .collect())
    }

    // Every pair of the parent, read from the join table itself so that neither Repo's scope nor
    // `before_find` leaves one out, with a target that exists, is not soft-deleted and matches the
    // association's condition. Locked like `pairs`.
    async fn all(&self, parent: &RowId) -> Result<Vec<ModelOf<J>>, RepoError> {
        let pairs = self
            .every_join_row(parent)?
            .all(self.ctx.repo_conn().await?.db())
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

    fn every_join_row(&self, parent: &RowId) -> Result<Select<J::Entity>, RepoError> {
        let spec = self.ctx.registry().spec_of::<J::Entity>();
        let mut select =
            <J::Entity as EntityTrait>::find().filter(self.parent_column.eq(Value::from(parent)));
        if spec.lifecycle == Lifecycle::SoftDelete
            && let Some(active) = active_column::<J::Entity>(&spec)?
        {
            select = select.filter(active.eq(true));
        }
        Ok(select.lock_exclusive())
    }

    // Join rows are deleted one by one from a list read first, and a hook of an earlier row may
    // have moved the join row `id` away from the parent or the target `value`.
    async fn check_still_linked(
        &self,
        parent: &RowId,
        id: &Key<J>,
        value: &RowId,
    ) -> Result<(), RepoError> {
        let key: Value = id.clone().into();
        let found = self
            .every_join_row(parent)?
            .filter(primary_column::<J>().eq(key))
            .filter(self.target_column.eq(Value::from(value)))
            .one(self.ctx.repo_conn().await?.db())
            .await?;
        if found.is_none() {
            return Err(left_the_association(self.repo, self.name));
        }
        Ok(())
    }

    // The `values` whose target exists, is not soft-deleted and matches the association's
    // condition, read from the target table itself without its Repo's scope or `before_find`, with
    // a shared lock like `current`.
    async fn alive_targets(&self, values: &[RowId]) -> Result<HashSet<RowId>, RepoError> {
        let mut keys: Vec<TK> = values.iter().filter_map(TK::from_row_id).collect();
        if keys.is_empty() {
            return Ok(HashSet::new());
        }
        keys.sort();
        keys.dedup();
        let spec = self.ctx.registry().spec_of::<T::Entity>();
        let mut select = <T::Entity as EntityTrait>::find().filter(self.target_binding.is_in(keys));
        if spec.lifecycle == Lifecycle::SoftDelete
            && let Some(active) = active_column::<T::Entity>(&spec)?
        {
            select = select.filter(active.eq(true));
        }
        if let Some(condition) = self.filter.condition(self.ctx).await? {
            select = select.filter(condition);
        }
        let conn = self.ctx.repo_conn().await?;
        if let Some(lock) = shared_lock(conn.db().get_database_backend()) {
            select = select.lock(lock);
        }
        Ok(select
            .all(conn.db())
            .await?
            .iter()
            .filter_map(|target| row_id_of(target, self.target_binding))
            .collect())
    }

    // The current pairs, if they are every pair of the parent. Otherwise `Forbidden`, without
    // telling which or how many are hidden.
    async fn whole_set(&self, parent: &RowId) -> Result<Vec<ModelOf<J>>, RepoError> {
        let all: HashSet<Key<J>> = self
            .all(parent)
            .await?
            .iter()
            .filter_map(row_key::<J>)
            .collect();
        let current = self.current(parent, None).await?;
        let visible: HashSet<Key<J>> = current.iter().filter_map(row_key::<J>).collect();
        if all != visible {
            return Err(RepoError::Forbidden);
        }
        Ok(current)
    }

    // Checks the targets of `ids` that have no pair in `linked` and returns them with their
    // index: one that is not `selectable` or does not match the association's condition is
    // `invalid_ref` under `name.index`. Repeated ids are skipped.
    async fn new_targets(
        &self,
        ids: &[RowId],
        values: Vec<Option<RowId>>,
        repeated: &[bool],
        linked: &mut HashSet<RowId>,
        errors: &mut FieldErrors,
    ) -> Result<Vec<(usize, RowId)>, RepoError> {
        let messages = self.ctx.registry().messages();
        // The condition applies also when `unchecked`, because it defines the association.
        let matched = match self.filter.condition(self.ctx).await? {
            Some(condition) => {
                let candidates: Vec<RowId> = values
                    .iter()
                    .flatten()
                    .filter(|value| !linked.contains(*value))
                    .cloned()
                    .collect();
                Some(
                    matching_by::<T, TK>(self.ctx, self.target_binding, &candidates, condition)
                        .await?,
                )
            }
            None => None,
        };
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
            let usable = match &value {
                None => false,
                Some(value) if !matched.as_ref().is_none_or(|m| m.contains(value)) => false,
                Some(_) => self.unchecked || selectable::<T>(self.ctx, id).await?,
            };
            match value {
                Some(value) if usable => {
                    linked.insert(value.clone());
                    adding.push((index, value));
                }
                _ => errors.add(
                    &format!("{}.{index}", self.name),
                    "invalid_ref",
                    &messages.text("invalid_ref", &[]),
                ),
            }
        }
        Ok(adding)
    }

    // Adds a join row with only the two key columns for each target, in order. Validation errors
    // of a row are collected under `name.index._joinData` and the other rows are still written;
    // other errors return at once.
    async fn add(
        &self,
        parent: &RowId,
        adding: Vec<(usize, RowId)>,
        changed: &mut bool,
    ) -> Result<(), RepoError> {
        let join = self.join();
        let mut errors = FieldErrors::default();
        for (index, value) in adding {
            let mut am = <<J::Entity as EntityTrait>::ActiveModel as ActiveModelTrait>::default();
            am.try_set(self.parent_column, Value::from(parent))?;
            am.try_set(self.target_column, Value::from(&value))?;
            match join.save_row_written(am, true).await {
                Ok(_) => *changed = true,
                Err(RepoError::Validation(e)) => {
                    errors.merge_prefixed(&format!("{}.{index}._joinData", self.name), e);
                }
                Err(e) => return Err(e),
            }
        }
        validation(errors)
    }
}

/// The many-to-many operations of one association on one parent row, from
/// `RepoHandle::belongs_to_many`. Each operation opens and finishes its own edit; see
/// `ManyToManyEdit` for what it does.
pub struct ManyToManyHandle<
    'c,
    R: GuardedRepo,
    J: GuardedRepo,
    T: GuardedRepo,
    K: RowKey,
    TK: RowKey,
> {
    handle: RepoHandle<'c, R>,
    association: ManyToManyOf<R, J, T, K, TK>,
    parent_id: Key<R>,
    expected: Option<DateTime<Utc>>,
}

impl<'c, R, E, J, T, K, TK> ManyToManyHandle<'c, R, J, T, K, TK>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
    J: GuardedRepo,
    T: GuardedRepo,
    K: RowKey,
    TK: RowKey,
{
    /// Makes each operation fail with `Conflict` if the parent's `modified` differs from
    /// `expected`, as `edit_relations` does.
    pub fn if_unmodified(mut self, expected: DateTime<Utc>) -> Self {
        self.expected = Some(expected);
        self
    }

    /// Runs `ManyToManyEdit::attach` in its own edit.
    ///
    /// A pair hidden by the join Repo's View scope or `before_find` is not a current pair, so its
    /// target gets a second pair. If join rows can be hidden, a unique index on the parent and
    /// target columns refuses that.
    pub async fn attach(&self, ids: Vec<Key<T>>) -> Result<(), RepoError> {
        let mut edit = self.open().await?;
        let result = edit.belongs_to_many(self.association).attach(ids).await;
        edit.conclude(result).await
    }

    /// Runs `ManyToManyEdit::detach` in its own edit.
    pub async fn detach(&self, ids: Vec<Key<T>>) -> Result<(), RepoError> {
        let mut edit = self.open().await?;
        let result = edit.belongs_to_many(self.association).detach(ids).await;
        edit.conclude(result).await
    }

    /// Runs `ManyToManyEdit::sync` in its own edit.
    pub async fn sync(&self, ids: Vec<Key<T>>) -> Result<(), RepoError> {
        let mut edit = self.open().await?;
        let result = edit.belongs_to_many(self.association).sync(ids).await;
        edit.conclude(result).await
    }

    /// Runs `ManyToManyEdit::reorder` in its own edit.
    pub async fn reorder(&self, targets: Vec<Key<T>>) -> Result<(), RepoError> {
        let mut edit = self.open().await?;
        let result = edit
            .belongs_to_many(self.association)
            .reorder(targets)
            .await;
        edit.conclude(result).await
    }

    /// Runs `ManyToManyEdit::update_join` in its own edit.
    pub async fn update_join(
        &self,
        target: Key<T>,
        changes: <J::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<J>, RepoError> {
        let mut edit = self.open().await?;
        let result = edit
            .belongs_to_many(self.association)
            .update_join(target, changes)
            .await;
        edit.conclude(result).await
    }

    async fn open(&self) -> Result<RelationEdit<R>, RepoError> {
        self.handle
            .edit_relations(self.parent_id.clone(), self.expected)
            .await
    }
}

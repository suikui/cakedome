//! The operations on the pairs of one parent row, and the writes of the join rows through the join
//! Dome.

use std::collections::HashSet;
use std::marker::PhantomData;

use sea_orm::{ActiveModelTrait, ActiveValue, IdenStatic, ModelTrait, Value};

use super::targets::NewPair;
use crate::association::reference::foreign_key_values;
use crate::association::{BelongsToOf, ManyToManyOf, ReferenceCheck, reference_check};
use crate::context::Context;
use crate::dome::Dome;
use crate::key::{Key, RowId, RowKey};
use crate::repo::relations::parent::ParentKey;
use crate::repo::relations::{rows_of_parent, writable};
use crate::repo::{KnownRefs, Repo, RepoError, UpdateOptions};
use crate::row::{ActiveModelOf, ColumnOf, ModelOf, check_key, primary_column, row_key};

// The registered declaration of a many-to-many, with the parent's value of its binding column.
pub(super) struct Links<'a, J: Dome, T: Dome, TK: RowKey> {
    pub(super) ctx: &'a Context,
    pub(super) parent: ParentKey<'a>,
    pub(super) parent_column: ColumnOf<J>,
    pub(super) target_column: ColumnOf<J>,
    pub(super) target_binding_key: Option<ColumnOf<T>>,
    // The column of `target_binding_key`, or the primary key.
    pub(super) target_binding: ColumnOf<T>,
    // The belongsTo of the join row to the parent and to the target, if it is the same declaration
    // from the other side.
    parent_ref: Option<&'a dyn ReferenceCheck>,
    target_ref: Option<&'a dyn ReferenceCheck>,
    _key: PhantomData<fn() -> TK>,
}

impl<'a, J: Dome, T: Dome, TK: RowKey> Links<'a, J, T, TK> {
    pub(super) async fn open<D: Dome, K: RowKey>(
        ctx: &'a Context,
        association: ManyToManyOf<D, J, T, K, TK>,
        parent: &ModelOf<D>,
    ) -> Result<Self, RepoError> {
        let name = association.name();
        let registered = writable::<D, ManyToManyOf<D, J, T, K, TK>>(ctx, name).await?;
        let binding = registered.binding_column();
        let parent_column = registered.foreign_key();
        let target_column = registered.target_foreign_key();
        let target_binding = registered.target_binding_column();
        Ok(Self {
            ctx,
            parent: ParentKey::of::<D>(ctx, name, parent, binding),
            parent_column,
            target_column,
            target_binding_key: registered.target_binding_key,
            target_binding,
            parent_ref: reference_to::<J, D, K>(ctx, parent_column, binding),
            target_ref: reference_to::<J, T, TK>(ctx, target_column, target_binding),
            _key: PhantomData,
        })
    }

    pub(super) fn join(&self) -> Repo<'a, J> {
        self.ctx.repo::<J>()
    }

    pub(super) async fn attach<K: RowKey>(&self, ids: Vec<K>) -> Result<(), RepoError> {
        if ids.is_empty() {
            return Ok(());
        }
        let parent = self.parent.require()?;
        let (ids, mut errors) = self.distinct(ids);
        let targets = self.targets(ids).await?;
        let current = self.pairs(&parent, None).await?;
        let adding = self.new_targets(targets, &current, &mut errors).await?;
        errors.into_result()?;
        self.add(&parent, adding).await
    }

    pub(super) async fn detach<K: RowKey>(&self, ids: Vec<K>) -> Result<(), RepoError> {
        if ids.is_empty() {
            return Ok(());
        }
        let parent = self.parent.require()?;
        let (ids, errors) = self.distinct(ids);
        errors.into_result()?;
        // Two targets can have the same `binding_key` value.
        let mut seen = HashSet::new();
        let values: Vec<RowId> = self
            .targets(ids)
            .await?
            .into_iter()
            .filter_map(|target| target.value)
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
    pub(super) async fn detach_all(&self) -> Result<(), RepoError> {
        let Some(parent) = self.parent.value.as_ref() else {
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

    pub(super) async fn sync<K: RowKey>(&self, ids: Vec<K>) -> Result<(), RepoError> {
        if ids.is_empty() && self.parent.value.is_none() {
            return Ok(());
        }
        let parent = self.parent.require()?;
        let current = self.whole_set(&parent).await?;
        let (ids, mut errors) = self.distinct(ids);
        let targets = self.targets(ids).await?;
        let wanted: HashSet<RowId> = targets
            .iter()
            .filter_map(|target| target.value.clone())
            .collect();
        let adding = self.new_targets(targets, &current, &mut errors).await?;
        errors.into_result()?;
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

    pub(super) async fn update_join<K: RowKey>(
        &self,
        target: K,
        mut changes: ActiveModelOf<J>,
    ) -> Result<ModelOf<J>, RepoError> {
        self.check_changes(&changes)?;
        let parent = self.parent.value.as_ref().ok_or(RepoError::NotFound)?;
        let ids = [target.into_row_id()];
        let value = foreign_key_values::<T>(self.ctx, self.target_binding_key, &ids)
            .await?
            .pop()
            .flatten()
            .ok_or(RepoError::NotFound)?;
        let now = self
            .current(parent, Some(std::slice::from_ref(&value)))
            .await?
            .into_iter()
            .min_by_key(row_key::<J>)
            .ok_or(RepoError::NotFound)?;
        let pk = primary_column::<J>();
        let key: Value = now.get(pk);
        check_key::<J>(&changes, &key)?;
        changes.try_set(pk, key)?;
        self.join()
            .update_row(changes, UpdateOptions::skip_unchanged())
            .await
    }

    fn check_changes(&self, am: &ActiveModelOf<J>) -> Result<(), RepoError> {
        for column in [self.parent_column, self.target_column] {
            if matches!(am.get(column), ActiveValue::Set(_)) {
                return Err(RepoError::ManagedColumn(column.as_str().to_string()));
            }
        }
        Ok(())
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
            .remove_member(id, &member, || self.parent.left())
            .await
    }

    // The references of the join rows to `adding` that their saves need not check: the parent,
    // checked here once, and the targets. `new_targets` checked those by their primary key, so a
    // value of another column, read before that, may have changed since.
    async fn checked_refs(
        &self,
        parent: &RowId,
        adding: &[NewPair],
    ) -> Result<KnownRefs, RepoError> {
        let mut checked = KnownRefs::new();
        if let Some(check) = self.parent_ref
            && check.check_exists(self.ctx, parent).await?
        {
            checked.insert((check.name(), parent.clone()));
        }
        if let Some(check) = self.target_ref
            && self.target_binding.as_str() == primary_column::<T>().as_str()
        {
            let targets = adding.iter().map(|pair| pair.value.clone());
            checked.extend(targets.map(|value| (check.name(), value)));
        }
        Ok(checked)
    }

    // Adds a join row with only the two key columns for each target, in order. Validation errors
    // of a row are collected with its index and column, and the other rows are still written;
    // other errors return at once.
    async fn add(&self, parent: &RowId, adding: Vec<NewPair>) -> Result<(), RepoError> {
        if adding.is_empty() {
            return Ok(());
        }
        let checked = self.checked_refs(parent, &adding).await?;
        let join = self.join();
        let mut errors = self.input_errors();
        for NewPair { index, value } in adding {
            let mut am = <ActiveModelOf<J> as ActiveModelTrait>::default();
            am.try_set(self.parent_column, Value::from(parent))?;
            am.try_set(self.target_column, Value::from(&value))?;
            match join.insert_row(am, &checked).await {
                Ok(_) => {}
                Err(RepoError::Validation(e)) => errors.add_row(index, e),
                Err(e) => return Err(e),
            }
        }
        errors.into_result()
    }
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

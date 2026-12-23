//! Reads the join rows of the parent: the current pairs, seen through both Domes, and those of the
//! table itself.

use std::collections::HashSet;

use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, Value};

use super::links::Links;
use crate::dome::Dome;
use crate::key::{Key, RowId, RowKey};
use crate::meta::not_deleted;
use crate::repo::relations::rows_of_parent;
use crate::repo::{RepoError, all_shared};
use crate::row::{IN_LIST_MAX, ModelOf, row_id_of, row_key};

impl<J: Dome, T: Dome, TK: RowKey> Links<'_, J, T, TK> {
    pub(super) fn target_of(&self, pair: &ModelOf<J>) -> Option<RowId> {
        row_id_of(pair, self.target_column)
    }

    // The primary keys of the pairs of the target `value`, in ascending order.
    pub(super) fn keys_of(&self, pairs: &[ModelOf<J>], value: &RowId) -> Vec<Key<J>> {
        let mut keys: Vec<Key<J>> = pairs
            .iter()
            .filter(|pair| self.target_of(pair).as_ref() == Some(value))
            .filter_map(row_key::<J>)
            .collect();
        keys.sort();
        keys
    }

    // The join rows of the parent within the join Dome's `row_access(View)` and `before_find`.
    // `only` narrows them to the given target values and locks them, as they are about to be
    // written. The whole list is not locked, for the reason given at `Children::current`.
    pub(super) async fn pairs(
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
    pub(super) async fn current(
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

    // The current pairs, if every pair of the parent is one. Otherwise `Forbidden`, without telling
    // which or how many are hidden. A pair committed between the two reads is only among the
    // current ones, and is not a hidden one.
    pub(super) async fn whole_set(&self, parent: &RowId) -> Result<Vec<ModelOf<J>>, RepoError> {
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
}

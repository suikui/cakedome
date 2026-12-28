//! Reads the join rows of the parent: the current pairs, seen through both Domes, and those of the
//! table itself.

use std::collections::HashSet;

use sea_orm::ColumnTrait;

use super::links::Links;
use crate::dome::Dome;
use crate::key::{ColumnKey, Key, RowId};
use crate::repo::RepoError;
use crate::repo::relations::{require_all_seen, rows_of_parent, table_rows};
use crate::row::{IN_LIST_MAX, ModelOf, row_id_of, row_key};

impl<J: Dome, T: Dome, TK: ColumnKey> Links<'_, J, T, TK> {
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
    // `only` narrows them to the given target values.
    pub(super) async fn pairs(
        &self,
        parent: &RowId,
        only: Option<&[RowId]>,
    ) -> Result<Vec<ModelOf<J>>, RepoError> {
        let find = || {
            self.join()
                .find()
                .for_association()
                .filter(self.parent_column.eq(parent.column_value()))
        };
        let Some(values) = only else {
            return find().models().await;
        };
        let mut pairs = Vec::new();
        for values in values.chunks(IN_LIST_MAX) {
            let among = self
                .target_column
                .is_in(values.iter().map(RowId::column_value));
            pairs.extend(find().filter(among).models().await?);
        }
        Ok(pairs)
    }

    // The pairs whose target is within the target Dome's `row_access(View)` and `before_find`.
    pub(super) async fn current(
        &self,
        parent: &RowId,
        only: Option<&[RowId]>,
    ) -> Result<Vec<ModelOf<J>>, RepoError> {
        let pairs = self.pairs(parent, only).await?;
        let targets = pairs.iter().filter_map(|pair| self.target_of(pair));
        let visible = self.visible_targets(&targets.collect()).await?;
        Ok(pairs
            .into_iter()
            .filter(|pair| self.target_of(pair).is_some_and(|v| visible.contains(&v)))
            .collect())
    }

    // The `values` whose target is within the target Dome's `row_access(View)` and `before_find`.
    pub(super) async fn visible_targets(
        &self,
        values: &HashSet<RowId>,
    ) -> Result<HashSet<RowId>, RepoError> {
        let mut targets: Vec<TK> = values.iter().filter_map(TK::from_row_id).collect();
        targets.sort();
        let mut visible = HashSet::new();
        for targets in targets.chunks(IN_LIST_MAX) {
            let rows = self
                .ctx
                .repo::<T>()
                .find()
                .for_association()
                .filter(self.target_binding.is_in(targets.iter().cloned()))
                .models()
                .await?;
            visible.extend(
                rows.iter()
                    .filter_map(|target| row_id_of(target, self.target_binding)),
            );
        }
        Ok(visible)
    }

    // The current pairs, if every pair of the parent is one.
    pub(super) async fn whole_set(&self, parent: &RowId) -> Result<Vec<ModelOf<J>>, RepoError> {
        let all: HashSet<Key<J>> = self
            .all(parent)
            .await?
            .iter()
            .filter_map(row_key::<J>)
            .collect();
        let current = self.current(parent, None).await?;
        let visible: HashSet<Key<J>> = current.iter().filter_map(row_key::<J>).collect();
        require_all_seen(&all, |id| visible.contains(id))?;
        Ok(current)
    }

    // Every pair of the parent, read from the join table itself so that neither Dome's `row_access`
    // nor `before_find` leaves one out, with a target that exists and is not soft-deleted.
    async fn all(&self, parent: &RowId) -> Result<Vec<ModelOf<J>>, RepoError> {
        let pairs = rows_of_parent::<J>(self.ctx, self.parent_column, parent)?
            .all(&self.ctx.repo_conn()?)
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
    // without its Dome's `row_access` or `before_find`.
    async fn alive_targets(&self, values: &[RowId]) -> Result<HashSet<RowId>, RepoError> {
        let mut keys: Vec<TK> = values.iter().filter_map(TK::from_row_id).collect();
        keys.sort();
        keys.dedup();
        let mut alive = HashSet::new();
        for keys in keys.chunks(IN_LIST_MAX) {
            let among = self.target_binding.is_in(keys.iter().cloned());
            let rows = table_rows::<T>(self.ctx, among)?
                .all(&self.ctx.repo_conn()?)
                .await?;
            alive.extend(
                rows.iter()
                    .filter_map(|target| row_id_of(target, self.target_binding)),
            );
        }
        Ok(alive)
    }
}

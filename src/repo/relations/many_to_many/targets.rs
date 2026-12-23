//! Checks the ids given to `attach`, `detach` and `sync` before anything is written, and collects
//! the errors of each.

use std::collections::HashSet;

use serde_json::Map;

use super::links::Links;
use crate::association::reference::{foreign_key_values, selectable_among};
use crate::dome::Dome;
use crate::key::{RowId, RowKey};
use crate::marshal::{FieldError, FieldErrors};
use crate::messages::Messages;
use crate::repo::{IndexedFieldError, RepoError};
use crate::row::ModelOf;

// One of the ids given, and its position in them.
pub(super) struct Target {
    index: usize,
    id: RowId,
    // The value for the join table's target column; `None` if the target is missing or its
    // `binding_key` column is NULL.
    pub(super) value: Option<RowId>,
}

// A pair to add, for the id at `index`.
pub(super) struct NewPair {
    pub(super) index: usize,
    pub(super) value: RowId,
}

impl<'a, J: Dome, T: Dome, TK: RowKey> Links<'a, J, T, TK> {
    pub(super) fn input_errors(&self) -> InputErrors<'a> {
        InputErrors {
            messages: self.ctx.registry().messages(),
            association: self.parent.name,
            errors: Vec::new(),
        }
    }

    // The ids with their positions, without those seen before, which are `duplicate`.
    pub(super) fn distinct<K: RowKey>(
        &self,
        ids: Vec<K>,
    ) -> (Vec<(usize, RowId)>, InputErrors<'a>) {
        let mut errors = self.input_errors();
        let mut seen = HashSet::new();
        let mut kept = Vec::new();
        for (index, id) in ids.into_iter().map(RowKey::into_row_id).enumerate() {
            if seen.insert(id.clone()) {
                kept.push((index, id));
            } else {
                errors.add(index, "duplicate");
            }
        }
        (kept, errors)
    }

    pub(super) async fn targets(&self, ids: Vec<(usize, RowId)>) -> Result<Vec<Target>, RepoError> {
        let (indexes, ids): (Vec<usize>, Vec<RowId>) = ids.into_iter().unzip();
        let values = foreign_key_values::<T>(self.ctx, self.target_binding_key, &ids).await?;
        Ok(indexes
            .into_iter()
            .zip(ids)
            .zip(values)
            .map(|((index, id), value)| Target { index, id, value })
            .collect())
    }

    // Checks the `targets` that have no pair in `current` and returns the pairs to add: one that
    // is not `selectable` is `invalid_ref`.
    pub(super) async fn new_targets(
        &self,
        targets: Vec<Target>,
        current: &[ModelOf<J>],
        errors: &mut InputErrors<'_>,
    ) -> Result<Vec<NewPair>, RepoError> {
        let mut linked: HashSet<RowId> = current
            .iter()
            .filter_map(|pair| self.target_of(pair))
            .collect();
        let candidates: Vec<RowId> = targets
            .iter()
            .filter(|target| {
                target
                    .value
                    .as_ref()
                    .is_some_and(|value| !linked.contains(value))
            })
            .map(|target| target.id.clone())
            .collect();
        let selectable = selectable_among::<T>(self.ctx, &candidates).await?;
        let mut adding = Vec::new();
        for Target { index, id, value } in targets {
            match value {
                Some(value) if linked.contains(&value) => {}
                Some(value) if selectable.contains(&id) => {
                    // A later target can have the same `binding_key` value.
                    linked.insert(value.clone());
                    adding.push(NewPair { index, value });
                }
                _ => errors.add(index, "invalid_ref"),
            }
        }
        Ok(adding)
    }
}

// The errors of the ids given, for an `IndexedValidation` under the association name.
pub(super) struct InputErrors<'a> {
    messages: &'a Messages,
    association: &'static str,
    errors: Vec<IndexedFieldError>,
}

impl InputErrors<'_> {
    // An error of the id itself.
    fn add(&mut self, index: usize, code: &'static str) {
        self.errors.push(IndexedFieldError {
            index,
            field: None,
            error: FieldError {
                code,
                params: Map::new(),
                message: self.messages.text(code, &[]),
            },
        });
    }

    // The validation errors of the join row added for the id.
    pub(super) fn add_row(&mut self, index: usize, errors: FieldErrors) {
        self.errors
            .extend(errors.0.into_iter().flat_map(|(field, list)| {
                list.into_iter().map(move |error| IndexedFieldError {
                    index,
                    field: Some(field.clone()),
                    error,
                })
            }));
    }

    // Puts the errors in the order of the ids.
    pub(super) fn into_result(mut self) -> Result<(), RepoError> {
        if self.errors.is_empty() {
            return Ok(());
        }
        self.errors.sort_by_key(|e| e.index);
        Err(RepoError::IndexedValidation {
            association: self.association,
            errors: self.errors,
        })
    }
}

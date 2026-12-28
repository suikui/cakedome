//! Looks up the inputs of the operations that take several, and decides before anything is written
//! what to do for each, collecting their errors.

use std::collections::{HashMap, HashSet};

use serde_json::Map;

use super::links::Links;
use crate::association::reference::{foreign_key_values, selectable_among};
use crate::dome::Dome;
use crate::key::{ColumnKey, Key, RowId, RowKey};
use crate::marshal::{FieldError, FieldErrors};
use crate::messages::Messages;
use crate::repo::{Checked, IndexedFieldError, RepoError};
use crate::row::{ModelOf, row_key};

// One of the inputs: the id of a target, and its position in them.
pub(super) struct Input<J: Dome> {
    pub(super) index: usize,
    pub(super) id: RowId,
    // The values for the join row; `None` in an operation that takes only ids.
    pub(super) given: Option<Checked<J>>,
}

pub(super) struct Target<J: Dome> {
    input: Input<J>,
    // The value for the join table's target column; `None` if its `binding_key` column is NULL or
    // read from a target that is missing or that the caller does not see.
    pub(super) value: Option<RowId>,
}

impl<J: Dome> Target<J> {
    // Whether a pair that exists has a column to change.
    pub(super) fn has_changes(&self) -> bool {
        self.input.given.as_ref().is_some_and(Checked::has_changes)
    }
}

// What to do for one input.
pub(super) enum Write<J: Dome> {
    // Adds a pair with this value in the target column.
    Add(RowId, Option<Checked<J>>),
    // Changes the pair of this key and this value in the target column.
    Update(Key<J>, RowId, Checked<J>),
}

// Each id once, with its first position.
pub(super) fn distinct<J: Dome, K: RowKey>(ids: Vec<K>) -> Vec<Input<J>> {
    let mut seen = HashSet::new();
    ids.into_iter()
        .map(RowKey::into_row_id)
        .enumerate()
        .filter(|(_, id)| seen.insert(id.clone()))
        .map(|(index, id)| Input {
            index,
            id,
            given: None,
        })
        .collect()
}

impl<'a, J: Dome, T: Dome, TK: ColumnKey> Links<'a, J, T, TK> {
    pub(super) fn input_errors(&self) -> InputErrors<'a> {
        InputErrors {
            messages: self.ctx.registry().messages(),
            association: self.parent.name,
            errors: Vec::new(),
        }
    }

    // Looks up the targets, and checks the two keys given for their join rows.
    pub(super) async fn targets(
        &self,
        parent: &RowId,
        inputs: Vec<Input<J>>,
    ) -> Result<Vec<Target<J>>, RepoError> {
        let ids: Vec<RowId> = inputs.iter().map(|input| input.id.clone()).collect();
        let values = foreign_key_values::<T>(self.ctx, self.target_binding_key, &ids).await?;
        let mut targets = Vec::with_capacity(inputs.len());
        for (mut input, value) in inputs.into_iter().zip(values) {
            if let Some(given) = &mut input.given {
                given.agree(self.parent_column, &parent.column_value())?;
                if let Some(value) = &value {
                    given.agree(self.target_column, &value.column_value())?;
                }
            }
            targets.push(Target { input, value });
        }
        Ok(targets)
    }

    // Decides from the pairs `linked` what to write for each of the `targets`, in order. `hidden` are
    // the targets to change that the caller does not see.
    pub(super) async fn decide(
        &self,
        targets: Vec<Target<J>>,
        linked: &[ModelOf<J>],
        hidden: &HashSet<RowId>,
    ) -> Result<Vec<(usize, Write<J>)>, RepoError> {
        let linked = self.first_rows(linked);
        let candidates: Vec<RowId> = targets
            .iter()
            .filter(|target| {
                target
                    .value
                    .as_ref()
                    .is_some_and(|value| !linked.contains_key(value))
            })
            .map(|target| target.input.id.clone())
            .collect();
        let selectable = selectable_among::<T>(self.ctx, &candidates).await?;
        let mut errors = self.input_errors();
        let mut writes = Vec::new();
        let (mut ids, mut values) = (HashSet::new(), HashSet::new());
        let mut added = HashSet::new();
        for Target { input, value } in targets {
            let Input { index, id, given } = input;
            // Two targets can have the same `binding_key` value.
            let repeated = !ids.insert(id.clone())
                || value.as_ref().is_some_and(|v| !values.insert(v.clone()));
            if repeated && given.is_some() {
                errors.add(index, "duplicate");
                continue;
            }
            let Some(value) = value else {
                errors.add(index, "invalid_ref");
                continue;
            };
            if let Some(row) = linked.get(&value) {
                let Some(changes) = given else { continue };
                if hidden.contains(&value) {
                    errors.add(index, "invalid_ref");
                    continue;
                }
                changes.check_key(row)?;
                if changes.has_changes() {
                    writes.push((index, Write::Update(row.clone(), value, changes)));
                }
            } else if added.contains(&value) {
                // Without values, the pair counts once.
            } else if selectable.contains(&id) {
                added.insert(value.clone());
                writes.push((index, Write::Add(value, given)));
            } else {
                errors.add(index, "invalid_ref");
            }
        }
        errors.into_result()?;
        Ok(writes)
    }

    // The pair of each target; of several, the one with the lowest primary key.
    fn first_rows(&self, pairs: &[ModelOf<J>]) -> HashMap<RowId, Key<J>> {
        let mut rows: Vec<(Key<J>, RowId)> = pairs
            .iter()
            .filter_map(|pair| Some((row_key::<J>(pair)?, self.target_of(pair)?)))
            .collect();
        rows.sort();
        let mut first = HashMap::new();
        for (id, value) in rows {
            first.entry(value).or_insert(id);
        }
        first
    }
}

// The errors of the inputs, for an `IndexedValidation` under the association name.
pub(super) struct InputErrors<'a> {
    messages: &'a Messages,
    association: &'static str,
    errors: Vec<IndexedFieldError>,
}

impl InputErrors<'_> {
    // An error of the input itself.
    fn add(&mut self, index: usize, code: &'static str) {
        self.errors.push(IndexedFieldError {
            index,
            field: None,
            error: FieldError {
                code,
                params: Map::new(),
                message: self.messages.text(code),
            },
        });
    }

    // The validation errors of the join row written for the input.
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

    // The errors of an association operation in a hook of the join row written for the input. Their
    // positions are those of its own inputs.
    pub(super) fn add_nested(&mut self, index: usize, errors: Vec<IndexedFieldError>) {
        let errors = errors.into_iter().map(|e| IndexedFieldError { index, ..e });
        self.errors.extend(errors);
    }

    pub(super) fn into_result(self) -> Result<(), RepoError> {
        if self.errors.is_empty() {
            return Ok(());
        }
        Err(self.into_error())
    }

    pub(super) fn into_error(self) -> RepoError {
        RepoError::IndexedValidation {
            association: self.association,
            errors: self.errors,
        }
    }
}

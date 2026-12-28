//! The checks before a save: `Dome::validate`, belongsTo references and uniqueness. A restore
//! checks only the last. The foreign keys that the DB chooses are checked after the write, by every
//! operation that updates or inserts a row.

use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, Condition, IdenStatic, ModelTrait, QueryFilter,
    Value,
};

use super::save::{KnownRefs, write_mode};
use super::setup::{Setup, is_written};
use super::{Repo, key_of};
use crate::dome::{Dome, DomeEntity};
use crate::marshal::FieldErrors;
use crate::meta::column_named;
use crate::repo::RepoError;
use crate::row::{has_key, primary_columns, row_id_of_value, same_column};
use crate::validate::ValidationInput;

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    async fn check_references(
        &self,
        before: Option<&E::Model>,
        am: &E::ActiveModel,
        known: &KnownRefs,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        let written = |column| {
            let value = am.get(column);
            if !is_written(&value, write_mode(before)) {
                return None;
            }
            value.into_value()
        };
        self.check_reference_values(before, written, known, errors)
            .await
    }

    // The references of the saved `row` in the columns `left_out` of the save, which have the values
    // that the DB chose: a `DEFAULT` in an insert, a computed column in both.
    pub(super) async fn check_filled_references(
        &self,
        before: Option<&E::Model>,
        row: &E::Model,
        left_out: &[E::Column],
        known: &KnownRefs,
    ) -> Result<(), RepoError> {
        let filled = |column| {
            let is_filled = left_out.iter().any(|&c| same_column(c, column));
            is_filled.then(|| row.get(column))
        };
        let mut errors = FieldErrors::default();
        self.check_reference_values(before, filled, known, &mut errors)
            .await?;
        errors.into_result()
    }

    // `value_of` is the value to check of a foreign key, if any. NULL refers to no row, and on an
    // update only a value that changes from `before` is checked.
    async fn check_reference_values(
        &self,
        before: Option<&E::Model>,
        value_of: impl Fn(E::Column) -> Option<Value>,
        known: &KnownRefs,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        let registry = self.ctx.registry();
        for check in registry.registered_meta::<D>()?.checked_references() {
            let foreign_key = check.foreign_key();
            let Some(column) = column_named::<E>(foreign_key) else {
                continue;
            };
            let changed = |value: &Value| before.is_none_or(|before| before.get(column) != *value);
            let value = value_of(column).filter(changed);
            let Some(id) = value.and_then(row_id_of_value) else {
                continue;
            };
            let reference = (check.name(), id);
            if !known.contains(&reference) && !check.check_exists(self.ctx, &reference.1).await? {
                errors.add_code(registry.messages(), column.json_key(), "invalid_ref");
            }
        }
        Ok(())
    }

    // The condition a row that breaks each unique group would meet, with the JSON key of the column
    // that gets the error. `am` must already have the times the write sets, as they are compared
    // too. Groups with a NULL, and those that do not change from `before`, are left out. A
    // soft-deleted row does not break a group, except one with the whole primary key, which it still
    // occupies. The soft delete flag is left out of a group's values: the saved or restored row is
    // not deleted.
    fn unique_conditions(
        setup: &Setup<E>,
        before: Option<&E::Model>,
        am: &E::ActiveModel,
    ) -> Vec<(&'static str, Condition)> {
        let flag = setup.soft_delete_flag.as_ref();
        let flag = flag.map(|flag| flag.column.as_str());
        let mut conditions = Vec::new();
        for set in &setup.uniques {
            let mut values = Vec::new();
            let mut changed = before.is_none();
            for &column in set.iter().filter(|c| Some(c.as_str()) != flag) {
                let current = before.map(|b| b.get(column));
                let value = match am.get(column) {
                    ActiveValue::Set(v) => {
                        if current.as_ref() != Some(&v) {
                            changed = true;
                        }
                        Some(v)
                    }
                    // An update does not write it, so the row keeps its current value.
                    ActiveValue::Unchanged(v) => current.or(Some(v)),
                    ActiveValue::NotSet => current,
                };
                values.push((column, value));
            }
            if !changed {
                continue;
            }
            let mut condition = Condition::all();
            let mut known = true;
            for (column, value) in values {
                match value {
                    Some(v) if v.as_null() != v => condition = condition.add(column.eq(v)),
                    _ => known = false,
                }
            }
            if !known {
                continue;
            }
            if let Some(flag) = &setup.soft_delete_flag
                && !primary_columns::<D>().all(|pk| set.iter().any(|&c| same_column(c, pk)))
            {
                condition = condition.add(flag.is_active());
            }
            conditions.push((set[0].json_key(), condition));
        }
        conditions
    }

    // Reads without the permission methods, as a unique index covers the rows the caller may not see.
    pub(super) async fn check_unique(
        &self,
        setup: &Setup<E>,
        before: Option<&E::Model>,
        am: &E::ActiveModel,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        // A deleted row did not count, so a restore checks also the groups that do not change.
        let counted = before.filter(|before| {
            setup
                .soft_delete_flag
                .as_ref()
                .is_none_or(|flag| before.get(flag.column) == flag.active_value())
        });
        let other_row = match before {
            Some(before) => Some(has_key::<D>(key_of::<D>(before)?).not()),
            None => None,
        };
        for (key, condition) in Self::unique_conditions(setup, counted, am) {
            let select = E::find().filter(condition.add_option(other_row.clone()));
            if select.one(&self.ctx.repo_conn()?).await?.is_some() {
                errors.add_code(self.ctx.registry().messages(), key, "unique");
            }
        }
        Ok(())
    }

    // `Dome::validate` and the references. The caller adds the errors of `check_unique`.
    pub(super) async fn validate(
        &self,
        dome: &D,
        before: Option<&E::Model>,
        am: &E::ActiveModel,
        known: &KnownRefs,
    ) -> Result<FieldErrors, RepoError> {
        let mut errors = FieldErrors::default();
        dome.validate(
            &ValidationInput {
                ctx: self.ctx,
                mode: write_mode(before),
                before,
                after: am,
            },
            &mut errors,
        )
        .await?;
        self.check_references(before, am, known, &mut errors)
            .await?;
        Ok(errors)
    }
}

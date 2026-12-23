//! The checks before a save: `Dome::validate`, belongsTo references, string keys and uniqueness.

use std::collections::HashSet;

use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, Condition, IdenStatic, ModelTrait, QueryFilter,
    Value,
};

use super::Repo;
use super::save::{KnownRefs, is_written, write_mode};
use crate::association::reference_check;
use crate::dome::{Dome, DomeEntity};
use crate::field_kind::too_long;
use crate::marshal::{FieldErrors, WriteMode};
use crate::meta::column_named;
use crate::repo::RepoError;
use crate::row::{primary_column, row_id_of_value};
use crate::validate::ValidationInput;

pub(super) enum KeyCheck {
    Lookup,
    Write(WriteMode),
}

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    // Check the lookup key before reading an update target. On writes, check only the
    // values SeaORM will send. Some databases silently truncate excess trailing spaces.
    fn string_key_errors(&self, am: &E::ActiveModel, check: KeyCheck) -> FieldErrors {
        let registry = self.ctx.registry();
        let mut errors = FieldErrors::default();
        for (name, max_length) in registry.string_keys().columns_of::<E>() {
            let Some(column) = column_named::<E>(name) else {
                continue;
            };
            let value = am.get(column);
            let needed = match check {
                KeyCheck::Lookup => name == primary_column::<D>().as_str(),
                KeyCheck::Write(mode) => is_written(&value, mode),
            };
            if needed && let Some(Value::String(Some(key))) = value.into_value() {
                if key.is_empty() {
                    errors.add_code(registry.messages(), name, "required");
                } else if let Some((code, message, params)) =
                    too_long(&key, max_length, registry.messages())
                {
                    errors.add_with_params(name, code, &message, params);
                }
            }
        }
        errors
    }

    pub(super) fn check_string_keys(
        &self,
        am: &E::ActiveModel,
        check: KeyCheck,
    ) -> Result<(), RepoError> {
        self.string_key_errors(am, check).into_result()
    }

    // A key supplied by new_key was not part of the validation.
    pub(super) async fn check_new_primary_key(&self, am: &E::ActiveModel) -> Result<(), RepoError> {
        let mut errors = FieldErrors::default();
        let conditions = Self::unique_conditions(&[vec![primary_column::<D>()]], None, am, &errors);
        self.check_unique(None, conditions, &mut errors).await?;
        errors.into_result()
    }

    // Only non-null values, and on update only values changed from the current row, are checked.
    async fn check_references(
        &self,
        before: Option<&E::Model>,
        am: &E::ActiveModel,
        known: &KnownRefs,
        invalid_keys: &FieldErrors,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        let registry = self.ctx.registry();
        // A foreign key column is checked once, through the first belongsTo registered on it.
        let mut seen = HashSet::new();
        for relation in registry.relations_of::<E>().unwrap_or_default() {
            let Some(check) = reference_check(relation.as_ref()) else {
                continue;
            };
            let foreign_key = check.foreign_key();
            if !seen.insert(foreign_key) || invalid_keys.0.contains_key(foreign_key) {
                continue;
            }
            let Some(column) = column_named::<E>(foreign_key) else {
                continue;
            };
            let value = am.get(column);
            if !is_written(&value, write_mode(before)) {
                continue;
            }
            let Some(value) = value.into_value() else {
                continue;
            };
            if before.is_some_and(|before| before.get(column) == value) {
                continue;
            }
            let Some(id) = row_id_of_value(value) else {
                continue;
            };
            let reference = (check.name(), id);
            if !known.contains(&reference) && !check.check_exists(self.ctx, &reference.1).await? {
                errors.add_code(registry.messages(), foreign_key, "invalid_ref");
            }
        }
        Ok(())
    }

    // The condition a row that breaks each unique group would meet, with the column that gets the
    // error. Groups with a NULL, and on update those that do not change, are left out.
    fn unique_conditions(
        uniques: &[Vec<E::Column>],
        before: Option<&E::Model>,
        am: &E::ActiveModel,
        invalid_keys: &FieldErrors,
    ) -> Vec<(&'static str, Condition)> {
        let mut conditions = Vec::new();
        for set in uniques {
            if set.iter().any(|c| invalid_keys.0.contains_key(c.as_str())) {
                continue;
            }
            let mut values = Vec::new();
            let mut changed = before.is_none();
            for &column in set {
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
            conditions.push((set[0].as_str(), condition));
        }
        conditions
    }

    // Reads without the permission methods or soft delete, because DB unique constraints cover
    // every row.
    async fn check_unique(
        &self,
        before: Option<&E::Model>,
        conditions: Vec<(&'static str, Condition)>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        let pk = primary_column::<D>();
        for (key, condition) in conditions {
            let mut select = E::find().filter(condition);
            if let Some(before) = before {
                select = select.filter(pk.ne(before.get(pk)));
            }
            if select.one(&self.ctx.repo_conn().await?).await?.is_some() {
                errors.add_code(self.ctx.registry().messages(), key, "unique");
            }
        }
        Ok(())
    }

    pub(super) async fn validate(
        &self,
        dome: &D,
        uniques: &[Vec<E::Column>],
        before: Option<&E::Model>,
        am: &E::ActiveModel,
        known: &KnownRefs,
    ) -> Result<(), RepoError> {
        let mode = write_mode(before);
        let invalid_keys = self.string_key_errors(am, KeyCheck::Write(mode));
        let mut errors = FieldErrors::default();
        dome.validate(
            &ValidationInput {
                ctx: self.ctx,
                mode,
                before,
                after: am,
            },
            &mut errors,
        );
        self.check_references(before, am, known, &invalid_keys, &mut errors)
            .await?;
        let conditions = Self::unique_conditions(uniques, before, am, &invalid_keys);
        errors.merge(invalid_keys);
        self.check_unique(before, conditions, &mut errors).await?;
        errors.into_result()
    }
}

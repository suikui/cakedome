//! The checks before a save: `validate`, belongsTo references and uniqueness.

use std::collections::HashSet;

use sea_orm::sea_query::sea_value_to_json_value;
use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, Condition, IdenStatic, ModelTrait, QueryFilter,
    Value,
};

use super::Repo;
use super::save::is_written;
use crate::association::{ReferenceCheck, primary_column, reference_check, row_id_of_value};
use crate::dome::{Dome, DomeEntity};
use crate::key::RowId;
use crate::marshal::{FieldErrors, WriteMode, too_long};
use crate::meta::column_named;
use crate::repo::{RepoError, typed_decl_of};
use crate::validate::ValidationInput;

pub(super) enum KeyCheck {
    Lookup,
    Write(WriteMode),
}

type BelongsToRef<'c> = (&'c dyn ReferenceCheck, RowId);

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
                KeyCheck::Write(mode) => is_written(&value, mode == WriteMode::Add),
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
        let checks = Self::set_checks(&[vec![primary_column::<D>()]], None, am, &errors);
        self.run_unique(None, checks, &mut errors).await?;
        errors.into_result()
    }

    // Only non-null values, and on update only values changed from the current row, are checked.
    fn pre_validate(
        &self,
        dome: &D,
        mode: WriteMode,
        before: Option<&E::Model>,
        after: &E::ActiveModel,
        invalid_keys: &FieldErrors,
    ) -> (FieldErrors, Vec<BelongsToRef<'c>>) {
        let registry = self.ctx.registry();
        let mut errors = FieldErrors::default();
        dome.validate(
            &ValidationInput {
                ctx: self.ctx,
                mode,
                before,
                after,
            },
            &mut errors,
        );
        let mut refs = Vec::new();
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
            let value = after.get(column);
            if !is_written(&value, before.is_none()) {
                continue;
            }
            let Some(value) = value.into_value() else {
                continue;
            };
            let id = if relation.binding_key().is_some() {
                // Read by the foreign key column's type, which need not match the target's primary
                // key.
                row_id_of_value(value.clone())
            } else {
                let Some(decl) = typed_decl_of::<D>(relation.as_ref()) else {
                    // Cannot be checked, so report `invalid_ref` as `finish_validate` does.
                    errors.add_code(registry.messages(), foreign_key, "invalid_ref");
                    continue;
                };
                decl.target_id_from_json(&sea_value_to_json_value(&value))
            };
            let Some(id) = id else {
                continue;
            };
            if let Some(before) = before
                && before.get(column) == value
            {
                continue;
            }
            refs.push((check, id));
        }
        (errors, refs)
    }

    async fn finish_validate(
        &self,
        errors: &mut FieldErrors,
        refs: Vec<BelongsToRef<'c>>,
    ) -> Result<(), RepoError> {
        for (check, id) in refs {
            let reference = (check.name(), id);
            let known = self.known_refs.as_ref();
            if known.is_some_and(|known| known.contains(&reference)) {
                continue;
            }
            if !check.check_exists(self.ctx, &reference.1).await? {
                let messages = self.ctx.registry().messages();
                errors.add_code(messages, check.foreign_key(), "invalid_ref");
            }
        }
        Ok(())
    }

    fn set_checks(
        sets: &[Vec<E::Column>],
        before: Option<&E::Model>,
        am: &E::ActiveModel,
        invalid_keys: &FieldErrors,
    ) -> Vec<(&'static str, Condition)> {
        let mut checks = Vec::new();
        for set in sets {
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
                    ActiveValue::Unchanged(v) => Some(v),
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
            checks.push((set[0].as_str(), condition));
        }
        checks
    }

    // Reads without the permission methods or soft delete, because DB unique constraints cover
    // every row.
    async fn run_unique(
        &self,
        before: Option<&E::Model>,
        checks: Vec<(&'static str, Condition)>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        let pk = primary_column::<D>();
        for (key, condition) in checks {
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

    pub(super) async fn run_rules(
        &self,
        dome: &D,
        uniques: &[Vec<E::Column>],
        mode: WriteMode,
        before: Option<&E::Model>,
        am: &E::ActiveModel,
    ) -> Result<(), RepoError> {
        let invalid_keys = self.string_key_errors(am, KeyCheck::Write(mode));
        let (mut errors, refs) = self.pre_validate(dome, mode, before, am, &invalid_keys);
        self.finish_validate(&mut errors, refs).await?;
        let checks = Self::set_checks(uniques, before, am, &invalid_keys);
        errors.merge(invalid_keys);
        self.run_unique(before, checks, &mut errors).await?;
        errors.into_result()
    }
}

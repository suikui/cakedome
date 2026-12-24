//! The checks before a save: `Dome::validate`, belongsTo references and uniqueness. A restore
//! checks only the last.

use std::collections::HashSet;

use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, Condition, IdenStatic, ModelTrait, QueryFilter,
    Value,
};

use super::Repo;
use super::save::{KnownRefs, write_mode};
use super::setup::{Setup, is_written};
use crate::dome::{Dome, DomeEntity};
use crate::marshal::FieldErrors;
use crate::meta::column_named;
use crate::repo::RepoError;
use crate::row::row_id_of_value;
use crate::validate::ValidationInput;

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    // Only non-null values, and on update only values changed from the current row, are checked.
    async fn check_references(
        &self,
        before: Option<&E::Model>,
        am: &E::ActiveModel,
        known: &KnownRefs,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        let registry = self.ctx.registry();
        // A foreign key column is checked once, through the first belongsTo registered on it.
        let mut seen = HashSet::new();
        for relation in registry.relations_of::<E>().unwrap_or_default() {
            let Some(check) = relation.reference_check() else {
                continue;
            };
            let foreign_key = check.foreign_key();
            if !seen.insert(foreign_key) {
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
    // error. `am` must already have the times the write sets, as they are compared too. Groups with
    // a NULL, and those that do not change from `before`, are left out. A soft-deleted row does not
    // break a group, except one with the primary key, which it still occupies. The soft delete flag
    // is left out of a group's values: the saved or restored row is not deleted.
    fn unique_conditions(
        setup: &Setup<E>,
        before: Option<&E::Model>,
        am: &E::ActiveModel,
    ) -> Vec<(&'static str, Condition)> {
        let flag = setup.soft_delete_column.map(|flag| flag.as_str());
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
            if let Some(flag) = setup.soft_delete_column
                && !set.iter().any(|c| c.as_str() == setup.pk.as_str())
            {
                condition = condition.add(flag.eq(true));
            }
            conditions.push((set[0].as_str(), condition));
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
                .soft_delete_column
                .is_none_or(|flag| before.get(flag) == Value::from(true))
        });
        let pk = setup.pk;
        for (key, condition) in Self::unique_conditions(setup, counted, am) {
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
        );
        self.check_references(before, am, known, &mut errors)
            .await?;
        Ok(errors)
    }
}

//! The checks before a save: `validate`, belongsTo references, uniqueness and duplicate warnings.

use std::sync::Arc;

use sea_orm::sea_query::sea_value_to_json_value;
use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, Condition, IdenStatic, ModelTrait, QueryFilter,
};

use super::RepoHandle;
use super::save::is_written;
use crate::association::{Association, primary_column, row_id_of_value};
use crate::key::RowId;
use crate::marshal::{FieldErrors, WriteMode};
use crate::messages::params;
use crate::meta::{Lifecycle, TableSpec, active_column, column_named};
use crate::repo::{GuardedRepo, RepoEntity, RepoError, typed_decl_of};
use crate::validate::{ValidationInput, Warning};

type BelongsToRef = (Arc<dyn Association>, RowId);

impl<'c, R, E> RepoHandle<'c, R>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
{
    // Only non-null values, and on update only values changed from the current row, are checked.
    fn pre_validate(
        &self,
        repo: &R,
        mode: WriteMode,
        before: Option<&E::Model>,
        after: &E::ActiveModel,
    ) -> (FieldErrors, Vec<BelongsToRef>) {
        let registry = self.ctx.registry();
        let mut errors = FieldErrors::default();
        repo.validate(
            &ValidationInput {
                identity: self.ctx.identity(),
                mode,
                before,
                after,
            },
            &mut errors,
        );
        let mut refs = Vec::new();
        for relation in registry.relations_of::<E>().unwrap_or_default() {
            let Some(foreign_key) = relation.owner_foreign_key() else {
                continue;
            };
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
                let Some(decl) = typed_decl_of::<R>(relation.as_ref()) else {
                    // Cannot be checked, so report `invalid_ref` as `finish_validate` does.
                    errors.add(
                        foreign_key,
                        "invalid_ref",
                        &registry.messages().text("invalid_ref", &[]),
                    );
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
            refs.push((relation.clone(), id));
        }
        (errors, refs)
    }

    async fn finish_validate(
        &self,
        errors: &mut FieldErrors,
        refs: Vec<BelongsToRef>,
    ) -> Result<(), RepoError> {
        // Unchecked (seeds, batches) leaves reference checks to the DB foreign keys.
        let refs = if self.unchecked { Vec::new() } else { refs };
        for (a, id) in refs {
            if !a.check_exists(self.ctx, &id).await?
                && let Some(column) = a.owner_foreign_key()
            {
                errors.add(
                    column,
                    "invalid_ref",
                    &self.ctx.registry().messages().text("invalid_ref", &[]),
                );
            }
        }
        Ok(())
    }

    // Reads without Policy, scope or soft delete, because DB unique constraints cover every row.
    // Runs also when `unchecked`.
    fn unique_checks(
        uniques: &[Vec<E::Column>],
        before: Option<&E::Model>,
        am: &E::ActiveModel,
    ) -> Vec<(&'static str, Condition)> {
        Self::set_checks(uniques, before, am)
    }

    fn set_checks(
        sets: &[Vec<E::Column>],
        before: Option<&E::Model>,
        am: &E::ActiveModel,
    ) -> Vec<(&'static str, Condition)> {
        let mut checks = Vec::new();
        for set in sets {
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

    async fn run_unique(
        &self,
        before: Option<&E::Model>,
        checks: Vec<(&'static str, Condition)>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        let pk = primary_column::<R>();
        for (key, condition) in checks {
            let mut select = E::find().filter(condition);
            if let Some(before) = before {
                select = select.filter(pk.ne(before.get(pk)));
            }
            if select.one(&self.ctx.conn()).await?.is_some() {
                errors.add(
                    key,
                    "unique",
                    &self.ctx.registry().messages().text("unique", &[]),
                );
            }
        }
        Ok(())
    }

    pub(super) async fn run_rules(
        &self,
        repo: &R,
        uniques: &[Vec<E::Column>],
        mode: WriteMode,
        before: Option<&E::Model>,
        am: &mut E::ActiveModel,
    ) -> Result<(), RepoError> {
        repo.before_rules(self.ctx, am, mode, before).await?;
        let (mut errors, refs) = self.pre_validate(repo, mode, before, am);
        self.finish_validate(&mut errors, refs).await?;
        let checks = Self::unique_checks(uniques, before, am);
        self.run_unique(before, checks, &mut errors).await?;
        repo.after_rules(self.ctx, am, mode, before, &mut errors)
            .await?;
        if errors.is_empty() {
            Ok(())
        } else {
            Err(RepoError::Validation(errors))
        }
    }

    // Duplicate Warnings ignore soft-deleted rows.
    pub(super) async fn check_warnings(
        &self,
        repo: &R,
        spec: &TableSpec,
        warn_duplicates: &[Vec<E::Column>],
        mode: WriteMode,
        before: Option<&E::Model>,
        am: &E::ActiveModel,
    ) -> Result<(), RepoError> {
        let Some(accepted) = &self.accepted_warnings else {
            return Ok(());
        };
        let pk = primary_column::<R>();
        let mut warnings = Vec::new();
        let active = active_column::<E>(spec)?.filter(|_| spec.lifecycle == Lifecycle::SoftDelete);
        for (key, condition) in Self::set_checks(warn_duplicates, before, am) {
            let mut select = E::find().filter(condition);
            if let Some(before) = before {
                select = select.filter(pk.ne(before.get(pk)));
            }
            if let Some(active) = active {
                select = select.filter(active.eq(true));
            }
            if select.one(&self.ctx.conn()).await?.is_some() {
                let label = self
                    .ctx
                    .registry()
                    .meta_of::<E>()
                    .and_then(|m| m.fields.iter().find(|f| f.name == key))
                    .map_or(key, |f| f.label.as_str());
                let params = params([("label", label.into())]);
                let message = self
                    .ctx
                    .registry()
                    .messages()
                    .text_params("warning.duplicate", &params);
                warnings.push(Warning::new(key, "duplicate", &message).with_params(params));
            }
        }
        let input = ValidationInput {
            identity: self.ctx.identity(),
            mode,
            before,
            after: am,
        };
        warnings.extend(repo.warnings(self.ctx, &input).await?);
        warnings.retain(|w| !accepted.contains(&w.key));
        if warnings.is_empty() {
            Ok(())
        } else {
            Err(RepoError::Warnings(warnings))
        }
    }
}

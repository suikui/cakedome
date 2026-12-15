//! Adding and updating a row (`save_inner`) and saving it with its associations.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use sea_orm::sea_query::ValueType;
use sea_orm::{
    ActiveModelTrait, ActiveValue, DbErr, EntityTrait, IdenStatic, Iterable, ModelTrait,
    PrimaryKeyTrait, QueryFilter, QuerySelect, Value,
};

use super::RepoHandle;
use crate::association::{PreparedChildren, PreparedParent, primary_column, row_id_of_value};
use crate::clock;
use crate::key::{Key, RowKey};
use crate::marshal::{FieldErrors, WriteMode};
use crate::meta::{Lifecycle, TableSpec, active_column, column_named, resolve_groups};
use crate::observer::ChangeKind;
use crate::policy::{Action, ColumnAccess};
use crate::repo::guard::{authorize, base_condition};
use crate::repo::{GuardedRepo, RepoEntity, RepoError};

impl<'c, R, E> RepoHandle<'c, R>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
{
    // Call inside a transaction; the caller commits or rolls back.
    pub(crate) async fn save_associated(
        &self,
        am: E::ActiveModel,
        expected_modified: Option<DateTime<Utc>>,
        parents: Vec<Box<dyn PreparedParent>>,
        prepared: Vec<Box<dyn PreparedChildren>>,
        adding: bool,
    ) -> Result<E::Model, RepoError> {
        self.save_associated_inner(am, expected_modified, parents, prepared, adding)
            .await
            .map(|(model, _)| model)
    }

    // Also returns whether children or links changed (not belongsTo targets), to decide whether the
    // parent's `modified` advances.
    pub(crate) async fn save_associated_inner(
        &self,
        am: E::ActiveModel,
        expected_modified: Option<DateTime<Utc>>,
        parents: Vec<Box<dyn PreparedParent>>,
        prepared: Vec<Box<dyn PreparedChildren>>,
        adding: bool,
    ) -> Result<(E::Model, bool), RepoError> {
        let pk = primary_column::<R>();
        let mut am = am;
        // Written before the parent so the new id can fill its foreign key.
        let mut parent_errors = FieldErrors::default();
        for one in parents {
            let column = column_named::<E>(one.foreign_key()).ok_or_else(|| {
                DbErr::Custom(format!(
                    "foreign key column {} does not exist",
                    one.foreign_key()
                ))
            })?;
            if let Some(value) = one
                .write(self.ctx, self.unchecked, &mut parent_errors)
                .await?
            {
                am.try_set(column, value)?;
            }
        }
        if !parent_errors.is_empty() {
            return Err(RepoError::Validation(parent_errors));
        }
        let expected_modified = if adding { None } else { expected_modified };
        let (mut model, written) = self.save_inner(am, expected_modified, adding).await?;
        let parent_id = <Key<R> as ValueType>::try_from(model.get(pk))
            .map_err(|_| DbErr::Custom("cannot read the primary key".to_string()))?;
        let mut errors = FieldErrors::default();
        let mut changed = false;
        for one in prepared {
            // A child's foreign key may point at a `bindingKey` column other than the primary key.
            let parent_value = match one.parent_key() {
                Some(binding) => {
                    let column = column_named::<E>(binding)
                        .ok_or_else(|| DbErr::Custom(format!("column {binding} does not exist")))?;
                    row_id_of_value(model.get(column))
                }
                None => Some(parent_id.clone().into_row_id()),
            };
            changed |= one
                .write(self.ctx, parent_value, self.unchecked, &mut errors)
                .await?;
        }
        if !errors.is_empty() {
            return Err(RepoError::Validation(errors));
        }
        // A written parent already has the new `modified` that its `after_save` and observers saw.
        if changed && !adding && !written {
            model = self.touch(parent_id).await?;
        }
        Ok((model, changed))
    }

    // Also returns whether the row was written: false for an update with no column to write.
    pub(super) async fn save_inner(
        &self,
        am: E::ActiveModel,
        expected_modified: Option<DateTime<Utc>>,
        adding: bool,
    ) -> Result<(E::Model, bool), RepoError> {
        let setup = self.save_setup(&am, expected_modified, adding)?;
        if adding {
            self.add_row(am, &setup).await.map(|model| (model, true))
        } else {
            self.update_row(am, &setup, expected_modified).await
        }
    }

    // Runs before any authorization, Hook or DB access.
    fn save_setup(
        &self,
        am: &E::ActiveModel,
        expected_modified: Option<DateTime<Utc>>,
        adding: bool,
    ) -> Result<SaveSetup<E>, RepoError> {
        let spec = self.ctx.registry().spec_of::<E>();
        let active = active_column::<E>(&spec)?;
        let uniques = resolve_groups::<E>(&spec.uniques, "unique")?;
        let warn_duplicates = resolve_groups::<E>(&spec.warn_duplicates, "warn_duplicates")?;
        let modified_column = spec.modified_column.and_then(column_named::<E>);
        if expected_modified.is_some() {
            if adding {
                return Err(
                    DbErr::Custom("save_if_unmodified only supports updates".to_string()).into(),
                );
            }
            if modified_column.is_none() {
                return Err(DbErr::Custom("the modified column does not exist".to_string()).into());
            }
        }
        for name in managed_columns(&spec) {
            if let Some(column) = column_named::<E>(name)
                && is_written(&am.get(column), adding)
            {
                return Err(RepoError::ManagedColumn(name.to_string()));
            }
        }
        Ok(SaveSetup {
            pk: primary_column::<R>(),
            spec,
            active,
            uniques,
            warn_duplicates,
            modified_column,
        })
    }

    async fn add_row(
        &self,
        mut am: E::ActiveModel,
        setup: &SaveSetup<E>,
    ) -> Result<E::Model, RepoError> {
        let pk = setup.pk;
        let spec = &setup.spec;
        let guard = authorize::<R>(self.ctx, Action::Add, self.unchecked).await?;
        let access = guard.columns(self.ctx).await?;
        check_writable::<E>(&access, &am, pk, true)?;
        if !guard.can_add(self.ctx, &am).await? {
            return Err(RepoError::Forbidden);
        }
        self.run_rules(&guard.repo, &setup.uniques, WriteMode::Add, None, &mut am)
            .await?;
        self.check_warnings(
            &guard.repo,
            spec,
            &setup.warn_duplicates,
            WriteMode::Add,
            None,
            &am,
        )
        .await?;
        guard
            .repo
            .before_save(self.ctx, &mut am, WriteMode::Add, None)
            .await?;
        let now = Value::from(clock::now());
        for name in [spec.created_column, spec.modified_column]
            .into_iter()
            .flatten()
        {
            if let Some(column) = column_named::<E>(name) {
                am.try_set(column, now.clone())?;
            }
        }
        if let Some(column) = setup.active {
            let unset = matches!(am.get(column), ActiveValue::NotSet);
            if spec.lifecycle == Lifecycle::SoftDelete || unset {
                am.try_set(column, Value::from(true))?;
            }
        }
        // `required` when no key can be generated and the DB cannot AUTO_INCREMENT one.
        if matches!(am.get(pk), ActiveValue::NotSet) {
            match guard.repo.new_key() {
                Some(key) => am.try_set(pk, key.into())?,
                None if <E::PrimaryKey as PrimaryKeyTrait>::auto_increment() => {}
                None => {
                    let mut errors = FieldErrors::default();
                    errors.add(
                        pk.as_str(),
                        "required",
                        &self.ctx.registry().messages().text("required", &[]),
                    );
                    return Err(RepoError::Validation(errors));
                }
            }
        }
        let saved = am.insert(&self.ctx.conn()).await?;
        self.finish_save(&guard.repo, &saved, WriteMode::Add, None)
            .await?;
        Ok(saved)
    }

    async fn update_row(
        &self,
        mut am: E::ActiveModel,
        setup: &SaveSetup<E>,
        expected_modified: Option<DateTime<Utc>>,
    ) -> Result<(E::Model, bool), RepoError> {
        let pk = setup.pk;
        let db = &self.ctx.conn();
        let guard = authorize::<R>(self.ctx, Action::Edit, self.unchecked).await?;
        let id = primary_key_value::<R>(&am, pk)?;
        let condition = base_condition::<E>(self.ctx, &guard, Action::Edit).await?;
        let found = self
            .before_find_condition(self.ctx, &guard.repo, Action::Edit)
            .await?;
        let mut select = E::find_by_id(id).filter(condition).filter(found);
        if expected_modified.is_some() {
            select = select.lock_exclusive();
        }
        let before = select.one(db).await?.ok_or(RepoError::NotFound)?;
        if let (Some(expected), Some(column)) = (expected_modified, setup.modified_column) {
            let current = <DateTime<Utc> as ValueType>::try_from(before.get(column))
                .map_err(|e| DbErr::Custom(e.to_string()))?;
            if current != expected {
                return Err(RepoError::Conflict);
            }
        }
        let access = guard.columns(self.ctx).await?;
        let changed = check_writable::<E>(&access, &am, pk, false)?;
        if !guard.can_edit(self.ctx, &before, &am).await? {
            return Err(RepoError::Forbidden);
        }
        self.run_rules(
            &guard.repo,
            &setup.uniques,
            WriteMode::Edit,
            Some(&before),
            &mut am,
        )
        .await?;
        if !changed {
            return Ok((before, false));
        }
        self.check_warnings(
            &guard.repo,
            &setup.spec,
            &setup.warn_duplicates,
            WriteMode::Edit,
            Some(&before),
            &am,
        )
        .await?;
        guard
            .repo
            .before_save(self.ctx, &mut am, WriteMode::Edit, Some(&before))
            .await?;
        if let Some(column) = setup.modified_column {
            am.try_set(column, Value::from(clock::now()))?;
        }
        let saved = am.update(db).await?;
        self.finish_save(&guard.repo, &saved, WriteMode::Edit, Some(&before))
            .await?;
        Ok((saved, true))
    }

    // The commit hooks are handed to `after_save_commit`, so they never run before the commit.
    async fn finish_save(
        &self,
        repo: &Arc<R>,
        saved: &E::Model,
        mode: WriteMode,
        before: Option<&E::Model>,
    ) -> Result<(), RepoError> {
        repo.after_save(self.ctx, saved, mode, before).await?;
        let saved_id = crate::association::row_key::<R>(saved)
            .ok_or_else(|| DbErr::Custom("the saved row has no id".to_string()))?;
        let kind = match mode {
            WriteMode::Add => ChangeKind::Add,
            WriteMode::Edit => ChangeKind::Edit,
        };
        self.notify(self.ctx, kind, saved_id, before, Some(saved))
            .await?;
        self.ctx.after_save_commit(repo.clone(), saved, mode).await;
        Ok(())
    }
}

/// What `save_inner` resolves before either flow: the spec and the columns it names.
struct SaveSetup<E: EntityTrait> {
    pk: E::Column,
    spec: TableSpec,
    active: Option<E::Column>,
    uniques: Vec<Vec<E::Column>>,
    warn_duplicates: Vec<Vec<E::Column>>,
    modified_column: Option<E::Column>,
}

fn managed_columns(spec: &TableSpec) -> Vec<&'static str> {
    let mut columns: Vec<&'static str> = [spec.created_column, spec.modified_column]
        .into_iter()
        .flatten()
        .collect();
    if spec.lifecycle == Lifecycle::SoftDelete
        && let Some(active) = spec.active_column
    {
        columns.push(active);
    }
    columns
}

fn primary_key_value<R: GuardedRepo>(
    am: &<R::Entity as EntityTrait>::ActiveModel,
    pk: <R::Entity as EntityTrait>::Column,
) -> Result<Key<R>, RepoError> {
    let value = am
        .get(pk)
        .into_value()
        .ok_or_else(|| DbErr::Custom("the primary key is not set".to_string()))?;
    Ok(<Key<R> as ValueType>::try_from(value).map_err(|e| DbErr::Custom(e.to_string()))?)
}

// SeaORM writes `Set` and `Unchanged` on insert, but only `Set` on update.
pub(super) fn is_written(value: &ActiveValue<Value>, adding: bool) -> bool {
    match value {
        ActiveValue::Set(_) => true,
        ActiveValue::Unchanged(_) => adding,
        ActiveValue::NotSet => false,
    }
}

fn check_writable<E: EntityTrait>(
    access: &ColumnAccess<E>,
    am: &E::ActiveModel,
    pk: E::Column,
    adding: bool,
) -> Result<bool, RepoError> {
    let mut any = false;
    for column in E::Column::iter() {
        if column.as_str() == pk.as_str() || !is_written(&am.get(column), adding) {
            continue;
        }
        any = true;
        if !access.can_write(column) {
            return Err(RepoError::Forbidden);
        }
    }
    Ok(any)
}

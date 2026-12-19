//! Single-row insert and update through the registered Repo.

use std::collections::HashSet;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use sea_orm::sea_query::ValueType;
use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, Condition, DbErr, EntityTrait, IdenStatic,
    Iterable, ModelTrait, PrimaryKeyTrait, QueryFilter, QuerySelect, Value,
};

use super::RepoHandle;
use super::checks::KeyCheck;
use crate::association::primary_column;
use crate::association::util::strip_same_values;
use crate::clock;
use crate::key::{Key, KeyKind, RowKey};
use crate::marshal::{FieldErrors, WriteMode};
use crate::meta::{Lifecycle, TableSpec, active_column, column_named, resolve_groups};
use crate::observer::ChangeKind;
use crate::policy::{Action, ColumnAccess};
use crate::repo::guard::{Guard, authorize, base_condition};
use crate::repo::{GuardedRepo, RepoEntity, RepoError};

impl<'c, R, E> RepoHandle<'c, R>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
{
    pub(crate) async fn save_patch_row(
        &self,
        am: E::ActiveModel,
        expected: Option<DateTime<Utc>>,
        adding: bool,
    ) -> Result<E::Model, RepoError> {
        let saved = self.save_inner(am, expected, adding, true).await?;
        self.finish_save(saved).await
    }

    // `save` for callers that already hold a transaction, so no savepoint is added.
    pub(crate) async fn save_without_transaction(
        &self,
        am: E::ActiveModel,
    ) -> Result<E::Model, RepoError> {
        let adding = matches!(am.get(primary_column::<R>()), ActiveValue::NotSet);
        self.save_row(am, None, adding).await
    }

    pub(super) async fn save_row(
        &self,
        am: E::ActiveModel,
        expected_modified: Option<DateTime<Utc>>,
        adding: bool,
    ) -> Result<E::Model, RepoError> {
        let saved = self
            .save_inner(am, expected_modified, adding, false)
            .await?;
        self.finish_save(saved).await
    }

    // `save_row` without optimistic locking, also returning whether the row was written.
    pub(crate) async fn save_row_written(
        &self,
        am: E::ActiveModel,
        adding: bool,
    ) -> Result<(E::Model, bool), RepoError> {
        let saved = self.save_inner(am, None, adding, false).await?;
        let written = saved.written;
        Ok((self.finish_save(saved).await?, written))
    }

    // `save_row_written` for an update of a row the caller has already changed in this transaction
    // without the Repo: the Policy, the rules, the hooks and the observers see `before`, as the row
    // was before that change. The row is still read to check the Edit scope and `before_find`.
    pub(crate) async fn update_row_written_from(
        &self,
        am: E::ActiveModel,
        before: E::Model,
    ) -> Result<(E::Model, bool), RepoError> {
        let setup = self.save_setup(&am, None, false)?;
        let saved = self
            .update_row(am, &setup, None, false, Some(before))
            .await?;
        let written = saved.written;
        Ok((self.finish_save(saved).await?, written))
    }

    // Locks the rows `ids` as an update reads its row, for a caller that changes them without the
    // Repo before updating them through it: that change could take a row out of the Edit scope's
    // reach first. Any row that cannot be read so is `Forbidden`.
    pub(crate) async fn lock_editable(&self, ids: Vec<Key<R>>) -> Result<(), RepoError> {
        let guard = authorize::<R>(self.ctx, Action::Edit, self.unchecked).await?;
        let wanted: HashSet<Key<R>> = ids.into_iter().collect();
        let rows = E::find()
            .filter(primary_column::<R>().is_in(wanted.iter().cloned()))
            .filter(self.edit_condition(&guard).await?)
            .lock_exclusive()
            .all(self.ctx.repo_conn().await?.db())
            .await?;
        if rows.len() != wanted.len() {
            return Err(RepoError::Forbidden);
        }
        Ok(())
    }

    async fn edit_condition(&self, guard: &Guard<R>) -> Result<Condition, RepoError> {
        let condition = base_condition::<E>(self.ctx, guard, Action::Edit).await?;
        let found = self
            .before_find_condition(self.ctx, &guard.repo, Action::Edit)
            .await?;
        Ok(Condition::all().add(condition).add(found))
    }

    // Runs up to the write; `finish_save` runs `after_save`, the observers and the commit hook.
    async fn save_inner(
        &self,
        am: E::ActiveModel,
        expected_modified: Option<DateTime<Utc>>,
        adding: bool,
        skip_unchanged: bool,
    ) -> Result<Saved<R>, RepoError> {
        let setup = self.save_setup(&am, expected_modified, adding)?;
        if adding {
            self.add_row(am, &setup).await
        } else {
            self.update_row(am, &setup, expected_modified, skip_unchanged, None)
                .await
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
    ) -> Result<Saved<R>, RepoError> {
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
        let checked_key = (Key::<R>::KIND == KeyKind::String).then(|| am.get(pk).into_value());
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
        self.check_string_keys(&am, KeyCheck::Write(WriteMode::Add))?;
        if let Some(checked) = checked_key
            && checked != am.get(pk).into_value()
        {
            self.check_new_primary_key(&am).await?;
        }
        let model = am.insert(self.ctx.repo_conn().await?.db()).await?;
        Ok(Saved {
            model,
            written: true,
            repo: guard.repo,
            mode: WriteMode::Add,
            before: None,
        })
    }

    async fn update_row(
        &self,
        mut am: E::ActiveModel,
        setup: &SaveSetup<E>,
        expected_modified: Option<DateTime<Utc>>,
        skip_unchanged: bool,
        known_before: Option<E::Model>,
    ) -> Result<Saved<R>, RepoError> {
        let pk = setup.pk;
        let guard = authorize::<R>(self.ctx, Action::Edit, self.unchecked).await?;
        if Key::<R>::KIND == KeyKind::String {
            self.check_string_keys(&am, KeyCheck::Lookup)?;
        }
        let id = primary_key_value::<R>(&am, pk)?;
        let mut select = E::find_by_id(id).filter(self.edit_condition(&guard).await?);
        if expected_modified.is_some() {
            select = select.lock_exclusive();
        }
        let read = select
            .one(self.ctx.repo_conn().await?.db())
            .await?
            .ok_or(RepoError::NotFound)?;
        let before = known_before.unwrap_or(read);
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
        // Check permissions on the full input, then compare with the row already
        // read for this update. Rules see only the patch columns that changed.
        let changed = if skip_unchanged && changed {
            strip_same_values::<R>(&mut am, &before)
        } else {
            changed
        };
        self.run_rules(
            &guard.repo,
            &setup.uniques,
            WriteMode::Edit,
            Some(&before),
            &mut am,
        )
        .await?;
        if !changed {
            return Ok(Saved {
                model: before.clone(),
                written: false,
                repo: guard.repo,
                mode: WriteMode::Edit,
                before: Some(before),
            });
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
        self.check_string_keys(&am, KeyCheck::Write(WriteMode::Edit))?;
        // The edit scope and can_edit were evaluated for this row before the hooks ran.
        if am.get(pk).into_value() != Some(before.get(pk)) {
            return Err(RepoError::ManagedColumn(pk.as_str().to_string()));
        }
        let model = am.update(self.ctx.repo_conn().await?.db()).await?;
        Ok(Saved {
            model,
            written: true,
            repo: guard.repo,
            mode: WriteMode::Edit,
            before: Some(before),
        })
    }

    pub(super) async fn finish_save(&self, saved: Saved<R>) -> Result<E::Model, RepoError> {
        let Saved {
            model,
            written,
            repo,
            mode,
            before,
        } = saved;
        if written {
            repo.after_save(self.ctx, &model, mode, before.as_ref())
                .await?;
            let id = crate::association::row_key::<R>(&model)
                .ok_or_else(|| DbErr::Custom("the saved row has no id".to_string()))?;
            let kind = match mode {
                WriteMode::Add => ChangeKind::Add,
                WriteMode::Edit => ChangeKind::Edit,
            };
            self.notify(self.ctx, kind, id, before.as_ref(), Some(&model))
                .await?;
            self.ctx.after_save_commit(repo, &model, mode).await;
        }
        Ok(model)
    }
}

/// What `save_inner` leaves for `finish_save`.
pub(super) struct Saved<R: GuardedRepo> {
    model: <R::Entity as EntityTrait>::Model,
    written: bool,
    repo: Arc<R>,
    mode: WriteMode,
    before: Option<<R::Entity as EntityTrait>::Model>,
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

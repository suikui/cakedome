//! Single-row insert and update through the registered Dome.

use std::sync::Arc;

use sea_orm::sea_query::ValueType;
use sea_orm::{
    ActiveModelTrait, ActiveValue, Condition, DbErr, EntityTrait, IdenStatic, Iterable, ModelTrait,
    PrimaryKeyTrait, QueryFilter, QuerySelect, Value,
};

use super::Repo;
use super::checks::KeyCheck;
use crate::association::primary_column;
use crate::association::util::strip_same_values;
use crate::clock;
use crate::dome::Dome;
use crate::key::{Key, KeyKind, RowKey};
use crate::marshal::{FieldErrors, WriteMode};
use crate::meta::{Lifecycle, column_named, flag_column, resolve_groups};
use crate::observer::ChangeKind;
use crate::policy::{Action, ColumnAccess};
use crate::registry::EntityMeta;
use crate::repo::guard::{Guard, authorize, base_condition};
use crate::repo::{RepoEntity, RepoError};

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: RepoEntity,
{
    pub(crate) async fn save_patch_row(
        &self,
        am: E::ActiveModel,
        condition: Option<Condition>,
        adding: bool,
    ) -> Result<E::Model, RepoError> {
        let saved = self.save_inner(am, condition, adding, true, &[]).await?;
        self.finish_save(saved).await
    }

    // `save` for callers that already hold a transaction, so no savepoint is added.
    pub(crate) async fn save_without_transaction(
        &self,
        am: E::ActiveModel,
    ) -> Result<E::Model, RepoError> {
        let adding = matches!(am.get(primary_column::<D>()), ActiveValue::NotSet);
        self.save_row(am, None, adding).await
    }

    pub(crate) async fn save_row(
        &self,
        am: E::ActiveModel,
        condition: Option<Condition>,
        adding: bool,
    ) -> Result<E::Model, RepoError> {
        let saved = self.save_inner(am, condition, adding, false, &[]).await?;
        self.finish_save(saved).await
    }

    // `save_row` for an association operation: `fixed` are the key columns it set on a child or
    // join row, with their values, which `before_save` must keep. An insert must still write each
    // with its value; an update compares only the `Set` ones, as the others are not written.
    pub(crate) async fn save_fixed_row(
        &self,
        am: E::ActiveModel,
        adding: bool,
        fixed: &[(E::Column, Value)],
    ) -> Result<E::Model, RepoError> {
        let saved = self.save_inner(am, None, adding, false, fixed).await?;
        self.finish_save(saved).await
    }

    async fn edit_condition(&self, guard: &Guard<D>) -> Result<Condition, RepoError> {
        let condition = base_condition(self.ctx, guard, Action::Edit).await?;
        let found = self
            .before_find_condition(self.ctx, &guard.dome, Action::Edit)
            .await?;
        Ok(Condition::all().add(condition).add(found))
    }

    // A locking read, so that MySQL sees the latest committed row rather than the transaction's
    // snapshot.
    async fn check_condition(&self, id: Key<D>, condition: Condition) -> Result<(), RepoError> {
        let held = E::find_by_id(id)
            .filter(condition)
            .lock_exclusive()
            .one(self.ctx.repo_conn().await?.db())
            .await?;
        match held {
            Some(_) => Ok(()),
            None => Err(RepoError::Conflict),
        }
    }

    // Runs up to the write; `finish_save` runs `after_save` and the observers.
    async fn save_inner(
        &self,
        am: E::ActiveModel,
        condition: Option<Condition>,
        adding: bool,
        skip_unchanged: bool,
        fixed: &[(E::Column, Value)],
    ) -> Result<Saved<D>, RepoError> {
        let setup = self.save_setup(&am, adding)?;
        if adding {
            self.add_row(am, &setup, fixed).await
        } else {
            self.update_row(am, &setup, condition, skip_unchanged, fixed)
                .await
        }
    }

    // Runs before any authorization, Hook or DB access.
    fn save_setup(&self, am: &E::ActiveModel, adding: bool) -> Result<SaveSetup<E>, RepoError> {
        let meta = self.ctx.registry().registered_meta::<D>()?;
        let flag = flag_column::<E>(meta)?;
        let uniques = resolve_groups::<E>(&meta.uniques, "unique")?;
        let warn_duplicates = resolve_groups::<E>(&meta.warn_duplicates, "warn_duplicates")?;
        let created_column = meta.created_column.and_then(column_named::<E>);
        let modified_column = meta.modified_column.and_then(column_named::<E>);
        let managed: Vec<E::Column> = managed_columns(meta)
            .into_iter()
            .filter_map(column_named::<E>)
            .collect();
        check_managed::<E>(&managed, am, adding)?;
        Ok(SaveSetup {
            pk: primary_column::<D>(),
            lifecycle: meta.lifecycle,
            flag,
            uniques,
            warn_duplicates,
            created_column,
            modified_column,
            managed,
        })
    }

    async fn add_row(
        &self,
        mut am: E::ActiveModel,
        setup: &SaveSetup<E>,
        fixed: &[(E::Column, Value)],
    ) -> Result<Saved<D>, RepoError> {
        let pk = setup.pk;
        let guard = authorize::<D>(self.ctx, Action::Add).await?;
        let access = guard.column_access(self.ctx).await?;
        check_writable::<E>(&access, &am, pk, true)?;
        guard
            .dome
            .before_save(self.ctx, &mut am, WriteMode::Add, None)
            .await?;
        check_hook_changes::<E>(setup, fixed, &am, true)?;
        self.run_rules(&guard.dome, &setup.uniques, WriteMode::Add, None, &am)
            .await?;
        self.check_warnings(
            &guard.dome,
            setup.soft_delete_column(),
            &setup.warn_duplicates,
            WriteMode::Add,
            None,
            &am,
        )
        .await?;
        let checked_key = (Key::<D>::KIND == KeyKind::String).then(|| am.get(pk).into_value());
        let now = Value::from(clock::now());
        for column in [setup.created_column, setup.modified_column]
            .into_iter()
            .flatten()
        {
            am.try_set(column, now.clone())?;
        }
        if let Some(column) = setup.flag {
            let unset = matches!(am.get(column), ActiveValue::NotSet);
            if setup.soft_delete_column().is_some() || unset {
                am.try_set(column, Value::from(true))?;
            }
        }
        // `required` when no key can be generated and the DB cannot AUTO_INCREMENT one.
        if matches!(am.get(pk), ActiveValue::NotSet) {
            match guard.dome.new_key() {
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
            dome: guard.dome,
            mode: WriteMode::Add,
            before: None,
        })
    }

    async fn update_row(
        &self,
        mut am: E::ActiveModel,
        setup: &SaveSetup<E>,
        condition: Option<Condition>,
        skip_unchanged: bool,
        fixed: &[(E::Column, Value)],
    ) -> Result<Saved<D>, RepoError> {
        let pk = setup.pk;
        let guard = authorize::<D>(self.ctx, Action::Edit).await?;
        if Key::<D>::KIND == KeyKind::String {
            self.check_string_keys(&am, KeyCheck::Lookup)?;
        }
        let id = primary_key_value::<D>(&am, pk)?;
        let mut select = E::find_by_id(id.clone()).filter(self.edit_condition(&guard).await?);
        if condition.is_some() {
            select = select.lock_exclusive();
        }
        let before = select
            .one(self.ctx.repo_conn().await?.db())
            .await?
            .ok_or(RepoError::NotFound)?;
        let access = guard.column_access(self.ctx).await?;
        let changed = check_writable::<E>(&access, &am, pk, false)?;
        if let Some(condition) = condition {
            self.check_condition(id, condition).await?;
        }
        // The columns were checked on the full input; validation sees only those that change.
        let changed = if skip_unchanged && changed {
            strip_same_values::<D>(&mut am, &before)
        } else {
            changed
        };
        if !changed {
            return Ok(Saved {
                model: before.clone(),
                written: false,
                dome: guard.dome,
                mode: WriteMode::Edit,
                before: Some(before),
            });
        }
        guard
            .dome
            .before_save(self.ctx, &mut am, WriteMode::Edit, Some(&before))
            .await?;
        // `row_access(Edit)` was evaluated for this row before the hook ran.
        if am.get(pk).into_value() != Some(before.get(pk)) {
            return Err(RepoError::ManagedColumn(pk.as_str().to_string()));
        }
        check_hook_changes::<E>(setup, fixed, &am, false)?;
        self.run_rules(
            &guard.dome,
            &setup.uniques,
            WriteMode::Edit,
            Some(&before),
            &am,
        )
        .await?;
        self.check_warnings(
            &guard.dome,
            setup.soft_delete_column(),
            &setup.warn_duplicates,
            WriteMode::Edit,
            Some(&before),
            &am,
        )
        .await?;
        if let Some(column) = setup.modified_column {
            am.try_set(column, Value::from(clock::now()))?;
        }
        let model = am.update(self.ctx.repo_conn().await?.db()).await?;
        Ok(Saved {
            model,
            written: true,
            dome: guard.dome,
            mode: WriteMode::Edit,
            before: Some(before),
        })
    }

    pub(super) async fn finish_save(&self, saved: Saved<D>) -> Result<E::Model, RepoError> {
        let Saved {
            model,
            written,
            dome,
            mode,
            before,
        } = saved;
        if written {
            dome.after_save(self.ctx, &model, mode, before.as_ref())
                .await?;
            let id = crate::association::row_key::<D>(&model)
                .ok_or_else(|| DbErr::Custom("the saved row has no id".to_string()))?;
            let kind = match mode {
                WriteMode::Add => ChangeKind::Add,
                WriteMode::Edit => ChangeKind::Edit,
            };
            self.notify(self.ctx, kind, id, before.as_ref(), Some(&model))
                .await?;
        }
        Ok(model)
    }
}

/// What `save_inner` leaves for `finish_save`.
pub(super) struct Saved<D: Dome> {
    model: <D::Entity as EntityTrait>::Model,
    written: bool,
    dome: Arc<D>,
    mode: WriteMode,
    before: Option<<D::Entity as EntityTrait>::Model>,
}

/// What `save_inner` resolves before either flow: the registered settings and the columns they
/// name.
struct SaveSetup<E: EntityTrait> {
    pk: E::Column,
    lifecycle: Lifecycle,
    /// The flag column of `lifecycle`.
    flag: Option<E::Column>,
    uniques: Vec<Vec<E::Column>>,
    warn_duplicates: Vec<Vec<E::Column>>,
    created_column: Option<E::Column>,
    modified_column: Option<E::Column>,
    /// The columns only the Repo writes: `created`, `modified` and the soft delete flag.
    managed: Vec<E::Column>,
}

impl<E: EntityTrait> SaveSetup<E> {
    fn soft_delete_column(&self) -> Option<E::Column> {
        self.flag
            .filter(|_| matches!(self.lifecycle, Lifecycle::SoftDelete(_)))
    }
}

fn managed_columns(meta: &EntityMeta) -> Vec<&'static str> {
    let mut columns: Vec<&'static str> = [meta.created_column, meta.modified_column]
        .into_iter()
        .flatten()
        .collect();
    if let Lifecycle::SoftDelete(flag) = meta.lifecycle {
        columns.push(flag);
    }
    columns
}

fn check_managed<E: EntityTrait>(
    managed: &[E::Column],
    am: &E::ActiveModel,
    adding: bool,
) -> Result<(), RepoError> {
    match managed.iter().find(|&&c| is_written(&am.get(c), adding)) {
        Some(column) => Err(RepoError::ManagedColumn(column.as_str().to_string())),
        None => Ok(()),
    }
}

// Run right after `before_save`. The caller's managed columns were refused before it, so one
// written here comes from the hook.
fn check_hook_changes<E: EntityTrait>(
    setup: &SaveSetup<E>,
    fixed: &[(E::Column, Value)],
    am: &E::ActiveModel,
    adding: bool,
) -> Result<(), RepoError> {
    check_managed::<E>(&setup.managed, am, adding)?;
    for (column, value) in fixed {
        let kept = match am.get(*column) {
            ActiveValue::NotSet => !adding,
            ActiveValue::Set(v) => v == *value,
            ActiveValue::Unchanged(v) => !adding || v == *value,
        };
        if !kept {
            return Err(RepoError::ManagedColumn(column.as_str().to_string()));
        }
    }
    Ok(())
}

fn primary_key_value<D: Dome>(
    am: &<D::Entity as EntityTrait>::ActiveModel,
    pk: <D::Entity as EntityTrait>::Column,
) -> Result<Key<D>, RepoError> {
    let value = am
        .get(pk)
        .into_value()
        .ok_or_else(|| DbErr::Custom("the primary key is not set".to_string()))?;
    Ok(<Key<D> as ValueType>::try_from(value).map_err(|e| DbErr::Custom(e.to_string()))?)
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

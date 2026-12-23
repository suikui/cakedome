//! Single-row insert and update through the registered Dome. The caller holds the transaction and
//! rolls it back on `Err`.

use std::collections::HashSet;

use sea_orm::sea_query::ValueType;
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ActiveValue, Condition, DbErr, EntityTrait, IdenStatic,
    IntoActiveModel, Iterable, ModelTrait, PrimaryKeyTrait, QueryFilter, Value,
};

use super::Repo;
use super::checks::KeyCheck;
use crate::clock;
use crate::dome::{Dome, DomeEntity};
use crate::key::{Key, KeyKind, RowId, RowKey};
use crate::marshal::WriteMode;
use crate::meta::{Lifecycle, column_named, flag_column, modified_column, resolve_uniques};
use crate::observer::ChangeKind;
use crate::policy::{Action, ColumnAccess};
use crate::registry::EntityMeta;
use crate::repo::RepoError;
use crate::repo::guard::{Guard, authorize};
use crate::row::{ActiveModelOf, ColumnOf, primary_column, row_key, strip_same_values};

// References the caller has already checked, which an insert does not check again: the name of a
// belongsTo and the value of its foreign key.
pub(crate) type KnownRefs = HashSet<(&'static str, RowId)>;

#[derive(Default)]
pub(crate) struct UpdateOptions {
    // `Conflict` if the row does not meet it.
    pub(crate) condition: Option<Condition>,
    // Leaves out values equal to the current row, after the column permissions are checked on the
    // full input.
    pub(crate) skip_unchanged: bool,
}

impl UpdateOptions {
    pub(crate) fn skip_unchanged() -> Self {
        Self {
            condition: None,
            skip_unchanged: true,
        }
    }
}

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    // Inserts `am` even if its primary key is set.
    pub(crate) async fn insert_row(
        &self,
        mut am: E::ActiveModel,
        known: &KnownRefs,
    ) -> Result<E::Model, RepoError> {
        let setup = self.save_setup(&am, WriteMode::Add)?;
        let pk = setup.pk;
        let guard = authorize::<D>(self.ctx, Action::Add).await?;
        let access = guard.column_access(self.ctx).await?;
        check_writable::<E>(&access, &am, pk, WriteMode::Add)?;
        guard
            .dome
            .before_save(self.ctx, &mut am, WriteMode::Add, None)
            .await?;
        check_hook_changes::<E>(&setup, &am, WriteMode::Add)?;
        self.validate(&guard.dome, &setup.uniques, None, &am, known)
            .await?;
        let checked_key = (Key::<D>::KIND == KeyKind::String).then(|| am.get(pk).into_value());
        fill_managed::<E>(&setup, &mut am)?;
        self.fill_key(&guard.dome, &mut am, pk)?;
        self.check_string_keys(&am, KeyCheck::Write(WriteMode::Add))?;
        if let Some(checked) = checked_key
            && checked != am.get(pk).into_value()
        {
            self.check_new_primary_key(&am).await?;
        }
        let model = am.insert(&self.ctx.repo_conn().await?).await?;
        self.finish_save(&guard.dome, &model, None).await?;
        Ok(model)
    }

    // Returns the current row, without calling the hooks or the validation, if there is no column
    // to write.
    pub(crate) async fn update_row(
        &self,
        mut am: E::ActiveModel,
        options: UpdateOptions,
    ) -> Result<E::Model, RepoError> {
        let UpdateOptions {
            condition,
            skip_unchanged,
        } = options;
        let setup = self.save_setup(&am, WriteMode::Edit)?;
        let pk = setup.pk;
        let guard = authorize::<D>(self.ctx, Action::Edit).await?;
        if Key::<D>::KIND == KeyKind::String {
            self.check_string_keys(&am, KeyCheck::Lookup)?;
        }
        let id = primary_key_value::<D>(&am, pk)?;
        let before = self.row_to_edit(&guard, id.clone()).await?;
        let access = guard.column_access(self.ctx).await?;
        let mut changed = check_writable::<E>(&access, &am, pk, WriteMode::Edit)?;
        // Checked again by the UPDATE; here, a conflict that is already known is returned before
        // the hooks and the validation run.
        if let Some(condition) = &condition
            && self.read_row(id, condition.clone()).await?.is_none()
        {
            return Err(RepoError::Conflict);
        }
        if skip_unchanged && changed {
            changed = strip_same_values::<D>(&mut am, &before);
        }
        if !changed {
            return Ok(before);
        }
        guard
            .dome
            .before_save(self.ctx, &mut am, WriteMode::Edit, Some(&before))
            .await?;
        // `row_access(Edit)` was evaluated for this row before the hook ran.
        if am.get(pk).into_value() != Some(before.get(pk)) {
            return Err(RepoError::ManagedColumn(pk.as_str().to_string()));
        }
        check_hook_changes::<E>(&setup, &am, WriteMode::Edit)?;
        self.validate(
            &guard.dome,
            &setup.uniques,
            Some(&before),
            &am,
            &KnownRefs::default(),
        )
        .await?;
        if let Some(column) = setup.modified_column
            && !is_written(&am.get(column), WriteMode::Edit)
        {
            am.try_set(column, Value::from(clock::now()))?;
        }
        let model = self.write_update(am, condition).await?;
        self.finish_save(&guard.dome, &model, Some(&before)).await?;
        Ok(model)
    }

    pub(super) async fn touch_row(&self, id: Key<D>) -> Result<E::Model, RepoError> {
        let guard = authorize::<D>(self.ctx, Action::Edit).await?;
        let modified = modified_column::<E>(self.ctx.registry().registered_meta::<D>()?);
        let before = self.row_to_edit(&guard, id).await?;
        let Some(modified) = modified else {
            return Ok(before);
        };
        let mut am = before.into_active_model();
        am.try_set(modified, Value::from(clock::now()))?;
        self.write_update(am, None).await
    }

    // `ActiveModelTrait::update` with `condition` added to the `WHERE`. Finding no row is a
    // `Conflict` with a `condition` and `NotFound` without one.
    pub(super) async fn write_update(
        &self,
        am: E::ActiveModel,
        condition: Option<Condition>,
    ) -> Result<E::Model, RepoError> {
        let conn = self.ctx.repo_conn().await?;
        let am = ActiveModelBehavior::before_save(am, &conn, false).await?;
        let mut update = E::update(am).validate()?;
        let mut missing = RepoError::NotFound;
        if let Some(condition) = condition {
            update = update.filter(condition);
            missing = RepoError::Conflict;
        }
        let model = match update.exec(&conn).await {
            // `RecordNotFound` when the hooks left no column to set: the row is then only read.
            Err(DbErr::RecordNotUpdated | DbErr::RecordNotFound(_)) => return Err(missing),
            updated => updated?,
        };
        Ok(<E::ActiveModel as ActiveModelBehavior>::after_save(model, &conn, false).await?)
    }

    // Runs before any authorization, Hook or DB access.
    fn save_setup(&self, am: &E::ActiveModel, mode: WriteMode) -> Result<SaveSetup<E>, RepoError> {
        let meta = self.ctx.registry().registered_meta::<D>()?;
        let flag = flag_column::<E>(meta)?;
        let uniques = resolve_uniques::<E>(&meta.uniques)?;
        let managed: Vec<E::Column> = managed_columns(meta)
            .into_iter()
            .filter_map(column_named::<E>)
            .collect();
        check_managed::<E>(&managed, am, mode)?;
        Ok(SaveSetup {
            pk: primary_column::<D>(),
            lifecycle: meta.lifecycle,
            flag,
            uniques,
            created_column: meta.created_column.and_then(column_named::<E>),
            modified_column: modified_column::<E>(meta),
        })
    }

    async fn row_to_edit(&self, guard: &Guard<D>, id: Key<D>) -> Result<E::Model, RepoError> {
        let condition = self.row_condition(guard, Action::Edit, true).await?;
        self.read_row(id, condition)
            .await?
            .ok_or(RepoError::NotFound)
    }

    // `required` when no key can be generated and the DB cannot AUTO_INCREMENT one.
    fn fill_key(&self, dome: &D, am: &mut E::ActiveModel, pk: E::Column) -> Result<(), RepoError> {
        if !matches!(am.get(pk), ActiveValue::NotSet) {
            return Ok(());
        }
        match dome.new_key() {
            Some(key) => Ok(am.try_set(pk, key.into())?),
            None if <E::PrimaryKey as PrimaryKeyTrait>::auto_increment() => Ok(()),
            None => Err(RepoError::invalid(
                self.ctx.registry().messages(),
                pk.as_str(),
                "required",
            )),
        }
    }

    async fn finish_save(
        &self,
        dome: &D,
        model: &E::Model,
        before: Option<&E::Model>,
    ) -> Result<(), RepoError> {
        let mode = write_mode(before);
        dome.after_save(self.ctx, model, mode, before).await?;
        let id = row_key::<D>(model).ok_or_else(|| RepoError::custom("the saved row has no id"))?;
        let kind = match mode {
            WriteMode::Add => ChangeKind::Add,
            WriteMode::Edit => ChangeKind::Edit,
        };
        self.notify(self.ctx, kind, id, before, Some(model)).await
    }
}

/// What a save resolves first: the registered settings and the columns they name.
struct SaveSetup<E: EntityTrait> {
    pk: E::Column,
    lifecycle: Lifecycle,
    /// The flag column of `lifecycle`.
    flag: Option<E::Column>,
    uniques: Vec<Vec<E::Column>>,
    created_column: Option<E::Column>,
    modified_column: Option<E::Column>,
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
    mode: WriteMode,
) -> Result<(), RepoError> {
    match managed.iter().find(|&&c| is_written(&am.get(c), mode)) {
        Some(column) => Err(RepoError::ManagedColumn(column.as_str().to_string())),
        None => Ok(()),
    }
}

// Run right after `before_save`. The hook may set `created` and `modified`, but not the soft
// delete flag.
fn check_hook_changes<E: EntityTrait>(
    setup: &SaveSetup<E>,
    am: &E::ActiveModel,
    mode: WriteMode,
) -> Result<(), RepoError> {
    match setup.soft_delete_column() {
        Some(column) => check_managed::<E>(&[column], am, mode),
        None => Ok(()),
    }
}

// The columns the Repo fills on an insert: `created` and `modified` unless the hook wrote them,
// and the flag unless the table is `Activatable` and it is already set.
fn fill_managed<E: EntityTrait>(
    setup: &SaveSetup<E>,
    am: &mut E::ActiveModel,
) -> Result<(), RepoError> {
    let now = Value::from(clock::now());
    for column in [setup.created_column, setup.modified_column]
        .into_iter()
        .flatten()
    {
        if !is_written(&am.get(column), WriteMode::Add) {
            am.try_set(column, now.clone())?;
        }
    }
    if let Some(column) = setup.flag {
        let unset = matches!(am.get(column), ActiveValue::NotSet);
        if setup.soft_delete_column().is_some() || unset {
            am.try_set(column, Value::from(true))?;
        }
    }
    Ok(())
}

// A save with a row before it is an update.
pub(super) fn write_mode<M>(before: Option<&M>) -> WriteMode {
    match before {
        Some(_) => WriteMode::Edit,
        None => WriteMode::Add,
    }
}

fn primary_key_value<D: Dome>(am: &ActiveModelOf<D>, pk: ColumnOf<D>) -> Result<Key<D>, RepoError> {
    let value = am
        .get(pk)
        .into_value()
        .ok_or_else(|| RepoError::custom("the primary key is not set"))?;
    <Key<D> as ValueType>::try_from(value).map_err(|e| RepoError::custom(e.to_string()))
}

// SeaORM writes `Set` and `Unchanged` on insert, but only `Set` on update.
pub(super) fn is_written(value: &ActiveValue<Value>, mode: WriteMode) -> bool {
    match value {
        ActiveValue::Set(_) => true,
        ActiveValue::Unchanged(_) => mode == WriteMode::Add,
        ActiveValue::NotSet => false,
    }
}

// Returns whether any column but the primary key is written.
fn check_writable<E: EntityTrait>(
    access: &ColumnAccess<E>,
    am: &E::ActiveModel,
    pk: E::Column,
    mode: WriteMode,
) -> Result<bool, RepoError> {
    let mut any = false;
    for column in E::Column::iter() {
        if column.as_str() == pk.as_str() || !is_written(&am.get(column), mode) {
            continue;
        }
        any = true;
        if !access.can_write(column) {
            return Err(RepoError::Forbidden);
        }
    }
    Ok(any)
}

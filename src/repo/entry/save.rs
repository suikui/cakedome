//! Single-row insert and update through the registered Dome. What was written before an `Err` is left
//! to the transaction of the application, if any.

use std::collections::HashSet;

use sea_orm::sea_query::FromValueTuple;
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ActiveValue, ColumnTrait, Condition, ConnectionTrait,
    DbErr, EntityTrait, IntoActiveModel, Iterable, ModelTrait, PrimaryKeyTrait, QueryFilter,
    QueryTrait,
};

use super::delete::require_member;
use super::notify::Written;
use super::setup::{Checked, Parts, Setup, is_written, managed};
use super::{Opened, Repo, key_of};
use crate::dome::{Dome, DomeEntity};
use crate::key::{Key, RowId};
use crate::marshal::{FieldErrors, WriteMode, fill_defaults};
use crate::observer::ChangeKind;
use crate::policy::{Action, ColumnAccess};
use crate::repo::RepoError;
use crate::repo::guard::{DeletedRows, Guard, authorize};
use crate::row::{
    ActiveModelOf, ColumnOf, changes_from, is_primary, key_values, primary_column, primary_columns,
    row_id_of, row_id_of_value, same_column,
};

// References the caller has already checked, which an insert does not check again: the name of a
// belongsTo and the value of its foreign key.
pub(crate) type KnownRefs = HashSet<(&'static str, RowId)>;

// What `update_if` adds to an update.
pub(in crate::repo) struct OnlyIf {
    // The conditions under which the row was read.
    scope: Condition,
    // The condition of the caller.
    condition: Condition,
}

// A row that met the conditions of an update.
pub(super) struct Updated<M> {
    pub(super) row: M,
    // False if there was no column to set, and the row was only read.
    pub(super) written: bool,
}

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    // Inserts `row` even if its primary key is set.
    pub(crate) async fn insert_row(
        &self,
        row: Checked<D>,
        known: &KnownRefs,
    ) -> Result<E::Model, RepoError> {
        let Parts {
            mut am,
            setup,
            keys,
        } = row.into_parts();
        let guard = authorize::<D>(self.ctx, Action::Add).await?;
        let access = guard.column_access(self.ctx).await?;
        check_writable::<D>(&access, &am, &keys, WriteMode::Add)?;
        fill_defaults::<D>(self.ctx.registry(), self.ctx.backend(), &mut am)?;
        guard
            .dome
            .before_save(self.ctx, &mut am, WriteMode::Add, None)
            .await?;
        setup.check_flag(&am, WriteMode::Add)?;
        // Before the validation, as the key can be unique or a foreign key.
        self.fill_key(&guard.dome, &mut am)?;
        let mut errors = self.validate(&guard.dome, None, &am, known).await?;
        setup.stamp(&mut am, ChangeKind::Add)?;
        self.check_unique(&setup, None, &am, &mut errors).await?;
        errors.into_result()?;
        let conn = self.ctx.repo_conn()?;
        let given_key = given_auto_increment::<D>(&am);
        if let Some(key @ (RowId::Int(..0) | RowId::Int32(..0))) = &given_key
            && !conn.support_returning()
        {
            return Err(key_not_kept::<D>(key));
        }
        let left_out = left_out::<E>(&am, WriteMode::Add);
        // `ActiveModelTrait::insert`, with the errors of its hooks apart from those of the write.
        let am = ActiveModelBehavior::before_save(am, &conn, true).await?;
        let model = self
            .ctx
            .written(E::insert(am).exec_with_returning(&conn).await)?;
        let model = <E::ActiveModel as ActiveModelBehavior>::after_save(model, &conn, true).await?;
        if let Some(key) = &given_key
            && row_id_of(&model, primary_column::<D>()).as_ref() != Some(key)
        {
            return Err(key_not_kept::<D>(key));
        }
        self.check_filled_references(None, &model, &left_out, known)
            .await?;
        self.finish(&guard.dome, Written::Added(&model)).await?;
        Ok(model)
    }

    // `Conflict` if the row does not meet `condition`. Returns the current row, without calling the
    // hooks or the validation, if no value differs from it.
    pub(crate) async fn update_row(
        &self,
        id: Key<D>,
        changes: Checked<D>,
        condition: Option<Condition>,
    ) -> Result<E::Model, RepoError> {
        let Opened { guard, scope, row } = self
            .open(Action::Edit, None, id, DeletedRows::Without)
            .await?;
        let only_if = condition.map(|condition| OnlyIf { scope, condition });
        self.write_changes(guard, row, changes, only_if).await
    }

    // `update_row` of a row an association operation chose when the columns of `expected` had those
    // values, compared like in `remove_member`.
    pub(crate) async fn update_member(
        &self,
        id: Key<D>,
        changes: Checked<D>,
        expected: &[(E::Column, RowId)],
        left: impl FnOnce() -> RepoError,
    ) -> Result<E::Model, RepoError> {
        let Opened { guard, row, .. } = self
            .open(Action::Edit, None, id, DeletedRows::Without)
            .await?;
        require_member(&row, expected, left)?;
        self.write_changes(guard, row, changes, None).await
    }

    // The rest of `update_row`. `guard` and `before` come from `open` for `Action::Edit`.
    pub(in crate::repo) async fn write_changes(
        &self,
        guard: Guard<D>,
        mut before: E::Model,
        changes: Checked<D>,
        only_if: Option<OnlyIf>,
    ) -> Result<E::Model, RepoError> {
        let Parts { am, setup, .. } = changes.into_parts();
        let access = guard.column_access(self.ctx).await?;
        // On the full input: an unwritable column is refused even with its current value.
        check_writable::<D>(&access, &am, &[], WriteMode::Edit)?;
        let not_deleted = setup.not_deleted();
        let (condition, missing) = match only_if {
            // Checked again by the UPDATE; here, a conflict that is already known is returned before
            // the hooks and the validation run. The row may have changed since it was read, so the
            // values are compared with the one that met the condition.
            Some(OnlyIf { scope, condition }) => {
                before = self
                    .read_row(key_of::<D>(&before)?, scope.add(condition.clone()))
                    .await?
                    .ok_or(RepoError::Conflict)?;
                // `condition` can be an `any`, which must not take another alternative.
                let condition = Condition::all().add(condition).add_option(not_deleted);
                (Some(condition), RepoError::Conflict)
            }
            None => (not_deleted, RepoError::NotFound),
        };
        let Some(mut am) = changes_from::<D>(&before, &am)? else {
            return Ok(before);
        };
        guard
            .dome
            .before_save(self.ctx, &mut am, WriteMode::Edit, Some(&before))
            .await?;
        // `row_access(Edit)` was evaluated for this row before the hook ran.
        for column in primary_columns::<D>() {
            if am.get(column).into_value() != Some(before.get(column)) {
                return Err(managed::<E>(column));
            }
        }
        setup.check_flag(&am, WriteMode::Edit)?;
        let mut errors = self
            .validate(&guard.dome, Some(&before), &am, &KnownRefs::default())
            .await?;
        setup.stamp(&mut am, ChangeKind::Edit)?;
        self.check_unique(&setup, Some(&before), &am, &mut errors)
            .await?;
        errors.into_result()?;
        let Updated { row, written } = self
            .write_update(&before, am, condition)
            .await?
            .ok_or(missing)?;
        if written {
            let edited = Written::Edited {
                before: &before,
                after: &row,
            };
            self.finish(&guard.dome, edited).await?;
        }
        Ok(row)
    }

    pub(super) async fn touch_row(&self, id: Key<D>) -> Result<E::Model, RepoError> {
        let setup = Setup::of::<D>(self.ctx)?;
        let Opened { row, .. } = self
            .open(Action::Edit, None, id, DeletedRows::Without)
            .await?;
        if setup.modified_column.is_none() {
            return Ok(row);
        }
        let mut am = row.clone().into_active_model();
        setup.stamp(&mut am, ChangeKind::Edit)?;
        let updated = self.write_update(&row, am, setup.not_deleted()).await?;
        Ok(updated.ok_or(RepoError::NotFound)?.row)
    }

    // `ActiveModelTrait::update` of the row `before`, with `condition` added to the `WHERE`. `None`
    // if no row was found.
    //
    // Then checks the foreign keys that `am` leaves out and that changed, as the DB may compute
    // them: those with a belongsTo must refer to rows that the caller may choose.
    pub(super) async fn write_update(
        &self,
        before: &E::Model,
        am: E::ActiveModel,
        condition: Option<Condition>,
    ) -> Result<Option<Updated<E::Model>>, RepoError> {
        // Before the hook of SeaORM, as no check has seen what that one sets.
        let left_out = left_out::<E>(&am, WriteMode::Edit);
        let conn = self.ctx.repo_conn()?;
        let am = ActiveModelBehavior::before_save(am, &conn, false).await?;
        let id = am.get_primary_key_value();
        let mut update = E::update(am).validate()?;
        if let Some(condition) = &condition {
            update = update.filter(condition.clone());
        }
        let written = !update.as_query().get_values().is_empty();
        let model = if written {
            match update.exec(&conn).await {
                Err(DbErr::RecordNotUpdated) => return Ok(None),
                updated => self.ctx.written(updated)?,
            }
        } else {
            // The hooks left no column to set. SeaORM would then read the row by its key alone.
            let id = Key::<D>::from_value_tuple(id.ok_or(DbErr::UpdateGetPrimaryKey)?);
            let scope = Condition::all().add_option(condition);
            match self.read_row(id, scope).await? {
                Some(model) => model,
                None => return Ok(None),
            }
        };
        let row = <E::ActiveModel as ActiveModelBehavior>::after_save(model, &conn, false).await?;
        if written {
            self.check_filled_references(Some(before), &row, &left_out, &KnownRefs::default())
                .await?;
        }
        Ok(Some(Updated { row, written }))
    }

    // `required` for each column left when no key can be generated and the DB cannot AUTO_INCREMENT
    // one. What the caller or `before_save` set stays.
    fn fill_key(&self, dome: &D, am: &mut E::ActiveModel) -> Result<(), RepoError> {
        let missing = |am: &E::ActiveModel, column| matches!(am.get(column), ActiveValue::NotSet);
        if !primary_columns::<D>().any(|column| missing(am, column)) {
            return Ok(());
        }
        if let Some(new) = dome.new_key() {
            for (column, value) in key_values::<D>(new) {
                if missing(am, column) {
                    am.try_set(column, value)?;
                }
            }
            return Ok(());
        }
        if <E::PrimaryKey as PrimaryKeyTrait>::auto_increment() {
            return Ok(());
        }
        let mut errors = FieldErrors::default();
        for column in primary_columns::<D>().filter(|&column| missing(am, column)) {
            errors.add_code(
                self.ctx.registry().messages(),
                column.json_key(),
                "required",
            );
        }
        errors.into_result()
    }
}

// The key that an insert writes although the Entity leaves it to AUTO_INCREMENT. Without RETURNING,
// SeaORM reads the row back by the key that the DB reports. That can be another one: MySQL takes 0
// as "the next one", and a `BIGINT PRIMARY KEY` of SQLite is not the rowid. SeaORM reads no negative
// one, and panics on it on SQLite.
fn given_auto_increment<D: Dome>(am: &ActiveModelOf<D>) -> Option<RowId> {
    if !<<D::Entity as EntityTrait>::PrimaryKey as PrimaryKeyTrait>::auto_increment() {
        return None;
    }
    let key = am.get(primary_column::<D>());
    if !is_written(&key, WriteMode::Add) {
        return None;
    }
    key.into_value().and_then(row_id_of_value)
}

// The columns that a save does not write, whose values the database may choose.
fn left_out<E: EntityTrait>(am: &E::ActiveModel, mode: WriteMode) -> Vec<E::Column>
where
    E::ActiveModel: ActiveModelTrait<Entity = E>,
{
    E::Column::iter()
        .filter(|&column| !is_written(&am.get(column), mode))
        .collect()
}

fn key_not_kept<D: Dome>(key: &RowId) -> RepoError {
    RepoError::usage(format!(
        "{}: the row cannot be saved with the key {key} and read back, as the Entity leaves the key \
         to AUTO_INCREMENT; write auto_increment = false on the primary key if the application gives \
         the keys",
        <D as Dome>::dome_name()
    ))
}

// A save with a row before it is an update.
pub(super) fn write_mode<M>(before: Option<&M>) -> WriteMode {
    match before {
        Some(_) => WriteMode::Edit,
        None => WriteMode::Add,
    }
}

// The primary key needs no permission, and neither do `keys`, the foreign keys that an association
// operation set.
fn check_writable<D: Dome>(
    access: &ColumnAccess<D::Entity>,
    am: &ActiveModelOf<D>,
    keys: &[ColumnOf<D>],
    mode: WriteMode,
) -> Result<(), RepoError> {
    for column in ColumnOf::<D>::iter() {
        let is_key = is_primary::<D>(column) || keys.iter().any(|&key| same_column(key, column));
        if !is_key && is_written(&am.get(column), mode) && !access.can_write(column) {
            return Err(RepoError::Forbidden);
        }
    }
    Ok(())
}

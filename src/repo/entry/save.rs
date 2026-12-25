//! Single-row insert and update through the registered Dome. The caller holds the transaction and
//! rolls it back on `Err`.

use std::collections::HashSet;

use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ActiveValue, Condition, DbErr, EntityTrait, IdenStatic,
    IntoActiveModel, Iterable, ModelTrait, PrimaryKeyTrait, QueryFilter,
};

use super::notify::Written;
use super::setup::{Checked, Parts, Setup, is_written};
use super::{Repo, key_of};
use crate::dome::{Dome, DomeEntity};
use crate::field_kind::Conversion;
use crate::key::{Key, RowId};
use crate::marshal::{WriteMode, fill_defaults};
use crate::observer::ChangeKind;
use crate::policy::{Action, ColumnAccess};
use crate::repo::RepoError;
use crate::repo::guard::{DeletedRows, Guard, authorize};
use crate::row::changes_from;

// References the caller has already checked, which an insert does not check again: the name of a
// belongsTo and the value of its foreign key.
pub(crate) type KnownRefs = HashSet<(&'static str, RowId)>;

// What `update_if` adds to an update.
struct OnlyIf {
    // The conditions under which the row was read.
    scope: Condition,
    // The condition of the caller.
    condition: Condition,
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
            mut keys,
        } = row.into_parts();
        let guard = authorize::<D>(self.ctx, Action::Add).await?;
        let access = guard.column_access(self.ctx).await?;
        keys.push(setup.pk);
        check_writable::<E>(&access, &am, &keys, WriteMode::Add)?;
        let registry = self.ctx.registry();
        fill_defaults::<E>(
            &registry.registered_meta::<D>()?.fields,
            &mut am,
            |f| access.can_write_named(f.name),
            Conversion {
                messages: registry.messages(),
                backend: self.ctx.backend(),
            },
        )?
        .into_result()?;
        guard
            .dome
            .before_save(self.ctx, &mut am, WriteMode::Add, None)
            .await?;
        setup.check_flag(&am, WriteMode::Add)?;
        // Before the validation, as the key can be unique or a foreign key.
        self.fill_key(&guard.dome, &mut am, setup.pk)?;
        let mut errors = self.validate(&guard.dome, None, &am, known).await?;
        setup.stamp(&mut am, ChangeKind::Add)?;
        self.check_unique(&setup, None, &am, &mut errors).await?;
        errors.into_result()?;
        let model = am.insert(&self.ctx.repo_conn().await?).await?;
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
        let (guard, scope, before) = self
            .open_within(Action::Edit, None, id, DeletedRows::Without)
            .await?;
        let only_if = condition.map(|condition| OnlyIf { scope, condition });
        self.update_read(guard, before, changes, only_if).await
    }

    // The rest of `update_row`, for a row that `open` read for an edit.
    pub(in crate::repo) async fn update_opened(
        &self,
        (guard, before): (Guard<D>, E::Model),
        changes: Checked<D>,
    ) -> Result<E::Model, RepoError> {
        self.update_read(guard, before, changes, None).await
    }

    async fn update_read(
        &self,
        guard: Guard<D>,
        mut before: E::Model,
        changes: Checked<D>,
        only_if: Option<OnlyIf>,
    ) -> Result<E::Model, RepoError> {
        let Parts { am, setup, .. } = changes.into_parts();
        let access = guard.column_access(self.ctx).await?;
        // On the full input: an unwritable column is refused even with its current value.
        check_writable::<E>(&access, &am, &[setup.pk], WriteMode::Edit)?;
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
        let Some(mut am) = changes_from::<D>(&before, &am) else {
            return Ok(before);
        };
        guard
            .dome
            .before_save(self.ctx, &mut am, WriteMode::Edit, Some(&before))
            .await?;
        // `row_access(Edit)` was evaluated for this row before the hook ran.
        if am.get(setup.pk).into_value() != Some(before.get(setup.pk)) {
            return Err(RepoError::ManagedColumn(setup.pk.as_str().to_string()));
        }
        setup.check_flag(&am, WriteMode::Edit)?;
        let mut errors = self
            .validate(&guard.dome, Some(&before), &am, &KnownRefs::default())
            .await?;
        setup.stamp(&mut am, ChangeKind::Edit)?;
        self.check_unique(&setup, Some(&before), &am, &mut errors)
            .await?;
        errors.into_result()?;
        let after = self.write_update(am, condition).await?.ok_or(missing)?;
        let written = Written::Edited {
            before: &before,
            after: &after,
        };
        self.finish(&guard.dome, written).await?;
        Ok(after)
    }

    pub(super) async fn touch_row(&self, id: Key<D>) -> Result<E::Model, RepoError> {
        let setup = Setup::of::<D>(self.ctx)?;
        let (_, before) = self
            .open(Action::Edit, None, id, DeletedRows::Without)
            .await?;
        if setup.modified_column.is_none() {
            return Ok(before);
        }
        let mut am = before.into_active_model();
        setup.stamp(&mut am, ChangeKind::Edit)?;
        self.write_update(am, setup.not_deleted())
            .await?
            .ok_or(RepoError::NotFound)
    }

    // `ActiveModelTrait::update` with `condition` added to the `WHERE`. `None` if no row was found.
    pub(super) async fn write_update(
        &self,
        am: E::ActiveModel,
        condition: Option<Condition>,
    ) -> Result<Option<E::Model>, RepoError> {
        let conn = self.ctx.repo_conn().await?;
        let am = ActiveModelBehavior::before_save(am, &conn, false).await?;
        let mut update = E::update(am).validate()?;
        if let Some(condition) = condition {
            update = update.filter(condition);
        }
        let model = match update.exec(&conn).await {
            // `RecordNotFound` when the hooks left no column to set: the row is then only read.
            Err(DbErr::RecordNotUpdated | DbErr::RecordNotFound(_)) => return Ok(None),
            updated => updated?,
        };
        let model =
            <E::ActiveModel as ActiveModelBehavior>::after_save(model, &conn, false).await?;
        Ok(Some(model))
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
}

// A save with a row before it is an update.
pub(super) fn write_mode<M>(before: Option<&M>) -> WriteMode {
    match before {
        Some(_) => WriteMode::Edit,
        None => WriteMode::Add,
    }
}

// `keys` need no permission.
fn check_writable<E: EntityTrait>(
    access: &ColumnAccess<E>,
    am: &E::ActiveModel,
    keys: &[E::Column],
    mode: WriteMode,
) -> Result<(), RepoError> {
    for column in E::Column::iter() {
        let is_key = keys.iter().any(|key| key.as_str() == column.as_str());
        if !is_key && is_written(&am.get(column), mode) && !access.can_write(column) {
            return Err(RepoError::Forbidden);
        }
    }
    Ok(())
}

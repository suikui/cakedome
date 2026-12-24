//! What a write settles without the DB: the columns the settings of the table name, and the input
//! checked against them.

use sea_orm::sea_query::ValueType;
use sea_orm::{ActiveModelTrait, ActiveValue, EntityTrait, IdenStatic, Value};

use crate::clock;
use crate::context::Context;
use crate::dome::{Dome, DomeEntity};
use crate::key::Key;
use crate::marshal::WriteMode;
use crate::meta::{column_named, resolve_uniques, soft_delete_column};
use crate::observer::ChangeKind;
use crate::repo::RepoError;
use crate::repo::guard::registered_dome;
use crate::row::{ActiveModelOf, ColumnOf, primary_column};

/// The columns that the settings of a table name.
pub(super) struct Setup<E: EntityTrait> {
    pub(super) pk: E::Column,
    pub(super) uniques: Vec<Vec<E::Column>>,
    pub(super) soft_delete_column: Option<E::Column>,
    pub(super) modified_column: Option<E::Column>,
    created_column: Option<E::Column>,
}

impl<E: DomeEntity> Setup<E> {
    pub(super) fn of<D: Dome<Entity = E>>(ctx: &Context) -> Result<Self, RepoError> {
        registered_dome::<D>(ctx)?;
        let meta = ctx.registry().registered_meta::<D>()?;
        Ok(Self {
            pk: primary_column::<D>(),
            uniques: resolve_uniques::<E>(&meta.uniques)?,
            soft_delete_column: soft_delete_column::<E>(meta)?,
            modified_column: meta.modified_column.and_then(column_named::<E>),
            created_column: meta.created_column.and_then(column_named::<E>),
        })
    }

    // The columns a caller cannot write.
    fn managed(&self) -> impl Iterator<Item = E::Column> {
        [
            self.created_column,
            self.modified_column,
            self.soft_delete_column,
        ]
        .into_iter()
        .flatten()
    }

    // Run right after `before_save`. The hook may set `created` and `modified`, but not the soft
    // delete flag.
    pub(super) fn check_hook_changes(
        &self,
        am: &E::ActiveModel,
        mode: WriteMode,
    ) -> Result<(), RepoError> {
        check_not_written::<E>(self.soft_delete_column, am, mode)
    }

    // Sets the columns the write itself fills: the times, unless a hook wrote them, and the soft
    // delete flag.
    pub(super) fn stamp(&self, am: &mut E::ActiveModel, kind: ChangeKind) -> Result<(), RepoError> {
        let (mode, active) = match kind {
            ChangeKind::Add => (WriteMode::Add, Some(true)),
            ChangeKind::Edit => (WriteMode::Edit, None),
            ChangeKind::Delete => (WriteMode::Edit, Some(false)),
            ChangeKind::Restore => (WriteMode::Edit, Some(true)),
        };
        let created = self.created_column.filter(|_| mode == WriteMode::Add);
        let now = Value::from(clock::now());
        for column in [created, self.modified_column].into_iter().flatten() {
            if !is_written(&am.get(column), mode) {
                am.try_set(column, now.clone())?;
            }
        }
        if let (Some(flag), Some(active)) = (self.soft_delete_column, active) {
            am.try_set(flag, Value::from(active))?;
        }
        Ok(())
    }
}

/// The input of an insert or an update, without the columns that cakedome sets. Only `new` makes
/// one, so that such a mistake is refused before the write begins.
pub(crate) struct Checked<D: Dome> {
    am: ActiveModelOf<D>,
    setup: Setup<D::Entity>,
}

impl<D: Dome> Checked<D> {
    pub(crate) fn new(
        ctx: &Context,
        am: ActiveModelOf<D>,
        mode: WriteMode,
    ) -> Result<Self, RepoError> {
        let setup = Setup::of::<D>(ctx)?;
        check_not_written::<D::Entity>(setup.managed(), &am, mode)?;
        Ok(Self { am, setup })
    }

    /// The primary key given, which names the row to update.
    pub(super) fn key(&self) -> Result<Key<D>, RepoError> {
        let value = self
            .am
            .get(self.setup.pk)
            .into_value()
            .ok_or_else(|| RepoError::usage("the primary key is not set"))?;
        <Key<D> as ValueType>::try_from(value).map_err(|e| RepoError::usage(e.to_string()))
    }

    /// A row is updated under the key the caller named, so another key in the input is refused.
    pub(crate) fn check_key(&self, id: &Key<D>) -> Result<(), RepoError> {
        let given = self.am.get(self.setup.pk).into_value();
        if given.is_some_and(|given| given != id.clone().into()) {
            return Err(managed::<D::Entity>(self.setup.pk));
        }
        Ok(())
    }

    /// Sets a column whose value the operation finds only after the checks, such as the foreign key
    /// of a child.
    pub(crate) fn set(&mut self, column: ColumnOf<D>, value: Value) -> Result<(), RepoError> {
        if self.setup.managed().any(|c| c.as_str() == column.as_str()) {
            return Err(managed::<D::Entity>(column));
        }
        Ok(self.am.try_set(column, value)?)
    }

    pub(super) fn into_parts(self) -> (ActiveModelOf<D>, Setup<D::Entity>) {
        (self.am, self.setup)
    }
}

fn check_not_written<E: EntityTrait>(
    columns: impl IntoIterator<Item = E::Column>,
    am: &E::ActiveModel,
    mode: WriteMode,
) -> Result<(), RepoError> {
    match columns.into_iter().find(|c| is_written(&am.get(*c), mode)) {
        Some(column) => Err(managed::<E>(column)),
        None => Ok(()),
    }
}

fn managed<E: EntityTrait>(column: E::Column) -> RepoError {
    RepoError::ManagedColumn(column.as_str().to_string())
}

// SeaORM writes `Set` and `Unchanged` on insert, but only `Set` on update.
pub(super) fn is_written(value: &ActiveValue<Value>, mode: WriteMode) -> bool {
    match value {
        ActiveValue::Set(_) => true,
        ActiveValue::Unchanged(_) => mode == WriteMode::Add,
        ActiveValue::NotSet => false,
    }
}

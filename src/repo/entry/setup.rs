//! What a write settles without the DB: the columns the settings of the table name, and the input
//! checked against them.

use chrono::{DateTime, Utc};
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

    // Only `delete` and `restore` change the soft delete flag. Checked for the caller's input and
    // again after `before_save`.
    pub(super) fn check_flag(&self, am: &E::ActiveModel, mode: WriteMode) -> Result<(), RepoError> {
        match self.soft_delete_column {
            Some(flag) if is_written(&am.get(flag), mode) => Err(managed::<E>(flag)),
            _ => Ok(()),
        }
    }

    // Sets the columns the write itself fills: the times, of which one that the caller or a hook
    // wrote is only cut to microseconds, and the soft delete flag.
    pub(super) fn stamp(&self, am: &mut E::ActiveModel, kind: ChangeKind) -> Result<(), RepoError> {
        let (mode, active) = match kind {
            ChangeKind::Add => (WriteMode::Add, Some(true)),
            ChangeKind::Edit => (WriteMode::Edit, None),
            ChangeKind::Delete => (WriteMode::Edit, Some(false)),
            ChangeKind::Restore => (WriteMode::Edit, Some(true)),
        };
        let now = clock::now();
        for (column, fills) in [
            (self.created_column, mode == WriteMode::Add),
            (self.modified_column, true),
        ] {
            let Some(column) = column else { continue };
            let given = am.get(column);
            let time = if is_written(&given, mode) {
                time_of(given).map(clock::to_micros)
            } else {
                fills.then_some(now)
            };
            if let Some(time) = time {
                am.try_set(column, Value::from(time))?;
            }
        }
        if let (Some(flag), Some(active)) = (self.soft_delete_column, active) {
            am.try_set(flag, Value::from(active))?;
        }
        Ok(())
    }
}

/// The input of an insert or an update, without the soft delete flag. Only `new` makes one, so that
/// such a mistake is refused before the write begins.
pub(crate) struct Checked<D: Dome> {
    am: ActiveModelOf<D>,
    setup: Setup<D::Entity>,
    keys: Vec<ColumnOf<D>>,
}

pub(super) struct Parts<D: Dome> {
    pub(super) am: ActiveModelOf<D>,
    pub(super) setup: Setup<D::Entity>,
    /// The foreign keys that an association operation set, which are no input of the caller.
    pub(super) keys: Vec<ColumnOf<D>>,
}

impl<D: Dome> Checked<D> {
    pub(crate) fn new(
        ctx: &Context,
        am: ActiveModelOf<D>,
        mode: WriteMode,
    ) -> Result<Self, RepoError> {
        let setup = Setup::of::<D>(ctx)?;
        setup.check_flag(&am, mode)?;
        Ok(Self {
            am,
            setup,
            keys: Vec::new(),
        })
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

    /// Sets a foreign key for an association operation. An insert does not ask whether the caller may
    /// write that column.
    pub(crate) fn set_key(&mut self, column: ColumnOf<D>, value: Value) -> Result<(), RepoError> {
        self.am.try_set(column, value)?;
        self.keys.push(column);
        self.setup.check_flag(&self.am, WriteMode::Edit)
    }

    pub(super) fn into_parts(self) -> Parts<D> {
        let Self { am, setup, keys } = self;
        Parts { am, setup, keys }
    }
}

fn managed<E: EntityTrait>(column: E::Column) -> RepoError {
    RepoError::ManagedColumn(column.as_str().to_string())
}

fn time_of(value: ActiveValue<Value>) -> Option<DateTime<Utc>> {
    <Option<DateTime<Utc>> as ValueType>::try_from(value.into_value()?).ok()?
}

// SeaORM writes `Set` and `Unchanged` on insert, but only `Set` on update.
pub(super) fn is_written(value: &ActiveValue<Value>, mode: WriteMode) -> bool {
    match value {
        ActiveValue::Set(_) => true,
        ActiveValue::Unchanged(_) => mode == WriteMode::Add,
        ActiveValue::NotSet => false,
    }
}

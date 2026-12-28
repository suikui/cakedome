//! What a write settles without the DB: the columns the settings of the table name, and the input
//! checked against them.

use sea_orm::{
    ActiveModelTrait, ActiveValue, Condition, EntityTrait, IdenStatic, Iterable, ModelTrait, Value,
};

use crate::clock;
use crate::context::Context;
use crate::dome::{Dome, DomeEntity};
use crate::key::Key;
use crate::marshal::WriteMode;
use crate::meta::{SoftDeleteFlag, column_named, resolve_uniques, soft_delete_flag};
use crate::observer::ChangeKind;
use crate::repo::RepoError;
use crate::row::{ActiveModelOf, ColumnOf, is_primary, key_values};

/// The columns that the settings of a table name.
pub(super) struct Setup<E: EntityTrait> {
    pub(super) uniques: Vec<Vec<E::Column>>,
    pub(super) soft_delete_flag: Option<SoftDeleteFlag<E::Column>>,
    pub(super) modified_column: Option<E::Column>,
    created_column: Option<E::Column>,
}

impl<E: DomeEntity> Setup<E> {
    pub(super) fn of<D: Dome<Entity = E>>(ctx: &Context) -> Result<Self, RepoError> {
        let meta = ctx.registry().registered_meta::<D>()?;
        Ok(Self {
            uniques: resolve_uniques::<E>(&meta.uniques),
            soft_delete_flag: soft_delete_flag::<E>(meta)?,
            modified_column: meta.modified_column.and_then(column_named::<E>),
            created_column: meta.created_column.and_then(column_named::<E>),
        })
    }

    // For the `WHERE` of a write, as another transaction may have soft-deleted the row since it was
    // read.
    pub(super) fn not_deleted(&self) -> Option<Condition> {
        self.soft_delete_flag
            .as_ref()
            .map(|flag| Condition::all().add(flag.is_active()))
    }

    // Only `delete` and `restore` change the soft delete flag, so a save can only give the value of a
    // row that is not deleted. Checked for the caller's input and again after `before_save`.
    pub(super) fn check_flag(&self, am: &E::ActiveModel, mode: WriteMode) -> Result<(), RepoError> {
        let Some(flag) = &self.soft_delete_flag else {
            return Ok(());
        };
        let given = am.get(flag.column);
        if is_written(&given, mode) && given.into_value() != Some(flag.active_value()) {
            return Err(managed::<E>(flag.column));
        }
        Ok(())
    }

    // Sets the columns the write itself fills: the times, of which one that the caller or a hook
    // wrote is only cut to microseconds, and the soft delete flag.
    pub(super) fn stamp(&self, am: &mut E::ActiveModel, kind: ChangeKind) -> Result<(), RepoError> {
        let mode = match kind {
            ChangeKind::Add => WriteMode::Add,
            ChangeKind::Edit | ChangeKind::Delete | ChangeKind::Restore => WriteMode::Edit,
        };
        let now = clock::now();
        for (column, fills) in [
            (self.created_column, mode == WriteMode::Add),
            (self.modified_column, true),
        ] {
            let Some(column) = column else { continue };
            let given = am.get(column);
            let time = if is_written(&given, mode) {
                given.into_value().and_then(clock::to_micros)
            } else {
                fills.then(|| clock::value_for(&E::Model::get_value_type(column), now))
            };
            if let Some(time) = time {
                am.try_set(column, time)?;
            }
        }
        if let Some(flag) = &self.soft_delete_flag {
            match kind {
                ChangeKind::Add | ChangeKind::Restore => {
                    am.try_set(flag.column, flag.active_value())?;
                }
                ChangeKind::Delete => am.try_set(flag.column, flag.deleted_value(now))?,
                ChangeKind::Edit => {}
            }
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
        mut am: ActiveModelOf<D>,
        mode: WriteMode,
    ) -> Result<Self, RepoError> {
        let setup = Setup::of::<D>(ctx)?;
        setup.check_flag(&am, mode)?;
        if let Some(flag) = &setup.soft_delete_flag {
            // The caller may give it without the permission to write it.
            am.not_set(flag.column);
        }
        Ok(Self {
            am,
            setup,
            keys: Vec::new(),
        })
    }

    /// A row is updated under the key the caller named, so another key in the input is refused.
    pub(crate) fn check_key(&self, id: &Key<D>) -> Result<(), RepoError> {
        for (column, value) in key_values::<D>(id.clone()) {
            let given = self.am.get(column).into_value();
            if given.is_some_and(|given| given != value) {
                return Err(managed::<D::Entity>(column));
            }
        }
        Ok(())
    }

    /// Whether an update has a column to write: one that is `Set` and not in the primary key.
    pub(crate) fn has_changes(&self) -> bool {
        ColumnOf::<D>::iter()
            .filter(|c| !is_primary::<D>(*c))
            .any(|c| matches!(self.am.get(c), ActiveValue::Set(_)))
    }

    /// Refuses a `Set` foreign key other than `value`, the one an association operation sets, and
    /// leaves out an equal one, which the caller may give without the permission to write it.
    pub(crate) fn agree(&mut self, column: ColumnOf<D>, value: &Value) -> Result<(), RepoError> {
        if let ActiveValue::Set(given) = self.am.get(column) {
            if given != *value {
                return Err(managed::<D::Entity>(column));
            }
            self.am.not_set(column);
        }
        Ok(())
    }

    /// Sets a foreign key for an association operation. An insert does not ask whether the caller may
    /// write that column.
    pub(crate) fn set_key(&mut self, column: ColumnOf<D>, value: Value) -> Result<(), RepoError> {
        self.am.try_set(column, value)?;
        self.keys.push(column);
        Ok(())
    }

    pub(super) fn into_parts(self) -> Parts<D> {
        let Self { am, setup, keys } = self;
        Parts { am, setup, keys }
    }
}

pub(super) fn managed<E: EntityTrait>(column: E::Column) -> RepoError {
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

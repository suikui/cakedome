//! The foreign keys a declaration can write, and the check of a belongsTo in a save. `pub` for the
//! hidden methods of `Association`; the module is private.

use std::fmt;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{EntityName, IdenStatic};

use crate::context::Context;
use crate::dome::Dome;
use crate::key::RowId;
use crate::repo::RepoError;
use crate::row::ColumnOf;

/// A column of a DB table, whichever of the Domes on that table names it.
#[derive(Debug, PartialEq, Eq)]
pub struct TableColumn {
    schema: Option<String>,
    table: &'static str,
    pub(crate) column: &'static str,
}

impl TableColumn {
    fn of<D: Dome>(column: ColumnOf<D>) -> Self {
        let entity = <D::Entity as Default>::default();
        Self {
            schema: entity.schema_name().map(str::to_string),
            table: entity.table_name(),
            column: column.as_str(),
        }
    }
}

impl fmt::Display for TableColumn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(schema) = &self.schema {
            write!(f, "{schema}.")?;
        }
        write!(f, "{}.{}", self.table, self.column)
    }
}

/// A foreign key a declaration can write, and what it refers to.
#[derive(Debug)]
pub struct WrittenKey {
    pub(crate) foreign_key: TableColumn,
    pub(crate) target: TableColumn,
    /// The name of the Dome the declaration uses for `target`.
    pub(crate) target_dome: &'static str,
}

impl WrittenKey {
    /// `foreign_key` is a column of `F` and refers to the column `target` of `T`.
    pub(super) fn new<F: Dome, T: Dome>(foreign_key: ColumnOf<F>, target: ColumnOf<T>) -> Self {
        Self {
            foreign_key: TableColumn::of::<F>(foreign_key),
            target: TableColumn::of::<T>(target),
            target_dome: <T as Dome>::dome_name(),
        }
    }
}

/// The check of a belongsTo in a save.
#[async_trait]
pub trait ReferenceCheck: Send + Sync {
    /// The name of the association.
    fn name(&self) -> &'static str;

    /// The own foreign key column.
    fn foreign_key(&self) -> &'static str;

    /// Whether a save may point the foreign key at the row whose value is `id`: the row exists and
    /// the target Dome lets the caller view it. The `finder` of the declaration is not applied.
    async fn check_exists(&self, ctx: &Context, id: &RowId) -> Result<bool, RepoError>;
}

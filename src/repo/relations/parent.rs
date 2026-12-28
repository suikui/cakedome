//! The parent's side of one association operation: the value its children or join rows refer to,
//! and the errors under the association's name.

use sea_orm::ColumnTrait;

use crate::context::Context;
use crate::dome::Dome;
use crate::key::RowId;
use crate::marshal::FieldErrors;
use crate::messages::params;
use crate::repo::RepoError;
use crate::row::{ColumnOf, ModelOf, row_id_of};

pub(super) struct ParentKey<'a> {
    ctx: &'a Context,
    pub(super) dome: &'static str,
    pub(super) name: &'static str,
    // The JSON key of that column.
    binding_key: &'static str,
    // `None` if the column is NULL: the parent then has no children or join rows.
    pub(super) value: Option<RowId>,
}

impl<'a> ParentKey<'a> {
    // `column` is the parent's column the association `name` joins on.
    pub(super) fn of<D: Dome>(
        ctx: &'a Context,
        name: &'static str,
        parent: &ModelOf<D>,
        column: ColumnOf<D>,
    ) -> Self {
        Self {
            ctx,
            dome: <D as Dome>::dome_name(),
            name,
            binding_key: column.json_key(),
            value: row_id_of(parent, column),
        }
    }

    // NULL is `invalid` under the association's name.
    pub(super) fn require(&self) -> Result<RowId, RepoError> {
        if let Some(value) = &self.value {
            return Ok(value.clone());
        }
        let params = params([("key", self.binding_key.into())]);
        let messages = self.ctx.registry().messages();
        let message = messages.text_params("invalid.parent_key", &params);
        let mut errors = FieldErrors::default();
        errors.add_with_params(self.name, "invalid", &message, params);
        Err(RepoError::Validation(errors))
    }

    // Found just before a row is written: a hook of an earlier row moved it out of the association.
    pub(super) fn left(&self) -> RepoError {
        RepoError::usage(format!(
            "{}: association {}: a row left the association before it was written",
            self.dome, self.name
        ))
    }

    pub(super) fn error(&self, code: &'static str) -> RepoError {
        RepoError::invalid(self.ctx.registry().messages(), self.name, code)
    }
}

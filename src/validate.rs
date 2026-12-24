//! Business-rule validation, the second stage after `Repo::patch` has checked types, required and
//! length.

use sea_orm::EntityTrait;

use crate::context::Context;
use crate::marshal::WriteMode;

/// The content about to be saved, passed to `Dome::validate`.
pub struct ValidationInput<'a, E: EntityTrait> {
    pub ctx: &'a Context,
    /// Add or update.
    pub mode: WriteMode,
    /// The current row for an update; `None` for an add.
    pub before: Option<&'a E::Model>,
    /// The ActiveModel about to be written. On an update it is the whole row: the columns to write
    /// are `Set`, and those that keep their value are `Unchanged`.
    pub after: &'a E::ActiveModel,
}

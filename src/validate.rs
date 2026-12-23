//! Business-rule validation, the second stage after `marshal::from_json` has checked types,
//! required and length.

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
    /// The ActiveModel about to be written (`Set` columns are the values to write).
    pub after: &'a E::ActiveModel,
}

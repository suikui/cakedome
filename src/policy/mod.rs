//! Permission checks and the kind of operation (`Action`).

mod action;
mod columns;
pub(crate) mod resolve;

pub use action::Action;
pub use columns::{ColumnAccess, ColumnMark, ReadField, VirtualMark};

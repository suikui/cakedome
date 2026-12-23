//! Permission checks and the kind of operation (`Action`).

mod columns;
pub(crate) mod resolve;
mod table;

pub use columns::{ColumnAccess, ColumnMark, ReadField, VirtualMark};
pub use table::Action;

//! Permission checks and the kind of operation (`Action`).

mod columns;
pub(crate) mod resolve;
mod table;

pub use columns::{ColumnAccess, ColumnMark, ReadField, VirtualMark};
pub(crate) use columns::{table_readable, table_writable};
pub use table::Action;

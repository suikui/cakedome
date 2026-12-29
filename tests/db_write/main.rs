//! DB-backed cakedome tests of saves, deletes, the checks of values, hooks and transactions.
//!
//! Each test has a fresh DB. The program runs on every database, so that it is built once: see
//! `backend` for how to choose. The DB tests are in several programs, as the build of all of them in
//! one takes too much memory.

// Another of the programs uses what this one does not.
#[allow(dead_code)]
#[path = "../db_support/backend/mod.rs"]
mod backend;
#[path = "../common/mod.rs"]
mod common;
#[path = "../db_support/entities.rs"]
mod entities;
#[path = "../db_support/entity_macro.rs"]
mod entity_macro;
#[allow(dead_code)]
#[path = "../db_support/schema_view.rs"]
mod schema_view;
#[allow(dead_code)]
#[path = "../db_support/support.rs"]
mod support;

mod column_types;
mod composite_keys;
mod database_values;
mod deleted_at;
mod edge_cases;
mod error_kinds;
mod far_years;
mod generated_columns;
mod hook_integrity;
mod hook_values;
mod hook_writes;
mod hooks;
mod int_keys;
mod keys;
mod long_text;
mod naive_datetimes;
mod observers;
mod patch;
mod patch_defaults;
mod purge;
mod restore;
mod row_lock;
mod save_order;
mod self_references;
mod sqlite_only;
mod string_keys;
mod test_dbs;
mod transactions;
mod uniques;
mod unsigned_keys;
mod update_if;
mod validate;
mod value_matrix;
mod write;

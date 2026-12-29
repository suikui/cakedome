//! DB-backed cakedome tests of the operations of associations.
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
#[path = "../db_support/support.rs"]
mod support;

mod association_hooks;
mod child_order;
mod declared_keys;
mod indexed_errors;
mod join_values;
mod keys_without_null;
mod large_sets;
mod link_checks;
mod no_row_locks;
mod operation_matrix;
mod patch_associations;
mod reference_checks;
mod relation_delete;
mod relation_edit;
mod relation_links;
mod relation_membership;
mod relation_order;
mod relation_parent;
mod relation_sets;
mod relation_single;
mod same_values;
mod unordered_links;

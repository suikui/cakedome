//! DB-backed cakedome tests of reads, of rows and of their associations, of permissions and of
//! `cakedome::schema`.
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
#[allow(dead_code)]
#[path = "../db_support/schema_view.rs"]
mod schema_view;
#[allow(dead_code)]
#[path = "../db_support/support.rs"]
mod support;

mod app_flag;
mod app_user;
mod association_conditions;
mod before_find;
mod bypass;
mod check_order;
mod chunks;
mod contain;
mod default_contain;
mod deleted_flag;
mod dome_config;
mod extensions;
mod feature_pairs;
mod filter_path;
mod hidden_columns;
mod isolation;
mod json;
mod lookups;
mod mysql_only;
mod order_by_related;
mod order_columns;
mod paths;
mod permission_loops;
mod policy;
mod primary_key_names;
mod read;
mod read_targets;
mod relation_aggregates;
mod relation_queries;
mod relations;
mod schema;
mod seaorm_queries;
mod send;
mod virtual_fields;

//! DB-backed cakedome tests on in-memory SQLite, a fresh DB per test.
//! One binary keeps the build to a single pass; `db_pg` and `db_mysql` reuse these files.

#[path = "sqlite.rs"]
mod backend;
#[path = "../common/mod.rs"]
mod common;
mod entities;
mod support;

mod app_user;
mod association_conditions;
mod association_hooks;
mod before_find;
mod bypass;
mod child_order;
mod chunks;
mod contain;
mod declared_keys;
mod default_contain;
mod dome_config;
mod edge_cases;
mod extensions;
mod hidden_columns;
mod hook_integrity;
mod hooks;
mod indexed_errors;
mod keys;
mod large_sets;
mod link_checks;
mod lookups;
mod no_row_locks;
mod observers;
mod order_columns;
mod own_association;
mod patch;
mod patch_associations;
mod patch_defaults;
mod policy;
mod policy_matrix;
mod primary_key_names;
mod purge;
mod read;
mod reference_checks;
mod relation_aggregates;
mod relation_delete;
mod relation_edit;
mod relation_links;
mod relation_membership;
mod relation_order;
mod relation_parent;
mod relation_queries;
mod relation_sets;
mod relation_single;
mod relations;
mod same_values;
mod save_if;
mod save_order;
mod schema;
mod schema_view;
mod send;
mod sqlite_only;
mod string_keys;
mod transactions;
mod uniques;
mod unordered_links;
mod virtual_fields;
mod write;

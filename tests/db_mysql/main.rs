//! Runs the DB tests on MySQL, sharing `tests/db`; only the DB setup (`mysql.rs`) differs.
//! Built with the `test-mysql` feature; connects via `CAKEDOME_TEST_MYSQL_URL`.

#[path = "mysql.rs"]
mod backend;
#[path = "../common/mod.rs"]
mod common;
#[path = "../db/entities.rs"]
mod entities;
#[path = "../db/support.rs"]
mod support;

#[path = "../db/app_flag.rs"]
mod app_flag;
#[path = "../db/app_user.rs"]
mod app_user;
#[path = "../db/association_conditions.rs"]
mod association_conditions;
#[path = "../db/association_hooks.rs"]
mod association_hooks;
#[path = "../db/before_find.rs"]
mod before_find;
#[path = "../db/bypass.rs"]
mod bypass;
#[path = "../db/child_order.rs"]
mod child_order;
#[path = "../db/chunks.rs"]
mod chunks;
#[path = "../db/contain.rs"]
mod contain;
#[path = "../db/declared_keys.rs"]
mod declared_keys;
#[path = "../db/default_contain.rs"]
mod default_contain;
#[path = "../db/dome_config.rs"]
mod dome_config;
#[path = "../db/edge_cases.rs"]
mod edge_cases;
#[path = "../db/error_kinds.rs"]
mod error_kinds;
#[path = "../db/extensions.rs"]
mod extensions;
#[path = "../db/hidden_columns.rs"]
mod hidden_columns;
#[path = "../db/hook_integrity.rs"]
mod hook_integrity;
#[path = "../db/hook_values.rs"]
mod hook_values;
#[path = "../db/hooks.rs"]
mod hooks;
#[path = "../db/indexed_errors.rs"]
mod indexed_errors;
#[path = "../db/isolation.rs"]
mod isolation;
#[path = "../db/keys.rs"]
mod keys;
#[path = "../db/large_sets.rs"]
mod large_sets;
#[path = "../db/link_checks.rs"]
mod link_checks;
#[path = "../db/lookups.rs"]
mod lookups;
#[path = "../db/no_row_locks.rs"]
mod no_row_locks;
#[path = "../db/observers.rs"]
mod observers;
#[path = "../db/order_columns.rs"]
mod order_columns;
#[path = "../db/patch.rs"]
mod patch;
#[path = "../db/patch_associations.rs"]
mod patch_associations;
#[path = "../db/patch_defaults.rs"]
mod patch_defaults;
#[path = "../db/policy.rs"]
mod policy;
#[path = "../db/policy_matrix.rs"]
mod policy_matrix;
#[path = "../db/primary_key_names.rs"]
mod primary_key_names;
#[path = "../db/purge.rs"]
mod purge;
#[path = "../db/read.rs"]
mod read;
#[path = "../db/read_targets.rs"]
mod read_targets;
#[path = "../db/reference_checks.rs"]
mod reference_checks;
#[path = "../db/relation_aggregates.rs"]
mod relation_aggregates;
#[path = "../db/relation_delete.rs"]
mod relation_delete;
#[path = "../db/relation_edit.rs"]
mod relation_edit;
#[path = "../db/relation_links.rs"]
mod relation_links;
#[path = "../db/relation_membership.rs"]
mod relation_membership;
#[path = "../db/relation_order.rs"]
mod relation_order;
#[path = "../db/relation_parent.rs"]
mod relation_parent;
#[path = "../db/relation_queries.rs"]
mod relation_queries;
#[path = "../db/relation_sets.rs"]
mod relation_sets;
#[path = "../db/relation_single.rs"]
mod relation_single;
#[path = "../db/relations.rs"]
mod relations;
#[path = "../db/restore.rs"]
mod restore;
#[path = "../db_pg/row_lock.rs"]
mod row_lock;
#[path = "../db/same_values.rs"]
mod same_values;
#[path = "../db/save_if.rs"]
mod save_if;
#[path = "../db/save_order.rs"]
mod save_order;
#[path = "../db/schema.rs"]
mod schema;
#[path = "../db/schema_view.rs"]
mod schema_view;
#[path = "../db/send.rs"]
mod send;
#[path = "../db/string_keys.rs"]
mod string_keys;
#[path = "../db/transactions.rs"]
mod transactions;
#[path = "../db/uniques.rs"]
mod uniques;
#[path = "../db/unordered_links.rs"]
mod unordered_links;
#[path = "../db/virtual_fields.rs"]
mod virtual_fields;
#[path = "../db/write.rs"]
mod write;

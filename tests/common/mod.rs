//! Settings shared by cakedome tests.

#![allow(dead_code)]

use cakedome::dome::{DefaultDome, DomeConfig};
use cakedome::meta::{FieldMeta, column_named};
use cakedome::registry::{EntityMeta, Registry};
use cakedome::repo::RepoEntity;
use sea_orm::EntityTrait;
use serde_json::json;

pub fn registry() -> Registry {
    Registry::new(&[], &[])
}

/// The settings the tests' tables share, chosen by the table name and columns:
///
/// - `is_active`: the flag of an activatable table (default true) for `master_*` and `users`, else
///   the soft-delete flag.
/// - `created`, `modified` and `seq`: the creation time, update time and order columns.
/// - `master_*`: `code` is unique. `setting_*`: `seq` defaults to 0.
///
/// Call it first in `Dome::initialize`, or right after `Registry::add` for a Dome without one, so
/// that the Dome's own settings come after it.
pub fn conventions<E: EntityTrait>(t: DomeConfig<'_, E>) -> DomeConfig<'_, E> {
    let table = E::default().table_name();
    let master = table.starts_with("master_");
    let column = column_named::<E>;
    let mut t = t;
    if let Some(flag) = column("is_active") {
        t = if master || table == "users" {
            t.activatable(flag).default(flag, json!(true))
        } else {
            t.soft_delete(flag)
        };
    }
    if let Some(created) = column("created") {
        t = t.created_column(created);
    }
    if let Some(modified) = column("modified") {
        t = t.modified_column(modified);
    }
    if let Some(seq) = column("seq") {
        t = t.order_column(seq);
        if table.starts_with("setting_") {
            t = t.default(seq, json!(0));
        }
    }
    if master && let Some(code) = column("code") {
        t = t.unique([code]);
    }
    t
}

pub trait Conventions {
    /// Applies `conventions`.
    fn conventions(self) -> Self;
}

impl<E: EntityTrait> Conventions for DomeConfig<'_, E> {
    fn conventions(self) -> Self {
        conventions(self)
    }
}

/// Context without a DB (for permission-only tests; reading the DB fails).
pub fn context(identity: impl cakedome::policy::Identity) -> cakedome::Context {
    cakedome::Context::new(
        identity,
        sea_orm::DatabaseConnection::default(),
        cakedome::policy::AuthzMark::default(),
        std::sync::Arc::new(registry()),
    )
}

/// The meta of `E` registered alone with `DefaultDome` and `conventions`.
pub fn meta<E: RepoEntity>() -> EntityMeta {
    let mut r = registry();
    r.add(DefaultDome::<E>::new()).conventions();
    r.meta_of::<E>().expect("registered above").clone()
}

pub fn fields<E: RepoEntity>() -> Vec<FieldMeta> {
    meta::<E>().fields
}

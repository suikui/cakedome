//! Settings shared by cakedome tests.

#![allow(dead_code, unused_imports, unused_macros)]

use std::marker::PhantomData;

use cakedome::Context;
use cakedome::dome::DomeEntity;
use cakedome::dome::{Dome, DomeConfig};
use cakedome::key::Key;
use cakedome::marshal::FieldErrors;
use cakedome::meta::FieldMeta;
use cakedome::policy::Action;
use cakedome::registry::{EntityMeta, Registry};
use cakedome::repo::RepoError;
use sea_orm::{EntityTrait, IdenStatic, Iterable};
use serde_json::json;

pub fn registry() -> Registry {
    Registry::new()
}

/// The settings the tests' tables share, chosen by the table name and columns:
///
/// - `is_active`: an ordinary column (default true) for `master_*` and `users`, else the
///   soft-delete flag.
/// - `created`, `modified` and `seq`: the creation time, update time and order columns.
/// - `master_*`: `code` is unique. `setting_*`: `seq` defaults to 0.
///
/// Call it first in `Dome::initialize`, or right after `Registry::add` for a Dome without one, so
/// that the Dome's own settings come after it.
pub fn conventions<E: EntityTrait>(t: DomeConfig<'_, E>) -> DomeConfig<'_, E> {
    let table = E::default().table_name();
    let master = table.starts_with("master_");
    let column = |name: &str| E::Column::iter().find(|c| c.as_str() == name);
    let mut t = t;
    if let Some(flag) = column("is_active") {
        t = if master || table == "users" {
            t.default(flag, json!(true))
        } else {
            t.soft_deleted_when_false(flag)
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
pub fn context(user: User) -> Context {
    context_of(registry(), user)
}

fn context_of(registry: Registry, user: User) -> Context {
    Context::new(
        sea_orm::DatabaseConnection::default(),
        std::sync::Arc::new(registry),
    )
    .with_extension(user)
}

/// `E` registered alone with `PlainDome` and `conventions`, and verified.
pub fn registry_of<E: DomeEntity>() -> Registry {
    let mut r = registry();
    r.add(PlainDome::<E>::new()).conventions();
    r.verify();
    r
}

/// The message of the panic of `f`.
pub fn panic_message(f: impl FnOnce()) -> String {
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).expect_err("it panics");
    panic
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
        .expect("a panic with a message")
}

pub fn meta<E: DomeEntity>() -> EntityMeta {
    let r = registry_of::<E>();
    r.meta_of::<E>().expect("registered above").clone()
}

pub fn fields<E: DomeEntity>() -> Vec<FieldMeta> {
    meta::<E>().fields
}

/// The user of the tests' application, an extension of the `Context`. A permission is
/// `entity.<dome name>.<action>`, given as itself, `<prefix>.*` or `*`.
#[derive(Clone, Debug)]
pub struct User {
    permissions: Vec<String>,
}

impl User {
    pub fn new(permissions: &[&str]) -> Self {
        Self {
            permissions: permissions.iter().map(|p| p.to_string()).collect(),
        }
    }

    /// Has every permission, for batches.
    pub fn system() -> Self {
        Self::new(&["*"])
    }

    fn has(&self, permission: &str) -> bool {
        self.permissions.iter().any(|p| match p.strip_suffix('*') {
            Some(prefix) => permission.starts_with(prefix),
            None => p == permission,
        })
    }
}

pub fn user_can(ctx: &Context, permission: &str) -> bool {
    ctx.extension::<User>()
        .is_some_and(|user| user.has(permission))
}

pub fn allowed<D: Dome>(ctx: &Context, action: Action) -> bool {
    let permission = format!("entity.{}.{}", D::dome_name(), action.as_str());
    user_can(ctx, &permission)
}

/// `Dome::can` by the permissions of the `User`, also in an impl without `#[async_trait]`.
macro_rules! can_by_user {
    () => {
        fn can<'life0, 'life1, 'async_trait>(
            &'life0 self,
            ctx: &'life1 cakedome::Context,
            action: cakedome::policy::Action,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = Result<bool, cakedome::repo::RepoError>>
                    + Send
                    + 'async_trait,
            >,
        >
        where
            'life0: 'async_trait,
            'life1: 'async_trait,
            Self: 'async_trait,
        {
            Box::pin(async move { Ok($crate::common::allowed::<Self>(ctx, action)) })
        }
    };
}
pub(crate) use can_by_user;

/// The Dome of an entity that needs nothing but `can`.
pub struct PlainDome<E>(PhantomData<fn() -> E>);

impl<E> PlainDome<E> {
    pub const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<E> Default for PlainDome<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E: DomeEntity> Dome for PlainDome<E> {
    type Entity = E;

    crate::common::can_by_user!();
}

/// The columns and values of one row, as `patch` takes them.
pub fn columns(row: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    match row {
        serde_json::Value::Object(columns) => columns,
        other => panic!("not an object: {other}"),
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(future)
}

/// `Repo::patch` for a user with every permission. It reads no DB.
pub fn patch<D: Dome>(
    registry: Registry,
    id: Option<Key<D>>,
    row: serde_json::Value,
) -> Result<<D::Entity as EntityTrait>::ActiveModel, FieldErrors> {
    let ctx = context_of(registry, User::system());
    match block_on(ctx.repo::<D>().patch(id, &columns(row))) {
        Ok(am) => Ok(am),
        Err(RepoError::Validation(errors)) => Err(errors),
        Err(other) => panic!("not a validation error: {other:?}"),
    }
}

/// `Repo::to_json_one` for a user with every permission. It reads no DB.
pub fn row_json<D: Dome>(
    registry: Registry,
    row: <D::Entity as EntityTrait>::Model,
) -> serde_json::Value {
    let ctx = context_of(registry, User::system());
    block_on(ctx.repo::<D>().to_json_one(&row.into())).unwrap()
}

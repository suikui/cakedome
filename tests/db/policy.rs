//! The permission methods of `Dome` (`can`, `row_access`, `column_access`) and the save and
//! delete hooks that refuse a single row.

use crate::common::Conventions;
use crate::common::PlainDome;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use cakedome::Context;
use cakedome::dome::Dome;
use cakedome::marshal::WriteMode;
use cakedome::policy::{Action, ColumnAccess};
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, Condition, EntityTrait, PaginatorTrait};
use serde_json::json;

use crate::common::{columns, registry};
use crate::entities::customers;
use crate::support::{
    Log, context, db, insert_customer, new_customer, past, raw_customer, rename, user,
};

/// Nothing but the Entity: every operation needs `entity.customers.<action>`.
struct Plain;

impl Dome for Plain {
    type Entity = customers::Entity;

    crate::common::can_by_user!();
}

/// Rows whose name starts with `a` are in reach; `a_locked` rows refuse saves and deletes.
#[derive(Default)]
struct Guarded {
    log: Log,
}

#[async_trait]
impl Dome for Guarded {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all().add(customers::Column::Name.starts_with("a")))
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        _am: &mut customers::ActiveModel,
        _mode: WriteMode,
        before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log.push("before_save");
        if before.is_some_and(|row| row.name == "a_locked") {
            return Err(RepoError::Forbidden);
        }
        Ok(())
    }

    async fn before_delete(
        &self,
        _ctx: &Context,
        model: &customers::Model,
    ) -> Result<(), RepoError> {
        if model.name == "a_locked" {
            return Err(RepoError::Forbidden);
        }
        Ok(())
    }
}

/// Views without a permission, never deletes, and keeps the default for the rest.
struct Overridden;

#[async_trait]
impl Dome for Overridden {
    type Entity = customers::Entity;

    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        Ok(match action {
            Action::View => true,
            Action::Delete => false,
            _ => crate::common::allowed::<Self>(ctx, action),
        })
    }
}

/// Hides `email` and makes `name` read-only.
struct Columned;

#[async_trait]
impl Dome for Columned {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<customers::Entity>, RepoError> {
        Ok(ColumnAccess::all()
            .hide(customers::Column::Email)
            .read_only(customers::Column::Name))
    }
}

/// Allows an add once a customer exists, so the answer comes from the DB. Logs each call of `can`.
#[derive(Default)]
struct Granted {
    log: Log,
}

#[async_trait]
impl Dome for Granted {
    type Entity = customers::Entity;

    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        self.log.push(action.as_str());
        Ok(action != Action::Add || customers::Entity::find().count(&ctx.conn()).await? > 0)
    }
}

/// Writes the row that makes `Granted` allow an add.
async fn grant(ctx: &Context) {
    customers::ActiveModel {
        name: Set("granted".to_string()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(&ctx.conn())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_dome_with_only_an_entity_checks_the_default_permissions() {
    let db = db().await;
    let c = insert_customer(&db, "a", true).await;
    let mut r = registry();
    r.add(Plain).conventions();
    let denied = context(&db, user(&[]), r);
    let mut r = registry();
    r.add(Plain).conventions();
    let viewer = context(&db, user(&["entity.customers.view"]), r);

    let res = denied.repo::<Plain>().get(c.id).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert_eq!(viewer.repo::<Plain>().get(c.id).await.unwrap(), c);
    let res = viewer.repo::<Plain>().update(c.id, rename(c.id, "b")).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert_eq!(raw_customer(&db, c.id).await, Some(c));
}

#[tokio::test]
async fn default_dome_checks_the_default_permissions() {
    let db = db().await;
    let c = insert_customer(&db, "a", true).await;
    let mut r = registry();
    r.add(PlainDome::<customers::Entity>::new()).conventions();
    let ctx = context(&db, user(&["entity.customers.view"]), r);
    let repo = ctx.repo::<PlainDome<customers::Entity>>();

    assert_eq!(repo.find().count().await.unwrap(), 1);
    let res = repo.delete(c.id).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert_eq!(raw_customer(&db, c.id).await, Some(c));
}

#[tokio::test]
async fn an_overridden_can_replaces_the_default() {
    let db = db().await;
    let c = insert_customer(&db, "a", true).await;
    let mut r = registry();
    r.add(Overridden).conventions();
    let ctx = context(&db, user(&["entity.customers.delete"]), r);
    let repo = ctx.repo::<Overridden>();

    assert_eq!(repo.get(c.id).await.unwrap(), c);
    let res = repo.delete(c.id).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    let res = repo.update(c.id, rename(c.id, "b")).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert_eq!(raw_customer(&db, c.id).await, Some(c));
}

#[tokio::test]
async fn row_access_limits_reads_updates_and_deletes() {
    let db = db().await;
    let inside = insert_customer(&db, "a_open", true).await;
    let outside = insert_customer(&db, "b_outside", true).await;
    let mut r = registry();
    r.add(Guarded::default()).conventions();
    let ctx = context(&db, user(&["entity.customers.*"]), r);
    let repo = ctx.repo::<Guarded>();

    assert_eq!(repo.find().count().await.unwrap(), 1);
    assert_eq!(repo.find().all().await.unwrap(), vec![inside]);
    let res = repo.get(outside.id).await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    let res = repo.update(outside.id, rename(outside.id, "a_moved")).await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    let res = repo.delete(outside.id).await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    assert_eq!(raw_customer(&db, outside.id).await, Some(outside));
}

#[tokio::test]
async fn before_save_refuses_a_row() {
    let db = db().await;
    let locked = insert_customer(&db, "a_locked", true).await;
    let open = insert_customer(&db, "a_open", true).await;
    let mut r = registry();
    r.add(Guarded::default()).conventions();
    let ctx = context(&db, user(&["entity.customers.*"]), r);
    let repo = ctx.repo::<Guarded>();

    let denied = repo.update(locked.id, rename(locked.id, "a_changed")).await;
    let allowed = repo.update(open.id, rename(open.id, "a_changed")).await;

    assert!(matches!(denied, Err(RepoError::Forbidden)), "{denied:?}");
    assert_eq!(allowed.unwrap().name, "a_changed");
    assert_eq!(raw_customer(&db, locked.id).await, Some(locked));
}

#[tokio::test]
async fn before_delete_refuses_a_row() {
    let db = db().await;
    let locked = insert_customer(&db, "a_locked", true).await;
    let open = insert_customer(&db, "a_open", true).await;
    let mut r = registry();
    r.add(Guarded::default()).conventions();
    let ctx = context(&db, user(&["entity.customers.*"]), r);
    let repo = ctx.repo::<Guarded>();

    let denied = repo.delete(locked.id).await;
    repo.delete(open.id).await.unwrap();

    assert!(matches!(denied, Err(RepoError::Forbidden)), "{denied:?}");
    assert_eq!(raw_customer(&db, locked.id).await, Some(locked));
}

#[tokio::test]
async fn an_update_that_writes_nothing_skips_before_save() {
    let db = db().await;
    let locked = insert_customer(&db, "a_locked", true).await;
    let log = Log::default();
    let mut r = registry();
    r.add(Guarded { log: log.clone() }).conventions();
    let ctx = context(&db, user(&["entity.customers.*"]), r);

    let saved = ctx
        .repo::<Guarded>()
        .update(
            locked.id,
            customers::ActiveModel {
                id: Unchanged(locked.id),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(saved, locked);
    assert!(log.take().is_empty());
}

#[tokio::test]
async fn an_unchanged_patch_still_checks_row_access_and_columns() {
    let db = db().await;
    let outside = insert_customer(&db, "b_outside", true).await;
    let mut r = registry();
    r.add(Guarded::default()).conventions();
    let ctx = context(&db, user(&["entity.customers.*"]), r);
    let repo = ctx.repo::<Guarded>();
    let mut am = repo
        .patch(Some(outside.id), &columns(json!({})))
        .await
        .unwrap();
    am.name = Set(outside.name.clone());
    let result = repo.update(outside.id, am).await;
    assert!(matches!(result, Err(RepoError::NotFound)), "{result:?}");

    let c = insert_customer(&db, "a", true).await;
    let mut r = registry();
    r.add(Columned).conventions();
    let ctx = context(&db, user(&["entity.customers.*"]), r);
    let repo = ctx.repo::<Columned>();
    let mut am = repo.patch(Some(c.id), &columns(json!({}))).await.unwrap();
    am.name = Set(c.name.clone());
    let result = repo.update(c.id, am).await;
    assert!(matches!(result, Err(RepoError::Forbidden)), "{result:?}");
}

#[tokio::test]
async fn can_answers_for_each_action() {
    let db = db().await;
    let mut r = registry();
    r.add(Plain).conventions();
    let ctx = context(&db, user(&["entity.customers.view"]), r);
    let repo = ctx.repo::<Plain>();

    assert!(repo.can(Action::View).await.unwrap());
    assert!(!repo.can(Action::Edit).await.unwrap());
}

#[tokio::test]
async fn column_access_returns_the_dome_columns() {
    let db = db().await;
    let mut r = registry();
    r.add(Columned).conventions();
    let ctx = context(&db, user(&["entity.customers.*"]), r);

    let access = ctx.repo::<Columned>().column_access().await.unwrap();

    assert!(!access.can_read(customers::Column::Email));
    assert!(access.can_read(customers::Column::Name));
    assert!(!access.can_write(customers::Column::Name));
    assert!(access.can_write(customers::Column::IsActive));
}

#[tokio::test]
async fn can_and_column_access_need_a_registered_dome() {
    let db = db().await;
    let ctx = context(&db, user(&["entity.customers.*"]), registry());

    let can = ctx.repo::<Plain>().can(Action::View).await;
    let columns = ctx.repo::<Columned>().column_access().await;

    assert!(matches!(can, Err(RepoError::NotRegistered(_))), "{can:?}");
    assert!(
        matches!(columns, Err(RepoError::NotRegistered(_))),
        "{columns:?}"
    );
}

#[tokio::test]
async fn an_answer_found_in_a_transaction_goes_away_with_a_rollback() {
    let db = db().await;
    let mut r = registry();
    r.add(Granted::default()).conventions();
    let ctx = context(&db, user(&[]), r);

    for dropped in [false, true] {
        let tx = ctx.begin().await.unwrap();
        grant(&tx).await;
        assert!(tx.repo::<Granted>().can(Action::Add).await.unwrap());
        if dropped {
            drop(tx);
        } else {
            tx.rollback().await.unwrap();
        }

        let saved = ctx.repo::<Granted>().insert(new_customer("b")).await;
        assert!(matches!(saved, Err(RepoError::Forbidden)), "{saved:?}");
    }
}

#[tokio::test]
async fn an_answer_found_in_a_savepoint_goes_away_with_its_rollback() {
    let db = db().await;
    let mut r = registry();
    r.add(Granted::default()).conventions();
    let ctx = context(&db, user(&[]), r);

    let tx = ctx.begin().await.unwrap();
    let savepoint = tx.begin().await.unwrap();
    grant(&savepoint).await;
    assert!(savepoint.repo::<Granted>().can(Action::Add).await.unwrap());
    savepoint.rollback().await.unwrap();
    assert!(!tx.repo::<Granted>().can(Action::Add).await.unwrap());
}

#[tokio::test]
async fn an_answer_found_in_a_committed_savepoint_goes_away_with_the_transaction() {
    let db = db().await;
    let mut r = registry();
    r.add(Granted::default()).conventions();
    let ctx = context(&db, user(&[]), r);

    let tx = ctx.begin().await.unwrap();
    let savepoint = tx.begin().await.unwrap();
    grant(&savepoint).await;
    assert!(savepoint.repo::<Granted>().can(Action::Add).await.unwrap());
    savepoint.commit().await.unwrap();
    assert!(tx.repo::<Granted>().can(Action::Add).await.unwrap());
    tx.rollback().await.unwrap();

    assert!(!ctx.repo::<Granted>().can(Action::Add).await.unwrap());
}

#[tokio::test]
async fn answers_are_reused_across_commits() {
    let db = db().await;
    let log = Log::default();
    let mut r = registry();
    r.add(Granted { log: log.clone() }).conventions();
    let ctx = context(&db, user(&[]), r);
    grant(&ctx).await;

    // Each save outside a transaction runs in one of its own.
    ctx.repo::<Granted>()
        .insert(new_customer("b"))
        .await
        .unwrap();
    ctx.repo::<Granted>()
        .insert(new_customer("c"))
        .await
        .unwrap();
    let tx = ctx.begin().await.unwrap();
    let savepoint = tx.begin().await.unwrap();
    savepoint
        .repo::<Granted>()
        .insert(new_customer("d"))
        .await
        .unwrap();
    assert!(savepoint.repo::<Granted>().can(Action::Edit).await.unwrap());
    savepoint.commit().await.unwrap();
    tx.commit().await.unwrap();
    assert!(ctx.repo::<Granted>().can(Action::Edit).await.unwrap());

    assert_eq!(log.take(), ["add", "edit"]);
}

/// Allows everything while the flag is set.
struct Switched(Arc<AtomicBool>);

#[async_trait]
impl Dome for Switched {
    type Entity = customers::Entity;

    async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(self.0.load(Ordering::SeqCst))
    }
}

#[tokio::test]
async fn a_commit_does_not_replace_an_answer_the_outer_context_already_has() {
    let db = db().await;
    let allowed = Arc::new(AtomicBool::new(true));
    let mut r = registry();
    r.add(Switched(allowed.clone())).conventions();
    let ctx = context(&db, user(&[]), r);

    let tx = ctx.begin().await.unwrap();
    assert!(tx.repo::<Switched>().can(Action::Edit).await.unwrap());
    allowed.store(false, Ordering::SeqCst);
    assert!(!ctx.repo::<Switched>().can(Action::Edit).await.unwrap());
    tx.commit().await.unwrap();

    assert!(!ctx.repo::<Switched>().can(Action::Edit).await.unwrap());
}

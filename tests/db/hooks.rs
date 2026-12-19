//! Hook order for save/delete and transactions (post-commit hooks, rollback, savepoints).

use crate::common::Conventions;
use std::time::Duration;

use cakedome::Context;
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::policy::{EntityPolicy, TablePolicy};
use cakedome::registry::Registry;
use cakedome::repo::{Repo, RepoError};
use cakedome::validate::ValidationInput;
use sea_orm::ActiveValue::{self, Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait};
use tokio::sync::Notify;
use tokio::time::timeout;

use crate::common::registry;
use crate::entities::customers;
use crate::support::{Log, context, db, identity, insert_customer, raw_customer};

/// Records hook calls.
/// - `validate` errors on name `ng`.
/// - `before_save` derives `email` from the name.
/// - `after_save` returns `Err` on name `after_ng`, `after_delete` on name `delete_ng`.
/// - Post-commit hooks also record whether the committed row is visible through the given `ctx`.
struct Hooked {
    log: Log,
}

fn mode(mode: WriteMode) -> &'static str {
    match mode {
        WriteMode::Add => "add",
        WriteMode::Edit => "edit",
    }
}

fn name_of(am: &customers::ActiveModel) -> String {
    match &am.name {
        ActiveValue::Set(v) | ActiveValue::Unchanged(v) => v.clone(),
        ActiveValue::NotSet => "-".to_string(),
    }
}

#[async_trait]
impl Repo for Hooked {
    type Entity = customers::Entity;

    async fn before_rules(
        &self,
        _ctx: &Context,
        am: &mut customers::ActiveModel,
        m: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log
            .push(format!("before_rules:{}:{}", mode(m), name_of(am)));
        Ok(())
    }

    fn validate(&self, input: &ValidationInput<'_, customers::Entity>, errors: &mut FieldErrors) {
        let name = name_of(input.after);
        self.log
            .push(format!("validate:{}:{name}", mode(input.mode)));
        if name == "ng" {
            errors.add("name", "ng", "使えない名前");
        }
    }

    async fn after_rules(
        &self,
        _ctx: &Context,
        am: &customers::ActiveModel,
        m: WriteMode,
        _before: Option<&customers::Model>,
        _errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        self.log
            .push(format!("after_rules:{}:{}", mode(m), name_of(am)));
        Ok(())
    }

    async fn before_save(
        &self,
        ctx: &Context,
        am: &mut customers::ActiveModel,
        m: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        let name = name_of(am);
        if let Some(race) = ctx.extension::<Race>() {
            if name != race.first {
                race.second_started.notify_one();
                race.first_done.notified().await;
            } else if name == "kept" {
                race.start_second().await;
            }
        }
        self.log.push(format!("before_save:{}:{name}", mode(m)));
        am.email = Set(Some(format!("{name}@hook")));
        Ok(())
    }

    async fn after_save(
        &self,
        ctx: &Context,
        model: &customers::Model,
        m: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log
            .push(format!("after_save:{}:{}", mode(m), model.name));
        if model.name == "after_ng" {
            if let Some(race) = ctx.extension::<Race>()
                && race.first == model.name
            {
                race.start_second().await;
            }
            return Err(RepoError::Forbidden);
        }
        if model.name == "outer" {
            ctx.repo::<Self>().save(new_customer("nested")).await?;
        }
        Ok(())
    }

    async fn after_save_commit(
        &self,
        ctx: &Context,
        model: &customers::Model,
        m: WriteMode,
    ) -> Result<(), RepoError> {
        let seen = ctx.repo::<Self>().get(model.id).await.is_ok();
        self.log
            .push(format!("commit:{}:{}:{seen}", mode(m), model.name));
        Ok(())
    }

    async fn before_delete(
        &self,
        _ctx: &Context,
        model: &customers::Model,
    ) -> Result<(), RepoError> {
        self.log.push(format!("before_delete:{}", model.name));
        Ok(())
    }

    async fn after_delete(
        &self,
        _ctx: &Context,
        model: &customers::Model,
    ) -> Result<(), RepoError> {
        self.log.push(format!("after_delete:{}", model.name));
        if model.name == "delete_ng" {
            return Err(RepoError::Forbidden);
        }
        Ok(())
    }

    async fn after_delete_commit(
        &self,
        _ctx: &Context,
        model: &customers::Model,
    ) -> Result<(), RepoError> {
        self.log.push(format!("delete_commit:{}", model.name));
        Ok(())
    }
}

impl TablePolicy for Hooked {}
impl EntityPolicy for Hooked {}

fn hooked(db: &DatabaseConnection) -> (Context, Log) {
    let log = Log::default();
    let mut r: Registry = registry();
    r.add(Hooked { log: log.clone() }).conventions();
    r.verify();
    (context(db, identity(&["entity.customers.*"]), r), log)
}

fn new_customer(name: &str) -> customers::ActiveModel {
    customers::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    }
}

async fn names(db: &DatabaseConnection) -> Vec<String> {
    customers::Entity::find()
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.name)
        .collect()
}

#[tokio::test]
async fn add_runs_hooks_in_order_and_the_commit_hook_right_after() {
    let db = db().await;
    let (ctx, log) = hooked(&db);

    let saved = ctx.repo::<Hooked>().save(new_customer("a")).await.unwrap();

    assert_eq!(
        log.take(),
        [
            "before_rules:add:a",
            "validate:add:a",
            "after_rules:add:a",
            "before_save:add:a",
            "after_save:add:a",
            "commit:add:a:true",
        ]
    );
    assert_eq!(
        saved.email.as_deref(),
        Some("a@hook"),
        "values set in before_save are written too"
    );
}

#[tokio::test]
async fn edit_runs_the_same_hooks() {
    let db = db().await;
    let row = insert_customer(&db, "before", true).await;
    let (ctx, log) = hooked(&db);

    ctx.repo::<Hooked>()
        .save(customers::ActiveModel {
            id: Unchanged(row.id),
            name: Set("after".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();

    assert_eq!(
        log.take(),
        [
            "before_rules:edit:after",
            "validate:edit:after",
            "after_rules:edit:after",
            "before_save:edit:after",
            "after_save:edit:after",
            "commit:edit:after:true",
        ]
    );
}

#[tokio::test]
async fn update_runs_the_edit_hooks_of_save() {
    let db = db().await;
    let row = insert_customer(&db, "before", true).await;
    let (ctx, log) = hooked(&db);

    let saved = ctx
        .repo::<Hooked>()
        .update(row.id, new_customer("after"))
        .await
        .unwrap();

    assert_eq!(
        log.take(),
        [
            "before_rules:edit:after",
            "validate:edit:after",
            "after_rules:edit:after",
            "before_save:edit:after",
            "after_save:edit:after",
            "commit:edit:after:true",
        ]
    );
    assert_eq!(saved.id, row.id);
    assert_eq!(saved.email.as_deref(), Some("after@hook"));
}

#[tokio::test]
async fn an_unchanged_edit_runs_the_rules_but_not_the_save_hooks() {
    let db = db().await;
    let row = insert_customer(&db, "same", true).await;
    let (ctx, log) = hooked(&db);

    let saved = ctx
        .repo::<Hooked>()
        .save(customers::ActiveModel {
            id: Unchanged(row.id),
            ..Default::default()
        })
        .await
        .unwrap();

    assert_eq!(
        log.take(),
        [
            "before_rules:edit:-",
            "validate:edit:-",
            "after_rules:edit:-"
        ]
    );
    assert_eq!(saved, row);
}

#[tokio::test]
async fn validation_error_stops_before_before_save() {
    let db = db().await;
    let (ctx, log) = hooked(&db);

    let res = ctx.repo::<Hooked>().save(new_customer("ng")).await;

    match res {
        Err(RepoError::Validation(errors)) => {
            assert_eq!(errors.0["name"][0].code, "ng");
        }
        other => panic!("expected Validation: {other:?}"),
    }
    assert_eq!(
        log.take(),
        [
            "before_rules:add:ng",
            "validate:add:ng",
            "after_rules:add:ng"
        ]
    );
    assert!(names(&db).await.is_empty());
}

#[tokio::test]
async fn commit_hooks_wait_for_the_outermost_commit() {
    let db = db().await;
    let (ctx, log) = hooked(&db);

    let tx = ctx.begin().await.unwrap();
    tx.repo::<Hooked>().save(new_customer("a")).await.unwrap();
    let inner = tx.begin().await.unwrap();
    inner
        .repo::<Hooked>()
        .save(new_customer("b"))
        .await
        .unwrap();
    inner.commit().await.unwrap();
    let before_commit: Vec<String> = log
        .take()
        .into_iter()
        .filter(|e| e.starts_with("commit:"))
        .collect();
    tx.commit().await.unwrap();

    assert!(before_commit.is_empty(), "{before_commit:?}");
    assert_eq!(log.take(), ["commit:add:a:true", "commit:add:b:true"]);
    assert_eq!(names(&db).await, ["a", "b"]);
}

#[tokio::test]
async fn rollback_discards_writes_and_commit_hooks() {
    let db = db().await;
    let (ctx, log) = hooked(&db);

    let tx = ctx.begin().await.unwrap();
    tx.repo::<Hooked>().save(new_customer("a")).await.unwrap();
    tx.rollback().await.unwrap();

    assert!(log.take().iter().all(|e| !e.starts_with("commit:")));
    assert!(names(&db).await.is_empty());
}

#[tokio::test]
async fn inner_rollback_discards_only_the_savepoint() {
    let db = db().await;
    let (ctx, log) = hooked(&db);

    let tx = ctx.begin().await.unwrap();
    tx.repo::<Hooked>().save(new_customer("a")).await.unwrap();
    let inner = tx.begin().await.unwrap();
    inner
        .repo::<Hooked>()
        .save(new_customer("b"))
        .await
        .unwrap();
    inner.rollback().await.unwrap();
    log.take();
    tx.commit().await.unwrap();

    assert_eq!(log.take(), ["commit:add:a:true"]);
    assert_eq!(names(&db).await, ["a"]);
}

#[tokio::test]
async fn after_save_error_in_a_transaction_rolls_back_with_finish() {
    let db = db().await;
    let (ctx, log) = hooked(&db);

    let tx = ctx.begin().await.unwrap();
    let res = tx.repo::<Hooked>().save(new_customer("after_ng")).await;
    let res = tx.finish(res).await;

    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert!(log.take().iter().all(|e| !e.starts_with("commit:")));
    assert!(names(&db).await.is_empty());
}

#[tokio::test]
async fn an_after_save_error_outside_a_transaction_leaves_no_change() {
    let db = db().await;
    let row = insert_customer(&db, "before", true).await;
    let (ctx, log) = hooked(&db);
    let repo = ctx.repo::<Hooked>();
    let rename = || customers::ActiveModel {
        id: Unchanged(row.id),
        name: Set("after_ng".to_string()),
        ..Default::default()
    };

    let results = [
        repo.save(new_customer("after_ng")).await,
        repo.insert(new_customer("after_ng")).await,
        repo.save(rename()).await,
        repo.update(row.id, rename()).await,
        repo.update(row.id, new_customer("after_ng")).await,
        repo.save_if(rename(), customers::Column::Modified.eq(row.modified))
            .await,
    ];

    for res in &results {
        assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    }
    assert_eq!(names(&db).await, ["before"]);
    assert_eq!(raw_customer(&db, row.id).await.unwrap(), row);
    let entries = log.take();
    assert!(
        entries.iter().all(|e| !e.starts_with("commit:")),
        "{entries:?}"
    );
}

#[tokio::test]
async fn an_after_delete_error_outside_a_transaction_keeps_the_row() {
    let db = db().await;
    let row = insert_customer(&db, "delete_ng", true).await;
    let (ctx, log) = hooked(&db);
    let repo = ctx.repo::<Hooked>();

    let deleted = repo.delete(row.id).await;
    let purged = repo.purge(row.id).await;

    assert!(matches!(deleted, Err(RepoError::Forbidden)), "{deleted:?}");
    assert!(matches!(purged, Err(RepoError::Forbidden)), "{purged:?}");
    assert_eq!(raw_customer(&db, row.id).await.unwrap(), row);
    let entries = log.take();
    assert!(
        entries.iter().all(|e| !e.starts_with("delete_commit:")),
        "{entries:?}"
    );
}

#[tokio::test]
async fn a_failed_save_inside_a_transaction_rolls_back_only_itself() {
    let db = db().await;
    let (ctx, log) = hooked(&db);

    let tx = ctx.begin().await.unwrap();
    let repo = tx.repo::<Hooked>();
    repo.save(new_customer("kept")).await.unwrap();
    let failed = repo.save(new_customer("after_ng")).await;
    tx.commit().await.unwrap();

    assert!(matches!(failed, Err(RepoError::Forbidden)), "{failed:?}");
    assert_eq!(names(&db).await, ["kept"]);
    let commits: Vec<String> = log
        .take()
        .into_iter()
        .filter(|e| e.starts_with("commit:"))
        .collect();
    assert_eq!(commits, ["commit:add:kept:true"]);
}

/// Try to open the second savepoint before the first rolls back (after its INSERT)
/// or commits (before its INSERT). A serialized second save waits outside the hook.
#[derive(Default)]
struct Race {
    first: &'static str,
    ready: Notify,
    second_started: Notify,
    first_done: Notify,
}

impl Race {
    async fn start_second(&self) {
        self.ready.notify_one();
        let _ = timeout(Duration::from_millis(200), self.second_started.notified()).await;
    }
}

async fn overlapping_saves(first: &'static str, second: &'static str) {
    let db = db().await;
    let (ctx, log) = hooked(&db);
    let ctx = ctx.with_extension(Race {
        first,
        ..Race::default()
    });
    let race = ctx.extension::<Race>().unwrap();
    let tx = ctx.begin().await.unwrap();
    let repo = tx.repo::<Hooked>();
    let (a, b) = tokio::join!(
        async {
            let result = repo.save(new_customer(first)).await;
            race.first_done.notify_one();
            result
        },
        async {
            race.ready.notified().await;
            repo.save(new_customer(second)).await
        }
    );
    let (kept, failed) = if first == "kept" { (a, b) } else { (b, a) };
    assert_eq!(kept.unwrap().name, "kept");
    assert!(matches!(failed, Err(RepoError::Forbidden)));
    assert!(log.take().iter().all(|e| !e.starts_with("commit:")));
    tx.commit().await.unwrap();
    assert_eq!(names(&db).await, ["kept"]);
    assert_eq!(log.take(), ["commit:add:kept:true"]);
}

#[tokio::test]
async fn overlapping_saves_do_not_commit_a_failed_insert() {
    overlapping_saves("after_ng", "kept").await;
}

#[tokio::test]
async fn overlapping_saves_do_not_undo_a_successful_insert() {
    overlapping_saves("kept", "after_ng").await;
}

#[tokio::test]
async fn a_touch_is_not_undone_by_an_overlapping_save_that_fails() {
    let db = db().await;
    let row = insert_customer(&db, "touched", true).await;
    let (ctx, _) = hooked(&db);
    let ctx = ctx.with_extension(Race {
        first: "after_ng",
        ..Race::default()
    });
    let race = ctx.extension::<Race>().unwrap();
    let tx = ctx.begin().await.unwrap();
    let repo = tx.repo::<Hooked>();
    let (failed, touched) = tokio::join!(repo.save(new_customer("after_ng")), async {
        race.ready.notified().await;
        repo.touch(row.id).await
    });
    assert!(matches!(failed, Err(RepoError::Forbidden)), "{failed:?}");
    let touched = touched.unwrap();
    tx.commit().await.unwrap();

    assert!(touched.modified > row.modified);
    let stored = raw_customer(&db, row.id).await.unwrap();
    assert_eq!(stored.modified, touched.modified);
}

#[tokio::test]
async fn a_save_from_a_hook_can_open_its_own_savepoint() {
    let db = db().await;
    let (ctx, log) = hooked(&db);
    let tx = ctx.begin().await.unwrap();
    let repo = tx.repo::<Hooked>();
    timeout(Duration::from_secs(5), repo.save(new_customer("outer")))
        .await
        .unwrap()
        .unwrap();
    assert!(log.take().iter().all(|e| !e.starts_with("commit:")));
    tx.commit().await.unwrap();
    assert_eq!(
        log.take(),
        ["commit:add:nested:true", "commit:add:outer:true"]
    );
}

#[tokio::test]
async fn delete_runs_hooks_in_order() {
    let db = db().await;
    let row = insert_customer(&db, "gone", true).await;
    let (ctx, log) = hooked(&db);

    ctx.repo::<Hooked>().delete(row.id).await.unwrap();

    assert_eq!(
        log.take(),
        [
            "before_delete:gone",
            "after_delete:gone",
            "delete_commit:gone"
        ]
    );
}

/// `before_rules` always sets the name to "hook".
struct NamingRules;

#[async_trait]
impl Repo for NamingRules {
    type Entity = customers::Entity;

    async fn before_rules(
        &self,
        _ctx: &Context,
        am: &mut customers::ActiveModel,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        am.name = Set("hook".to_string());
        Ok(())
    }
}

impl TablePolicy for NamingRules {}
impl EntityPolicy for NamingRules {}

#[tokio::test]
async fn a_before_rules_value_is_written_only_with_a_column_to_write() {
    let db = db().await;
    let c = insert_customer(&db, "initial", true).await;
    let mut r = registry();
    r.add(NamingRules).conventions();
    r.verify();
    let ctx = context(&db, identity(&["entity.customers.*"]), r);
    let repo = ctx.repo::<NamingRules>();

    let saved = repo
        .save(customers::ActiveModel {
            id: Unchanged(c.id),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(saved.name, "initial");
    assert_eq!(names(&db).await, ["initial"]);

    let saved = repo
        .save(customers::ActiveModel {
            id: Unchanged(c.id),
            email: Set(Some("new@site.org".to_string())),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(saved.name, "hook");
    assert_eq!(names(&db).await, ["hook"]);
}

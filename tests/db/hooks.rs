//! Hook order for save/delete and transactions (rollback, savepoints).

use crate::common::Conventions;
use std::time::Duration;

use cakedome::Context;
use cakedome::dome::Dome;
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use cakedome::validate::ValidationInput;
use sea_orm::ActiveValue::{self, Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait};
use tokio::sync::Notify;
use tokio::time::timeout;

use crate::common::registry;
use crate::entities::customers;
use crate::support::{Log, context, db, insert_customer, new_customer, raw_customer, user};

/// Records hook calls.
/// - `validate` errors on name `ng`.
/// - `before_save` derives `email` from the name.
/// - `after_save` returns `Err` on name `after_ng`, `after_delete` on name `delete_ng`.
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
impl Dome for Hooked {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    async fn validate(
        &self,
        input: &ValidationInput<'_, customers::Entity>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        let name = name_of(input.after);
        self.log
            .push(format!("validate:{}:{name}", mode(input.mode)));
        if name == "ng" {
            errors.add("name", "ng", "使えない名前");
        }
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
            ctx.repo::<Self>().insert(new_customer("nested")).await?;
        }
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
}

fn hooked(db: &DatabaseConnection) -> (Context, Log) {
    let log = Log::default();
    let mut r: Registry = registry();
    r.add(Hooked { log: log.clone() }).conventions();
    r.verify();
    (context(db, user(&["entity.customers.*"]), r), log)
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
async fn add_runs_hooks_in_order() {
    let db = db().await;
    let (ctx, log) = hooked(&db);

    let saved = ctx
        .repo::<Hooked>()
        .insert(new_customer("a"))
        .await
        .unwrap();

    assert_eq!(
        log.take(),
        ["before_save:add:a", "validate:add:a", "after_save:add:a"]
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
        .update(
            row.id,
            customers::ActiveModel {
                id: Unchanged(row.id),
                name: Set("after".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(
        log.take(),
        [
            "before_save:edit:after",
            "validate:edit:after",
            "after_save:edit:after",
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
            "before_save:edit:after",
            "validate:edit:after",
            "after_save:edit:after",
        ]
    );
    assert_eq!(saved.id, row.id);
    assert_eq!(saved.email.as_deref(), Some("after@hook"));
}

#[tokio::test]
async fn an_unchanged_edit_runs_neither_the_validation_nor_the_save_hooks() {
    let db = db().await;
    let row = insert_customer(&db, "same", true).await;
    let (ctx, log) = hooked(&db);

    let saved = ctx
        .repo::<Hooked>()
        .update(
            row.id,
            customers::ActiveModel {
                id: Unchanged(row.id),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert!(log.take().is_empty());
    assert_eq!(saved, row);
}

#[tokio::test]
async fn a_validation_error_after_before_save_stops_the_save() {
    let db = db().await;
    let (ctx, log) = hooked(&db);

    let res = ctx.repo::<Hooked>().insert(new_customer("ng")).await;

    match res {
        Err(RepoError::Validation(errors)) => {
            assert_eq!(errors.0["name"][0].code, "ng");
        }
        other => panic!("expected Validation: {other:?}"),
    }
    assert_eq!(log.take(), ["before_save:add:ng", "validate:add:ng"]);
    assert!(names(&db).await.is_empty());
}

#[tokio::test]
async fn rollback_discards_writes() {
    let db = db().await;
    let (ctx, _) = hooked(&db);

    let tx = ctx.begin().await.unwrap();
    tx.repo::<Hooked>().insert(new_customer("a")).await.unwrap();
    tx.rollback().await.unwrap();

    assert!(names(&db).await.is_empty());
}

#[tokio::test]
async fn inner_rollback_discards_only_the_savepoint() {
    let db = db().await;
    let (ctx, _) = hooked(&db);

    let tx = ctx.begin().await.unwrap();
    tx.repo::<Hooked>().insert(new_customer("a")).await.unwrap();
    let inner = tx.begin().await.unwrap();
    inner
        .repo::<Hooked>()
        .insert(new_customer("b"))
        .await
        .unwrap();
    inner.rollback().await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(names(&db).await, ["a"]);
}

#[tokio::test]
async fn after_save_error_in_a_transaction_rolls_back_with_finish() {
    let db = db().await;
    let (ctx, _) = hooked(&db);

    let tx = ctx.begin().await.unwrap();
    let res = tx.repo::<Hooked>().insert(new_customer("after_ng")).await;
    let res = tx.finish(res).await;

    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert!(names(&db).await.is_empty());
}

#[tokio::test]
async fn an_after_save_error_outside_a_transaction_leaves_no_change() {
    let db = db().await;
    let row = insert_customer(&db, "before", true).await;
    let (ctx, _) = hooked(&db);
    let repo = ctx.repo::<Hooked>();
    let rename = || customers::ActiveModel {
        id: Unchanged(row.id),
        name: Set("after_ng".to_string()),
        ..Default::default()
    };

    let results = [
        repo.insert(new_customer("after_ng")).await,
        repo.update(row.id, rename()).await,
        repo.update(row.id, new_customer("after_ng")).await,
        repo.update_if(
            row.id,
            rename(),
            customers::Column::Modified.eq(row.modified),
        )
        .await,
    ];

    for res in &results {
        assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    }
    assert_eq!(names(&db).await, ["before"]);
    assert_eq!(raw_customer(&db, row.id).await.unwrap(), row);
}

#[tokio::test]
async fn an_after_delete_error_outside_a_transaction_keeps_the_row() {
    let db = db().await;
    let row = insert_customer(&db, "delete_ng", true).await;
    let (ctx, _) = hooked(&db);
    let repo = ctx.repo::<Hooked>();

    let deleted = repo.delete(row.id).await;
    let purged = repo.purge(row.id).await;

    assert!(matches!(deleted, Err(RepoError::Forbidden)), "{deleted:?}");
    assert!(matches!(purged, Err(RepoError::Forbidden)), "{purged:?}");
    assert_eq!(raw_customer(&db, row.id).await.unwrap(), row);
}

#[tokio::test]
async fn a_failed_save_fails_the_transaction_it_is_in() {
    for name in ["ng", "after_ng"] {
        let db = db().await;
        let (ctx, _) = hooked(&db);
        let tx = ctx.begin().await.unwrap();
        let repo = tx.repo::<Hooked>();
        repo.insert(new_customer("a")).await.unwrap();

        assert!(repo.insert(new_customer(name)).await.is_err());

        assert!(repo.insert(new_customer("later")).await.is_err());
        assert!(tx.commit().await.is_err());
        assert!(names(&db).await.is_empty());
    }
}

#[tokio::test]
async fn a_failed_save_in_a_savepoint_can_be_left_out() {
    let db = db().await;
    let (ctx, _) = hooked(&db);

    let tx = ctx.begin().await.unwrap();
    for name in ["a", "ng", "after_ng", "b"] {
        let savepoint = tx.begin().await.unwrap();
        let saved = savepoint.repo::<Hooked>().insert(new_customer(name)).await;
        let saved = savepoint.finish(saved).await;
        assert_eq!(saved.is_ok(), name.len() == 1, "{name}: {saved:?}");
    }
    tx.commit().await.unwrap();

    assert_eq!(names(&db).await, ["a", "b"]);
}

/// Starts a second operation while the first save is running: after its INSERT if it fails, before
/// its INSERT otherwise. The second one waits outside the hook.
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

#[tokio::test]
async fn overlapping_saves_are_undone_together_when_one_fails() {
    for (first, second) in [("after_ng", "kept"), ("kept", "after_ng")] {
        let db = db().await;
        let (ctx, _) = hooked(&db);
        let ctx = ctx.with_extension(Race {
            first,
            ..Race::default()
        });
        let race = ctx.extension::<Race>().unwrap();
        let tx = ctx.begin().await.unwrap();
        let repo = tx.repo::<Hooked>();
        let (a, b) = tokio::join!(
            async {
                let result = repo.insert(new_customer(first)).await;
                race.first_done.notify_one();
                result
            },
            async {
                race.ready.notified().await;
                repo.insert(new_customer(second)).await
            }
        );

        let failed = if first == "after_ng" { a } else { b };
        assert!(matches!(failed, Err(RepoError::Forbidden)), "{failed:?}");
        assert!(tx.commit().await.is_err());
        assert!(names(&db).await.is_empty());
    }
}

#[tokio::test]
async fn a_touch_that_waited_for_a_save_that_failed_is_refused() {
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
    let (failed, touched) = tokio::join!(repo.insert(new_customer("after_ng")), async {
        race.ready.notified().await;
        repo.touch(row.id).await
    });

    assert!(matches!(failed, Err(RepoError::Forbidden)), "{failed:?}");
    assert!(touched.is_err(), "{touched:?}");
    assert!(tx.commit().await.is_err());
    assert_eq!(raw_customer(&db, row.id).await.unwrap(), row);
}

#[tokio::test]
async fn a_save_from_a_hook_joins_the_transaction_of_the_outer_save() {
    let db = db().await;
    let (ctx, _) = hooked(&db);
    let tx = ctx.begin().await.unwrap();
    let repo = tx.repo::<Hooked>();
    timeout(Duration::from_secs(5), repo.insert(new_customer("outer")))
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(names(&db).await, ["outer", "nested"]);
}

#[tokio::test]
async fn delete_runs_hooks_in_order() {
    let db = db().await;
    let row = insert_customer(&db, "gone", true).await;
    let (ctx, log) = hooked(&db);

    ctx.repo::<Hooked>().delete(row.id).await.unwrap();

    assert_eq!(log.take(), ["before_delete:gone", "after_delete:gone"]);
}

/// `before_save` always sets the name to "hook".
struct NamingHook;

#[async_trait]
impl Dome for NamingHook {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    async fn before_save(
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

#[tokio::test]
async fn a_before_save_value_is_written_only_with_a_column_to_write() {
    let db = db().await;
    let c = insert_customer(&db, "initial", true).await;
    let mut r = registry();
    r.add(NamingHook).conventions();
    r.verify();
    let ctx = context(&db, user(&["entity.customers.*"]), r);
    let repo = ctx.repo::<NamingHook>();

    let saved = repo
        .update(
            c.id,
            customers::ActiveModel {
                id: Unchanged(c.id),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(saved.name, "initial");
    assert_eq!(names(&db).await, ["initial"]);

    let saved = repo
        .update(
            c.id,
            customers::ActiveModel {
                id: Unchanged(c.id),
                email: Set(Some("new@site.org".to_string())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(saved.name, "hook");
    assert_eq!(names(&db).await, ["hook"]);
}

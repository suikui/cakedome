//! Hook order for save/delete, and what an error of a hook leaves in and outside a transaction.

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
async fn after_save_error_in_a_transaction_rolls_back_with_finish() {
    let db = db().await;
    let (ctx, _) = hooked(&db);

    let tx = ctx.begin().await.unwrap();
    let res = tx.repo::<Hooked>().insert(new_customer("after_ng")).await;
    let res = tx.finish(res).await;

    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert!(names(&db).await.is_empty());
}

/// The row is written before the hook fails.
#[tokio::test]
async fn an_after_save_error_outside_a_transaction_keeps_the_change() {
    for op in ["insert", "update", "update_if"] {
        let db = db().await;
        let row = insert_customer(&db, "before", true).await;
        let (ctx, _) = hooked(&db);
        let repo = ctx.repo::<Hooked>();
        let am = new_customer("after_ng");

        let saved = match op {
            "insert" => repo.insert(am).await,
            "update" => repo.update(row.id, am).await,
            _ => {
                let unchanged = customers::Column::Modified.eq(row.modified);
                repo.update_if(row.id, am, unchanged).await
            }
        };

        assert!(
            matches!(saved, Err(RepoError::Forbidden)),
            "{op}: {saved:?}"
        );
        let kept: &[&str] = match op {
            "insert" => &["before", "after_ng"],
            _ => &["after_ng"],
        };
        assert_eq!(names(&db).await, kept, "{op}");
    }
}

#[tokio::test]
async fn an_after_delete_error_outside_a_transaction_keeps_the_change() {
    for purges in [false, true] {
        let db = db().await;
        let row = insert_customer(&db, "delete_ng", true).await;
        let (ctx, _) = hooked(&db);
        let repo = ctx.repo::<Hooked>();

        let deleted = match purges {
            true => repo.purge(row.id).await,
            false => repo.delete(row.id).await,
        };

        assert!(matches!(deleted, Err(RepoError::Forbidden)), "{deleted:?}");
        let left = raw_customer(&db, row.id).await.map(|c| c.is_active);
        assert_eq!(left, (!purges).then_some(false), "purges: {purges}");
    }
}

#[tokio::test]
async fn an_error_of_a_later_hook_is_undone_with_the_transaction() {
    for op in ["insert", "update", "update_if", "delete", "purge"] {
        let db = db().await;
        let row = insert_customer(&db, "delete_ng", true).await;
        let (ctx, _) = hooked(&db);
        let tx = ctx.begin().await.unwrap();
        let repo = tx.repo::<Hooked>();
        let am = new_customer("after_ng");

        let result = match op {
            "insert" => repo.insert(am).await.map(drop),
            "update" => repo.update(row.id, am).await.map(drop),
            "update_if" => {
                let unchanged = customers::Column::Modified.eq(row.modified);
                repo.update_if(row.id, am, unchanged).await.map(drop)
            }
            "delete" => repo.delete(row.id).await,
            _ => repo.purge(row.id).await,
        };

        assert!(
            matches!(result, Err(RepoError::Forbidden)),
            "{op}: {result:?}"
        );
        tx.rollback().await.unwrap();
        assert_eq!(names(&db).await, ["delete_ng"], "{op}");
        assert_eq!(raw_customer(&db, row.id).await.unwrap(), row, "{op}");
    }
}

/// `ng` is refused before it is written, and `after_ng` after that.
#[tokio::test]
async fn the_application_ends_a_transaction_after_a_failed_save() {
    for (name, written) in [("ng", false), ("after_ng", true)] {
        for commits in [true, false] {
            let db = db().await;
            let (ctx, _) = hooked(&db);
            let tx = ctx.begin().await.unwrap();
            let repo = tx.repo::<Hooked>();
            repo.insert(new_customer("a")).await.unwrap();

            assert!(repo.insert(new_customer(name)).await.is_err());

            repo.insert(new_customer("later")).await.unwrap();
            let kept: &[&str] = match (commits, written) {
                (true, true) => &["a", "after_ng", "later"],
                (true, false) => &["a", "later"],
                (false, _) => &[],
            };
            match commits {
                true => tx.commit().await.unwrap(),
                false => tx.rollback().await.unwrap(),
            }
            assert_eq!(names(&db).await, kept, "{name}, commits: {commits}");
        }
    }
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
async fn overlapping_saves_go_on_when_one_fails() {
    for (first, second) in [("after_ng", "kept"), ("kept", "after_ng")] {
        for commits in [true, false] {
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

            let (failed, saved) = if first == "after_ng" { (a, b) } else { (b, a) };
            assert!(matches!(failed, Err(RepoError::Forbidden)), "{failed:?}");
            assert_eq!(saved.unwrap().name, "kept");
            let kept: &[&str] = match commits {
                true => &[first, second],
                false => &[],
            };
            match commits {
                true => tx.commit().await.unwrap(),
                false => tx.rollback().await.unwrap(),
            }
            assert_eq!(names(&db).await, kept, "commits: {commits}");
        }
    }
}

#[tokio::test]
async fn a_touch_that_waited_for_a_save_that_failed_runs() {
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
    let touched = touched.unwrap();
    assert!(touched.modified > row.modified);
    tx.commit().await.unwrap();
    assert_eq!(raw_customer(&db, row.id).await.unwrap(), touched);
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

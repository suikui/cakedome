//! What a transaction commits when a statement in it fails, it is lost, or a save is cancelled.

use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use cakedome::Context;
use cakedome::marshal::WriteMode;
use cakedome::policy::{EntityPolicy, TablePolicy};
use cakedome::repo::{FindOptions, FindQuery, Repo, RepoError};
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryOrder};
use tokio::time::timeout;

use crate::common::registry;
use crate::entities::customers;
use crate::support::{Log, context, db, identity, insert_customer};

/// Extension: reads of `Customers` save a row first.
struct SavesOnFind;

/// - `after_save` ignores a failed statement for the name `careless`, and ends the transaction
///   behind the Context for the name `lost`, as MySQL does on a deadlock.
/// - `before_save` of `heedless` and `before_delete` of `doomed` save `lost` and ignore its error.
struct Customers {
    log: Log,
}

#[async_trait]
impl Repo for Customers {
    type Entity = customers::Entity;

    async fn before_find(
        &self,
        ctx: &Context,
        _query: &mut FindQuery<customers::Entity>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        if ctx.extension::<SavesOnFind>().is_some() {
            ctx.repo::<Self>().save(customer("found")).await?;
        }
        Ok(())
    }

    async fn before_save(
        &self,
        ctx: &Context,
        am: &mut customers::ActiveModel,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        if am.name == Set("heedless".to_string()) {
            lose(ctx).await;
        }
        Ok(())
    }

    async fn before_delete(
        &self,
        ctx: &Context,
        model: &customers::Model,
    ) -> Result<(), RepoError> {
        if model.name == "doomed" {
            lose(ctx).await;
        }
        Ok(())
    }

    async fn after_save(
        &self,
        ctx: &Context,
        model: &customers::Model,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        match model.name.as_str() {
            "careless" => fail_a_statement(ctx).await,
            "lost" => {
                ctx.conn().execute_unprepared("ROLLBACK").await?;
                return Err(RepoError::Forbidden);
            }
            _ => {}
        }
        Ok(())
    }

    async fn after_save_commit(
        &self,
        _ctx: &Context,
        model: &customers::Model,
        _mode: WriteMode,
    ) -> Result<(), RepoError> {
        self.log.push(model.name.clone());
        Ok(())
    }
}

impl TablePolicy for Customers {}
impl EntityPolicy for Customers {}

async fn fail_a_statement(ctx: &Context) {
    let failed = ctx
        .conn()
        .execute_unprepared("INSERT INTO no_such_table VALUES (1)")
        .await;
    assert!(failed.is_err());
}

async fn lose(ctx: &Context) {
    let lost = ctx.repo::<Customers>().save(customer("lost")).await;
    assert!(matches!(lost, Err(RepoError::Forbidden)), "{lost:?}");
}

fn customers_context(db: &DatabaseConnection) -> (Context, Log) {
    let log = Log::default();
    let mut r = registry();
    r.add(Customers { log: log.clone() });
    (context(db, identity(&["*"]), r), log)
}

fn customer(name: &str) -> customers::ActiveModel {
    customers::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    }
}

async fn names(db: &DatabaseConnection) -> Vec<String> {
    customers::Entity::find()
        .order_by_asc(customers::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect()
}

/// PostgreSQL refuses everything after a failed statement; the others keep the transaction.
fn aborts(db: &DatabaseConnection) -> bool {
    db.get_database_backend() == DbBackend::Postgres
}

#[tokio::test]
async fn a_save_is_an_error_when_a_hook_ignored_a_failure_that_undid_it() {
    let db = db().await;
    let (ctx, log) = customers_context(&db);

    let saved = ctx.repo::<Customers>().save(customer("careless")).await;

    assert_eq!(saved.is_err(), aborts(&db), "{saved:?}");
    let stored: &[&str] = if aborts(&db) { &[] } else { &["careless"] };
    assert_eq!(names(&db).await, stored);
    assert_eq!(log.take(), stored);
}

#[tokio::test]
async fn a_commit_is_an_error_when_a_failed_statement_undid_the_transaction() {
    let db = db().await;
    let (ctx, log) = customers_context(&db);
    let tx = ctx.begin().await.unwrap();
    tx.repo::<Customers>().save(customer("a")).await.unwrap();
    fail_a_statement(&tx).await;

    let committed = tx.commit().await;

    assert_eq!(committed.is_err(), aborts(&db), "{committed:?}");
    let stored: &[&str] = if aborts(&db) { &[] } else { &["a"] };
    assert_eq!(names(&db).await, stored);
    assert_eq!(log.take(), stored);
}

#[tokio::test]
async fn work_after_a_failed_statement_is_rolled_back_with_the_transaction() {
    let db = db().await;
    let (ctx, log) = customers_context(&db);
    let tx = ctx.begin().await.unwrap();
    fail_a_statement(&tx).await;

    for name in ["a", "b"] {
        let saved = tx.repo::<Customers>().save(customer(name)).await;
        assert_eq!(saved.is_err(), aborts(&db), "{name}: {saved:?}");
    }
    let written = tx
        .conn()
        .execute_unprepared("UPDATE customers SET name = 'raw'")
        .await;
    assert_eq!(written.is_err(), aborts(&db), "{written:?}");
    tx.rollback().await.unwrap();

    assert!(names(&db).await.is_empty());
    assert!(log.take().is_empty());
}

#[tokio::test]
async fn a_lost_transaction_refuses_further_work() {
    let db = db().await;
    let (ctx, log) = customers_context(&db);
    let tx = ctx.begin().await.unwrap();
    let inner = tx.begin().await.unwrap();
    let repo = inner.repo::<Customers>();

    lose(&inner).await;

    assert!(repo.save(customer("later")).await.is_err());
    assert!(repo.find().all().await.is_err());
    assert!(inner.commit().await.is_err());
    assert!(tx.repo::<Customers>().save(customer("last")).await.is_err());
    assert!(tx.begin().await.is_err());
    assert!(tx.commit().await.is_err());
    assert!(names(&db).await.is_empty());
    assert!(log.take().is_empty());
}

#[tokio::test]
async fn a_hook_that_ignores_a_lost_transaction_does_not_let_its_row_be_written() {
    let db = db().await;
    let (ctx, log) = customers_context(&db);
    let doomed = insert_customer(&db, "doomed", true).await;
    let repo = ctx.repo::<Customers>();

    assert!(repo.save(customer("heedless")).await.is_err());
    let renamed = customers::ActiveModel {
        id: Unchanged(doomed.id),
        ..customer("heedless")
    };
    assert!(repo.save(renamed).await.is_err());
    assert!(repo.purge(doomed.id).await.is_err());

    assert_eq!(names(&db).await, ["doomed"]);
    assert!(log.take().is_empty());
}

#[tokio::test]
async fn a_touch_can_run_a_before_find_that_saves_on_the_same_transaction() {
    let db = db().await;
    let row = insert_customer(&db, "touched", true).await;
    let (ctx, _) = customers_context(&db);
    let tx = ctx.with_extension(SavesOnFind).begin().await.unwrap();

    timeout(Duration::from_secs(5), tx.repo::<Customers>().touch(row.id))
        .await
        .expect("the touch waits for itself")
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(names(&db).await, ["touched", "found"]);
}

/// Polls `future` up to `polls` times, then drops it. Returns whether it finished.
async fn cancelled_after<F: Future>(polls: usize, future: F) -> bool {
    let mut future = pin!(future);
    let mut left = polls;
    std::future::poll_fn(|cx| {
        left -= 1;
        match future.as_mut().poll(cx) {
            Poll::Ready(_) => Poll::Ready(true),
            Poll::Pending if left == 0 => Poll::Ready(false),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

#[tokio::test]
async fn a_save_cancelled_at_any_point_leaves_later_saves_in_the_transaction() {
    let db = db().await;
    let (ctx, _) = customers_context(&db);
    // The first poll is still opening the savepoint. sqlx-mysql loses track of the connection if a
    // later statement is cancelled while it is prepared, which no transaction survives.
    let last = match db.get_database_backend() {
        DbBackend::MySql => 1,
        _ => 200,
    };
    for polls in 1..=last {
        let tx = ctx.begin().await.unwrap();
        let repo = tx.repo::<Customers>();
        let finished = cancelled_after(polls, repo.save(customer("cancelled"))).await;
        let _ = repo.save(customer("later")).await;
        drop(tx);

        let stored = names(&db).await;
        assert!(
            stored.is_empty(),
            "cancelled after {polls} polls: {stored:?}"
        );
        if finished {
            return;
        }
    }
    assert_eq!(last, 1, "the save did not finish");
}

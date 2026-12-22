//! What a transaction commits when a statement in it fails, it is lost, or a save is cancelled.

use crate::common::Conventions;
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use cakedome::Context;
use cakedome::dome::Dome;
use cakedome::marshal::WriteMode;
use cakedome::repo::{FindOptions, FindQuery, RepoError};
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryOrder};
use tokio::sync::Notify;
use tokio::time::timeout;

use crate::common::registry;
use crate::entities::customers;
use crate::support::{context, db, identity, insert_customer, raw_customer};

/// Extension: reads of `Customers` save a row first.
struct SavesOnFind;

/// - `after_save` ignores a failed statement for the name `careless`, and ends the transaction
///   behind the Context for the name `lost`, as MySQL does on a deadlock. `unnoticed` does the same
///   without returning an error.
/// - `before_save` of `heedless` and `before_delete` of `doomed` save `lost` and ignore its error.
struct Customers;

#[async_trait]
impl Dome for Customers {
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
        if let Some(redirect) = ctx.extension::<RedirectEdit>() {
            am.id = Set(redirect.0);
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
            "unnoticed" => {
                ctx.conn().execute_unprepared("ROLLBACK").await?;
            }
            "paused" => {
                // A read through the hook's own Context must see the insert without waiting.
                assert_eq!(&ctx.repo::<Self>().get(model.id).await?, model);
                ctx.extension::<Notify>().unwrap().notify_one();
                std::future::pending::<()>().await;
            }
            _ => {}
        }
        Ok(())
    }
}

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

fn customers_context(db: &DatabaseConnection) -> Context {
    let mut r = registry();
    r.add(Customers).conventions();
    context(db, identity(&["*"]), r)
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
    let ctx = customers_context(&db);

    let saved = ctx.repo::<Customers>().save(customer("careless")).await;

    assert_eq!(saved.is_err(), aborts(&db), "{saved:?}");
    let stored: &[&str] = if aborts(&db) { &[] } else { &["careless"] };
    assert_eq!(names(&db).await, stored);
}

#[tokio::test]
async fn a_commit_is_an_error_when_a_failed_statement_undid_the_transaction() {
    let db = db().await;
    let ctx = customers_context(&db);
    let tx = ctx.begin().await.unwrap();
    tx.repo::<Customers>().save(customer("a")).await.unwrap();
    fail_a_statement(&tx).await;

    let committed = tx.commit().await;

    assert_eq!(committed.is_err(), aborts(&db), "{committed:?}");
    let stored: &[&str] = if aborts(&db) { &[] } else { &["a"] };
    assert_eq!(names(&db).await, stored);
}

#[tokio::test]
async fn work_after_a_failed_statement_is_rolled_back_with_the_transaction() {
    let db = db().await;
    let ctx = customers_context(&db);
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
}

#[tokio::test]
async fn a_lost_transaction_refuses_further_work() {
    let db = db().await;
    let ctx = customers_context(&db);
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
}

/// The database can end a transaction outside a save, as MySQL does on a deadlock of a read.
#[tokio::test]
async fn a_save_after_the_database_ended_the_transaction_loses_it() {
    let db = db().await;
    let ctx = customers_context(&db);
    let tx = ctx.begin().await.unwrap();
    tx.conn().execute_unprepared("ROLLBACK").await.unwrap();
    let repo = tx.repo::<Customers>();

    assert!(repo.save(customer("first")).await.is_err());
    assert!(repo.find().all().await.is_err());
    assert!(tx.commit().await.is_err());
    assert!(names(&db).await.is_empty());
}

#[tokio::test]
async fn a_commit_after_the_database_ended_the_transaction_is_an_error() {
    let db = db().await;
    let ctx = customers_context(&db);
    let tx = ctx.begin().await.unwrap();
    tx.repo::<Customers>().save(customer("a")).await.unwrap();
    tx.conn().execute_unprepared("ROLLBACK").await.unwrap();

    assert!(tx.commit().await.is_err());

    assert!(names(&db).await.is_empty());
}

#[tokio::test]
async fn a_commit_after_a_hook_ended_the_transaction_unnoticed_is_an_error() {
    let db = db().await;
    let ctx = customers_context(&db);
    let tx = ctx.begin().await.unwrap();
    tx.repo::<Customers>().save(customer("a")).await.unwrap();

    let saved = tx.repo::<Customers>().save(customer("unnoticed")).await;
    assert!(saved.is_err(), "{saved:?}");
    assert!(tx.commit().await.is_err());
    assert!(names(&db).await.is_empty());

    let alone = ctx.repo::<Customers>().save(customer("unnoticed")).await;
    assert!(alone.is_err(), "{alone:?}");
    assert!(names(&db).await.is_empty());
}

#[tokio::test]
async fn a_touch_after_the_database_ended_the_transaction_writes_nothing() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let ctx = customers_context(&db);
    let tx = ctx.begin().await.unwrap();
    tx.conn().execute_unprepared("ROLLBACK").await.unwrap();

    assert!(tx.repo::<Customers>().touch(row.id).await.is_err());
    assert!(tx.commit().await.is_err());

    assert_eq!(raw_customer(&db, row.id).await.unwrap(), row);
}

#[tokio::test]
async fn begin_immediate_commits_and_rolls_back_like_begin() {
    let db = db().await;
    let ctx = customers_context(&db);

    let tx = ctx.begin_immediate().await.unwrap();
    tx.repo::<Customers>().save(customer("kept")).await.unwrap();
    let inner = tx.begin_immediate().await.unwrap();
    inner
        .repo::<Customers>()
        .save(customer("undone"))
        .await
        .unwrap();
    inner.rollback().await.unwrap();
    tx.commit().await.unwrap();

    let dropped = ctx.begin_immediate().await.unwrap();
    dropped
        .repo::<Customers>()
        .save(customer("dropped"))
        .await
        .unwrap();
    drop(dropped);

    assert_eq!(names(&db).await, ["kept"]);
}

#[tokio::test]
async fn a_hook_that_ignores_a_lost_transaction_does_not_let_its_row_be_written() {
    let db = db().await;
    let ctx = customers_context(&db);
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
}

#[tokio::test]
async fn a_touch_can_run_a_before_find_that_saves_on_the_same_transaction() {
    let db = db().await;
    let row = insert_customer(&db, "touched", true).await;
    let ctx = customers_context(&db);
    let tx = ctx.with_extension(SavesOnFind).begin().await.unwrap();

    timeout(Duration::from_secs(5), tx.repo::<Customers>().touch(row.id))
        .await
        .expect("the touch waits for itself")
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(names(&db).await, ["touched", "found"]);
}

struct RedirectEdit(i64);

#[tokio::test]
async fn a_hook_cannot_redirect_an_edit_to_another_row() {
    let db = db().await;
    let first = insert_customer(&db, "first", true).await;
    let second = insert_customer(&db, "second", true).await;
    let ctx = customers_context(&db);
    let ctx = ctx.with_extension(RedirectEdit(second.id));
    let result = ctx
        .repo::<Customers>()
        .update(first.id, customer("changed"))
        .await;
    assert!(matches!(result, Err(RepoError::ManagedColumn(c)) if c == "id"));
    assert_eq!(names(&db).await, ["first", "second"]);
}

/// Cancel a save while other Repo operations on the parent transaction are pending.
/// Without serialization a read can hold SeaORM's connection lock during savepoint drop.
async fn cancel_during_reads(tx: &Context, id: i64) {
    let repo = tx.repo::<Customers>();
    let mut save = Box::pin(repo.save(customer("paused")));
    tokio::select! {
        _ = tx.extension::<Notify>().unwrap().notified() => {}
        result = &mut save => panic!("save finished before cancellation: {result:?}"),
    }
    let mut reads = pin!(async {
        tokio::join!(
            repo.get(id),
            repo.find().all(),
            repo.find().count(),
            repo.touch(id)
        )
    });
    // Poll once to start all four operations, then drop the save first.
    std::future::poll_fn(|cx| {
        assert!(reads.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    drop(save);
    let (row, rows, count, touched) = reads.await;
    assert_eq!(row.unwrap().id, id);
    assert_eq!(rows.unwrap().len(), 1);
    assert_eq!(count.unwrap(), 1);
    assert_eq!(touched.unwrap().id, id);
}

#[tokio::test]
async fn reads_during_a_cancelled_save_leave_the_connection_reusable() {
    let db = db().await;
    let ctx = customers_context(&db);
    let ctx = ctx.with_extension(Notify::new());
    let tx = ctx.begin().await.unwrap();
    let row = tx
        .repo::<Customers>()
        .save(customer("outer"))
        .await
        .unwrap();
    // Hold a different connection to check that the next save really commits. The in-memory
    // SQLite pool has just one connection.
    let observer = match db.get_database_backend() {
        DbBackend::Sqlite => None,
        _ => Some(ctx.begin().await.unwrap()),
    };
    timeout(Duration::from_secs(5), cancel_during_reads(&tx, row.id))
        .await
        .expect("a read or hook waited for itself");
    tx.rollback().await.unwrap();

    assert!(names(&db).await.is_empty());
    let next = ctx
        .repo::<Customers>()
        .save(customer("next"))
        .await
        .unwrap();
    assert_eq!(names(&db).await, ["next"]);
    if let Some(other) = observer {
        assert_eq!(other.repo::<Customers>().get(next.id).await.unwrap(), next);
        other.rollback().await.unwrap();
    }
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
    let ctx = customers_context(&db);
    // On MySQL only the opening of the savepoint is cancelled, which the first poll normally does.
    // If the server answers fast enough, that poll goes on to prepare a statement. sqlx-mysql loses
    // track of a connection cancelled there and the next statement on it never returns, so such a
    // round is tried again.
    let mysql = db.get_database_backend() == DbBackend::MySql;
    let last = if mysql { 3 } else { 200 };
    for round in 1..=last {
        let polls = if mysql { 1 } else { round };
        let tx = ctx.begin().await.unwrap();
        let repo = tx.repo::<Customers>();
        let finished = cancelled_after(polls, repo.save(customer("cancelled"))).await;
        let later = timeout(Duration::from_secs(5), repo.save(customer("later"))).await;
        drop(tx);
        if later.is_err() {
            assert!(mysql, "the later save waits after {polls} polls");
            continue;
        }

        let stored = names(&db).await;
        assert!(
            stored.is_empty(),
            "cancelled after {polls} polls: {stored:?}"
        );
        if finished || mysql {
            return;
        }
    }
    panic!("no round was conclusive");
}

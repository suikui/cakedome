//! A transaction in which something failed or was cancelled can only be rolled back.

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
use crate::support::{context, db, insert_customer, user};

/// Extension: reads of `Customers` save a row first.
struct SavesOnFind;

/// - `after_save` ignores a failed statement for the name `careless`, and for the name `lost` ends
///   the transaction and fails, as a deadlock does on MySQL.
/// - `after_save` of `audited` rolls back a savepoint of its own while another save is waiting.
/// - `before_save` of `heedless` and `before_delete` of `doomed` save `lost` and ignore its error.
struct Customers;

#[async_trait]
impl Dome for Customers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    async fn before_find(
        &self,
        ctx: &Context,
        _query: &mut FindQuery<customers::Entity>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        if ctx.extension::<SavesOnFind>().is_some() {
            ctx.repo::<Self>().insert(customer("found")).await?;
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
            "audited" => {
                let savepoint = ctx.begin().await?;
                fail_a_statement(&savepoint).await;
                ctx.extension::<Notify>().unwrap().notify_one();
                tokio::time::sleep(Duration::from_millis(100)).await;
                savepoint.rollback().await?;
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
    let lost = ctx.repo::<Customers>().insert(customer("lost")).await;
    assert!(matches!(lost, Err(RepoError::Forbidden)), "{lost:?}");
}

fn customers_context(db: &DatabaseConnection) -> Context {
    let mut r = registry();
    r.add(Customers).conventions();
    context(db, user(&["*"]), r)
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

#[tokio::test]
async fn a_save_is_an_error_when_a_hook_ignored_a_failed_statement() {
    let db = db().await;
    let ctx = customers_context(&db);

    let saved = ctx.repo::<Customers>().insert(customer("careless")).await;

    assert!(saved.is_err(), "{saved:?}");
    assert!(names(&db).await.is_empty());
}

#[tokio::test]
async fn a_commit_after_a_failed_statement_is_an_error() {
    let db = db().await;
    let ctx = customers_context(&db);
    let tx = ctx.begin().await.unwrap();
    tx.repo::<Customers>().insert(customer("a")).await.unwrap();
    fail_a_statement(&tx).await;

    assert!(tx.commit().await.is_err());

    assert!(names(&db).await.is_empty());
}

#[tokio::test]
async fn a_transaction_with_a_failed_statement_refuses_further_work() {
    let db = db().await;
    let ctx = customers_context(&db);
    let tx = ctx.begin().await.unwrap();
    fail_a_statement(&tx).await;
    let repo = tx.repo::<Customers>();

    assert!(repo.insert(customer("a")).await.is_err());
    assert!(repo.find().all().await.is_err());
    assert!(tx.begin().await.is_err());
    let raw = "UPDATE customers SET name = 'raw'";
    assert!(tx.conn().execute_unprepared(raw).await.is_err());
    tx.rollback().await.unwrap();

    assert!(names(&db).await.is_empty());
}

#[tokio::test]
async fn a_savepoint_rolled_back_after_a_failure_leaves_the_outer_transaction() {
    let db = db().await;
    let ctx = customers_context(&db);
    let tx = ctx.begin().await.unwrap();
    tx.repo::<Customers>().insert(customer("a")).await.unwrap();

    let inner = tx.begin().await.unwrap();
    let repo = inner.repo::<Customers>();
    repo.insert(customer("undone")).await.unwrap();
    fail_a_statement(&inner).await;
    assert!(repo.insert(customer("refused")).await.is_err());
    inner.rollback().await.unwrap();

    tx.repo::<Customers>().insert(customer("b")).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(names(&db).await, ["a", "b"]);
}

/// Dropping a savepoint does not tell whether the database could roll it back.
#[tokio::test]
async fn a_failed_savepoint_that_is_not_rolled_back_fails_the_outer_transaction() {
    for committed in [false, true] {
        let db = db().await;
        let ctx = customers_context(&db);
        let tx = ctx.begin().await.unwrap();
        tx.repo::<Customers>().insert(customer("a")).await.unwrap();
        let inner = tx.begin().await.unwrap();
        fail_a_statement(&inner).await;

        if committed {
            assert!(inner.commit().await.is_err());
        } else {
            drop(inner);
        }

        let later = tx.repo::<Customers>().insert(customer("later")).await;
        assert!(later.is_err(), "{later:?}");
        assert!(tx.commit().await.is_err());
        assert!(names(&db).await.is_empty());
    }
}

#[tokio::test]
async fn a_savepoint_dropped_without_a_failure_leaves_the_outer_transaction() {
    let db = db().await;
    let ctx = customers_context(&db);
    let tx = ctx.begin().await.unwrap();
    tx.repo::<Customers>().insert(customer("a")).await.unwrap();
    let inner = tx.begin().await.unwrap();
    let undone = inner.repo::<Customers>().insert(customer("undone")).await;
    undone.unwrap();
    drop(inner);

    tx.repo::<Customers>().insert(customer("b")).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(names(&db).await, ["a", "b"]);
}

#[tokio::test]
async fn a_lost_transaction_refuses_further_work() {
    let db = db().await;
    let ctx = customers_context(&db);
    let tx = ctx.begin().await.unwrap();
    let inner = tx.begin().await.unwrap();
    let repo = inner.repo::<Customers>();

    lose(&inner).await;

    assert!(repo.insert(customer("later")).await.is_err());
    assert!(repo.find().all().await.is_err());
    assert!(inner.commit().await.is_err());
    assert!(
        tx.repo::<Customers>()
            .insert(customer("last"))
            .await
            .is_err()
    );
    assert!(tx.begin().await.is_err());
    assert!(tx.commit().await.is_err());
    assert!(names(&db).await.is_empty());
}

/// SeaORM then rolls back one level too many, so that the rows of the outer levels may be gone.
#[tokio::test]
async fn a_savepoint_cancelled_while_it_opens_fails_every_level() {
    let db = db().await;
    let ctx = customers_context(&db);
    // The savepoint is rarely open after a single poll. Then there was nothing to cancel.
    for _ in 0..20 {
        let tx = ctx.begin().await.unwrap();
        tx.repo::<Customers>().insert(customer("a")).await.unwrap();
        let inner = tx.begin().await.unwrap();
        let mut opening = Box::pin(inner.begin());
        let cancelled =
            std::future::poll_fn(|cx| Poll::Ready(opening.as_mut().poll(cx).is_pending())).await;
        drop(opening);
        if !cancelled {
            continue;
        }

        // The rollback of the middle level must not make the outermost one usable again.
        let rolled_back = timeout(Duration::from_secs(5), inner.rollback()).await;
        assert!(rolled_back.is_ok(), "the rollback waits for the savepoint");
        let later = tx.repo::<Customers>().insert(customer("later")).await;
        assert!(later.is_err(), "{later:?}");
        assert!(tx.commit().await.is_err());
        assert!(names(&db).await.is_empty());
        return;
    }
    panic!("every savepoint opened at once");
}

#[tokio::test]
async fn begin_immediate_commits_and_rolls_back_like_begin() {
    let db = db().await;
    let ctx = customers_context(&db);

    let tx = ctx.begin_immediate().await.unwrap();
    tx.repo::<Customers>()
        .insert(customer("kept"))
        .await
        .unwrap();
    let inner = tx.begin_immediate().await.unwrap();
    inner
        .repo::<Customers>()
        .insert(customer("undone"))
        .await
        .unwrap();
    inner.rollback().await.unwrap();
    tx.commit().await.unwrap();

    let dropped = ctx.begin_immediate().await.unwrap();
    dropped
        .repo::<Customers>()
        .insert(customer("dropped"))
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

    assert!(repo.insert(customer("heedless")).await.is_err());
    let renamed = customers::ActiveModel {
        id: Unchanged(doomed.id),
        ..customer("heedless")
    };
    assert!(repo.update(doomed.id, renamed).await.is_err());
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

/// Otherwise the rollback of the savepoint would undo the other save without an error.
#[tokio::test]
async fn a_save_waits_for_a_savepoint_in_the_hook_of_an_overlapping_save() {
    let db = db().await;
    let ctx = customers_context(&db).with_extension(Notify::new());
    let tx = ctx.begin().await.unwrap();
    let repo = tx.repo::<Customers>();

    let (audited, other) = tokio::join!(repo.insert(customer("audited")), async {
        tx.extension::<Notify>().unwrap().notified().await;
        repo.insert(customer("other")).await
    });

    audited.unwrap();
    other.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(names(&db).await, ["audited", "other"]);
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

/// Cancels a save while other Repo operations on its transaction are pending.
async fn cancel_during_reads(tx: &Context, id: i64) {
    let repo = tx.repo::<Customers>();
    let mut save = Box::pin(repo.insert(customer("paused")));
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
    // Poll once to start the operations, then drop the save first.
    std::future::poll_fn(|cx| {
        assert!(reads.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    drop(save);
    let (row, rows, count, touched) = reads.await;
    assert!(row.is_err() && rows.is_err() && count.is_err() && touched.is_err());
}

#[tokio::test]
async fn a_save_cancelled_during_reads_fails_the_transaction_and_frees_the_connection() {
    let db = db().await;
    let ctx = customers_context(&db);
    let ctx = ctx.with_extension(Notify::new());
    let tx = ctx.begin().await.unwrap();
    let row = tx
        .repo::<Customers>()
        .insert(customer("outer"))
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
    assert!(tx.commit().await.is_err());

    assert!(names(&db).await.is_empty());
    let next = ctx
        .repo::<Customers>()
        .insert(customer("next"))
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
async fn a_save_cancelled_at_any_point_fails_its_transaction() {
    let db = db().await;
    // sqlx-mysql loses track of a connection cancelled while it prepares a statement.
    if db.get_database_backend() == DbBackend::MySql {
        return;
    }
    let ctx = customers_context(&db);
    for polls in 1..=200 {
        let tx = ctx.begin().await.unwrap();
        let repo = tx.repo::<Customers>();
        if cancelled_after(polls, repo.insert(customer("cancelled"))).await {
            repo.insert(customer("later")).await.unwrap();
            return;
        }

        let later = timeout(Duration::from_secs(5), repo.insert(customer("later"))).await;
        let later = later.expect("the later save waits");
        assert!(later.is_err(), "cancelled after {polls} polls: {later:?}");
        assert!(tx.commit().await.is_err(), "cancelled after {polls} polls");
        let stored = names(&db).await;
        assert!(
            stored.is_empty(),
            "cancelled after {polls} polls: {stored:?}"
        );
    }
    panic!("the save never finished");
}

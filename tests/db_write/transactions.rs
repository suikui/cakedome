//! The application begins and ends the transactions. One in which a statement failed or was cancelled
//! can only be rolled back.

use crate::common::Conventions;
use std::pin::pin;
use std::sync::Mutex;
use std::task::Poll;
use std::time::Duration;

use cakedome::dome::Dome;
use cakedome::marshal::WriteMode;
use cakedome::repo::{FindOptions, FindQuery, RepoError};
use cakedome::{Context, Transaction};
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbBackend, DbErr, EntityTrait,
    IsolationLevel, PaginatorTrait, QueryOrder, Statement, TransactionTrait,
};
use tokio::sync::Notify;
use tokio::time::timeout;

use crate::backend::runs_on;
use crate::backend::sqlite::FileDb;
use crate::common::{PlainDome, registry};
use crate::entities::customers;
use crate::entity_macro::entity;
use crate::support::{
    Log, cancelled_after, context, db, fail_a_statement, insert_customer, rename, user,
};

/// Extension: reads of `Customers` save a row first.
struct SavesOnFind;

/// Extension: whether `after_save` of `nesting` could begin a transaction.
#[derive(Default)]
struct HookBegan(Mutex<Option<bool>>);

/// - `after_save` ignores a failed statement for the name `careless`.
/// - `after_save` of `slow` waits a while, during which another save asks to run.
/// - `after_save` of `paused` never ends.
/// - `after_save` of `nesting` saves `inner` in a transaction of its own, if it can begin one, and
///   fails.
/// - `before_save` of `heedless` and `before_delete` of `doomed` ignore that the transaction is lost.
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
            "slow" => {
                let before = ctx.repo::<Self>().find().count().await?;
                ctx.extension::<Notify>().unwrap().notify_one();
                tokio::time::sleep(Duration::from_millis(100)).await;
                let after = ctx.repo::<Self>().find().count().await?;
                assert_eq!(after, before, "the other save waits");
            }
            "nesting" => {
                let begun = ctx.begin().await;
                *ctx.extension::<HookBegan>().unwrap().0.lock().unwrap() = Some(begun.is_ok());
                if let Ok(own) = begun {
                    own.repo::<Self>().insert(customer("inner")).await?;
                    own.commit().await?;
                }
                return Err(RepoError::Forbidden);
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

/// Ends the transaction and fails, as a deadlock does on MySQL.
async fn lose(ctx: &Context) {
    ctx.conn().execute_unprepared("ROLLBACK").await.unwrap();
    fail_a_statement(ctx).await;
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
    names_on(db).await
}

async fn names_on(db: &impl ConnectionTrait) -> Vec<String> {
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
    let tx = ctx.begin().await.unwrap();

    let saved = tx.repo::<Customers>().insert(customer("careless")).await;

    assert!(matches!(saved, Err(RepoError::Db(_))), "{saved:?}");
    assert!(tx.commit().await.is_err());
    assert!(names(&db).await.is_empty());
}

/// Each statement is on its own, so the failed one says nothing about the row.
#[tokio::test]
async fn a_hook_can_ignore_a_failed_statement_outside_a_transaction() {
    let db = db().await;
    let ctx = customers_context(&db);

    let saved = ctx.repo::<Customers>().insert(customer("careless")).await;

    assert!(saved.is_ok(), "{saved:?}");
    assert_eq!(names(&db).await, ["careless"]);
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

fn is_nested<T>(begun: &Result<T, DbErr>) -> bool {
    matches!(begun, Err(DbErr::Custom(message)) if message.contains("transactions do not nest"))
}

#[tokio::test]
async fn a_transaction_does_not_begin_in_another_which_goes_on() {
    let db = db().await;
    let ctx = customers_context(&db);
    let tx = ctx.begin().await.unwrap();
    tx.repo::<Customers>().insert(customer("a")).await.unwrap();

    for begun in [
        tx.begin().await,
        tx.begin_immediate().await,
        tx.begin_with(IsolationLevel::Serializable).await,
    ] {
        assert!(is_nested(&begun), "{:?}", begun.err());
    }

    tx.repo::<Customers>().insert(customer("b")).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(names(&db).await, ["a", "b"]);
}

/// What the hook committed stays with the row that was saved before the hook failed.
#[tokio::test]
async fn a_hook_can_begin_a_transaction_only_outside_one() {
    for in_transaction in [false, true] {
        let db = db().await;
        let ctx = customers_context(&db).with_extension(HookBegan::default());
        let tx = match in_transaction {
            true => Some(ctx.begin().await.unwrap()),
            false => None,
        };

        let repo = tx.as_deref().unwrap_or(&ctx).repo::<Customers>();
        let saved = repo.insert(customer("nesting")).await;

        assert!(matches!(saved, Err(RepoError::Forbidden)), "{saved:?}");
        let began = *ctx.extension::<HookBegan>().unwrap().0.lock().unwrap();
        assert_eq!(began, Some(!in_transaction));
        drop(repo);
        let kept: &[&str] = match tx {
            Some(tx) => {
                tx.rollback().await.unwrap();
                &[]
            }
            None => &["nesting", "inner"],
        };
        assert_eq!(names(&db).await, kept, "in a transaction: {in_transaction}");
    }
}

#[tokio::test]
async fn a_transaction_begins_after_another_was_committed_and_is_undone_alone() {
    let db = db().await;
    let ctx = customers_context(&db);
    let first = ctx.begin().await.unwrap();
    first
        .repo::<Customers>()
        .insert(customer("a"))
        .await
        .unwrap();
    first.commit().await.unwrap();

    let second = ctx.begin().await.unwrap();
    second
        .repo::<Customers>()
        .insert(customer("b"))
        .await
        .unwrap();
    second.rollback().await.unwrap();

    assert_eq!(names(&db).await, ["a"]);
}

#[tokio::test]
async fn a_lost_transaction_refuses_further_work() {
    let db = db().await;
    let ctx = customers_context(&db);
    let tx = ctx.begin().await.unwrap();
    let repo = tx.repo::<Customers>();
    repo.insert(customer("a")).await.unwrap();

    lose(&tx).await;

    assert!(repo.insert(customer("later")).await.is_err());
    assert!(repo.find().all().await.is_err());
    assert!(tx.begin().await.is_err());
    assert!(tx.commit().await.is_err());
    assert!(names(&db).await.is_empty());
}

#[derive(Clone, Copy, Debug)]
enum Begin {
    Plain,
    Immediate,
    With,
}

impl Begin {
    /// Those that the database of this run has.
    fn all() -> &'static [Self] {
        if runs_on(&[DbBackend::Sqlite]) {
            &[Self::Plain, Self::Immediate]
        } else {
            &[Self::Plain, Self::Immediate, Self::With]
        }
    }

    async fn on(self, ctx: &Context) -> Transaction {
        let tx = match self {
            Self::Plain => ctx.begin().await,
            Self::Immediate => ctx.begin_immediate().await,
            Self::With => ctx.begin_with(IsolationLevel::ReadCommitted).await,
        };
        tx.unwrap()
    }
}

#[tokio::test]
async fn every_begin_commits_and_rolls_back() {
    for begin in Begin::all() {
        let db = db().await;
        let ctx = customers_context(&db);
        let begun = async |name| {
            let tx = begin.on(&ctx).await;
            tx.repo::<Customers>().insert(customer(name)).await.unwrap();
            tx
        };

        begun("kept").await.commit().await.unwrap();
        begun("undone").await.rollback().await.unwrap();
        drop(begun("dropped").await);

        assert_eq!(names(&db).await, ["kept"], "{begin:?}");
    }
}

#[tokio::test]
async fn a_hook_that_ignores_a_lost_transaction_does_not_let_its_row_be_written() {
    for op in ["insert", "update", "purge"] {
        let db = db().await;
        let ctx = customers_context(&db);
        let doomed = insert_customer(&db, "doomed", true).await;
        let tx = ctx.begin().await.unwrap();
        let repo = tx.repo::<Customers>();

        let result = match op {
            "insert" => repo.insert(customer("heedless")).await.map(drop),
            "update" => {
                let renamed = customers::ActiveModel {
                    id: Unchanged(doomed.id),
                    ..customer("heedless")
                };
                repo.update(doomed.id, renamed).await.map(drop)
            }
            _ => repo.purge(doomed.id).await,
        };

        assert!(matches!(result, Err(RepoError::Db(_))), "{op}: {result:?}");
        assert!(tx.commit().await.is_err(), "{op}");
        assert_eq!(names(&db).await, ["doomed"], "{op}");
    }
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

#[tokio::test]
async fn a_save_waits_for_an_overlapping_save_and_its_hooks() {
    let db = db().await;
    let ctx = customers_context(&db).with_extension(Notify::new());
    let tx = ctx.begin().await.unwrap();
    let repo = tx.repo::<Customers>();

    let (slow, other) = tokio::join!(repo.insert(customer("slow")), async {
        tx.extension::<Notify>().unwrap().notified().await;
        repo.insert(customer("other")).await
    });

    slow.unwrap();
    other.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(names(&db).await, ["slow", "other"]);
}

/// It has not begun, so there is nothing to undo.
#[tokio::test]
async fn a_save_cancelled_while_it_waits_for_another_leaves_the_transaction() {
    let db = db().await;
    let ctx = customers_context(&db).with_extension(Notify::new());
    let tx = ctx.begin().await.unwrap();
    let repo = tx.repo::<Customers>();

    let (slow, finished) = tokio::join!(repo.insert(customer("slow")), async {
        tx.extension::<Notify>().unwrap().notified().await;
        cancelled_after(1, repo.insert(customer("cancelled"))).await
    });

    slow.unwrap();
    assert!(!finished, "the save waits");
    repo.insert(customer("later")).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(names(&db).await, ["slow", "later"]);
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

/// Cancels a save, whose hook waits for something else, while other Repo operations on its transaction
/// are pending.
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
    assert_eq!((row.unwrap().id, touched.unwrap().id), (id, id));
    assert_eq!((rows.unwrap().len(), count.unwrap()), (2, 2));
}

/// No statement was running, so the application may keep the row that was already written.
#[tokio::test]
async fn a_save_cancelled_in_a_hook_leaves_the_transaction() {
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
    tx.commit().await.unwrap();

    assert_eq!(names(&db).await, ["outer", "paused"]);
    let next = ctx
        .repo::<Customers>()
        .insert(customer("next"))
        .await
        .unwrap();
    assert_eq!(names(&db).await, ["outer", "paused", "next"]);
    if let Some(other) = observer {
        assert_eq!(other.repo::<Customers>().get(next.id).await.unwrap(), next);
        other.rollback().await.unwrap();
    }
}

#[tokio::test]
async fn a_save_cancelled_in_a_statement_fails_its_transaction() {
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

/// One connection free in the pool of `db`, which every request then shares, and another to look at
/// what is committed.
async fn hold_all_but_one(db: &DatabaseConnection, connections: usize) -> Vec<DatabaseTransaction> {
    let isolation = (!runs_on(&[DbBackend::Sqlite])).then_some(IsolationLevel::ReadCommitted);
    let mut held = Vec::new();
    for _ in 0..connections {
        held.push(db.begin_with_config(isolation, None).await.unwrap());
    }
    held.pop().unwrap().rollback().await.unwrap();
    held
}

/// The connection of a request that is cancelled goes back to the pool, and later requests save on it.
#[tokio::test]
async fn later_saves_are_kept_after_a_begin_or_a_commit_is_cancelled() {
    let mut wrong = Vec::new();
    for begin in Begin::all() {
        for at_commit in [false, true] {
            for polls in 1.. {
                assert!(polls < 100, "{begin:?} never ends");
                let (file, own);
                let (db, connections): (&DatabaseConnection, usize) =
                    if runs_on(&[DbBackend::Sqlite]) {
                        file = FileDb::new().await;
                        (&file.db, 2)
                    } else {
                        own = db().await;
                        (&own, 4)
                    };
                let held = hold_all_but_one(db, connections).await;
                let ctx = customers_context(db);

                let is_done = if at_commit {
                    let tx = begin.on(&ctx).await;
                    for name in ["first", "second"] {
                        tx.repo::<Customers>().insert(customer(name)).await.unwrap();
                    }
                    cancelled_after(polls, tx.commit()).await
                } else {
                    cancelled_after(polls, async { drop(begin.on(&ctx).await) }).await
                };
                let later = ctx.repo::<Customers>().insert(customer("later")).await;

                let stored = names_on(&held[0]).await;
                let all_or_none = match stored.as_slice() {
                    [later] => later == "later",
                    stored => at_commit && stored == ["first", "second", "later"],
                };
                if later.is_err() || !all_or_none {
                    wrong.push(format!(
                        "{begin:?}, commit: {at_commit}, {polls} polls: {later:?}, {stored:?}"
                    ));
                }
                if is_done {
                    break;
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Logs when its `before_find` runs, and when a save begins and ends its `after_save`.
struct Logged;

#[async_trait]
impl Dome for Logged {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    async fn before_find(
        &self,
        ctx: &Context,
        _query: &mut FindQuery<customers::Entity>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        ctx.extension::<Log>().unwrap().push("before_find");
        Ok(())
    }

    async fn after_save(
        &self,
        ctx: &Context,
        _model: &customers::Model,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        ctx.extension::<Log>().unwrap().push("the save goes on");
        ctx.extension::<Notify>().unwrap().notify_one();
        tokio::time::sleep(Duration::from_millis(100)).await;
        ctx.extension::<Log>().unwrap().push("the save ends");
        Ok(())
    }
}

/// Only the SQL of the read waits, so its count is that after the save.
#[tokio::test]
async fn before_find_of_an_overlapping_read_runs_before_the_save_ends() {
    let db = db().await;
    let log = Log::default();
    let mut r = registry();
    r.add(Logged).conventions();
    let ctx = context(&db, user(&["*"]), r)
        .with_extension(Notify::new())
        .with_extension(log.clone());
    let tx = ctx.begin().await.unwrap();
    let repo = tx.repo::<Logged>();

    let (saved, count) = tokio::join!(repo.insert(customer("overlapping")), async {
        tx.extension::<Notify>().unwrap().notified().await;
        repo.find().count().await
    });
    saved.unwrap();
    assert_eq!(count.unwrap(), 1);
    let expected = ["the save goes on", "before_find", "the save ends"];
    assert_eq!(log.take(), expected);

    repo.insert(customer("awaited")).await.unwrap();
    assert_eq!(repo.find().count().await.unwrap(), 2);
    let expected = ["the save goes on", "the save ends", "before_find"];
    assert_eq!(log.take(), expected);

    tx.rollback().await.unwrap();
    assert!(names(&db).await.is_empty());
}

entity!(parents, "parents", {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
});
entity!(children, "children", {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
    pub parent_id: i64,
});

/// The foreign key is checked at the commit, not by the statement.
#[tokio::test]
async fn a_commit_that_a_deferred_constraint_refuses_keeps_nothing() {
    if !runs_on(&[DbBackend::Sqlite, DbBackend::Postgres]) {
        return;
    }
    let db = db().await;
    for sql in [
        "CREATE TABLE parents (id BIGINT PRIMARY KEY)",
        "CREATE TABLE children (id BIGINT PRIMARY KEY, parent_id BIGINT NOT NULL \
         REFERENCES parents (id) DEFERRABLE INITIALLY DEFERRED)",
    ] {
        db.execute_unprepared(sql).await.unwrap();
    }
    let mut r = registry();
    r.add(PlainDome::<parents::Entity>::new());
    r.add(PlainDome::<children::Entity>::new());
    let ctx = context(&db, user(&["*"]), r);

    for with_finish in [false, true] {
        let tx = ctx.begin().await.unwrap();
        let parent = parents::ActiveModel { id: Set(1) };
        let parents = tx.repo::<PlainDome<parents::Entity>>();
        parents.insert(parent).await.unwrap();
        let child = children::ActiveModel {
            id: Set(1),
            parent_id: Set(999),
        };
        let children = tx.repo::<PlainDome<children::Entity>>();
        children.insert(child).await.unwrap();

        let ended = if with_finish {
            tx.finish(Ok(())).await
        } else {
            tx.commit().await
        };

        assert!(ended.is_err(), "finish: {with_finish}");
        assert_eq!(parents::Entity::find().count(&*db).await.unwrap(), 0);
        assert_eq!(children::Entity::find().count(&*db).await.unwrap(), 0);
    }
}

#[tokio::test]
async fn a_commit_refused_as_not_serializable_keeps_nothing() {
    if !runs_on(&[DbBackend::Postgres]) {
        return;
    }
    let db = db().await;
    let ctx = customers_context(&db);
    let serializable = async || ctx.begin_with(IsolationLevel::Serializable).await.unwrap();
    let (first, second) = (serializable().await, serializable().await);
    for tx in [&first, &second] {
        assert_eq!(tx.repo::<Customers>().find().count().await.unwrap(), 0);
    }
    for (tx, name) in [(&first, "first"), (&second, "second")] {
        tx.repo::<Customers>().insert(customer(name)).await.unwrap();
    }

    first.commit().await.unwrap();
    assert!(second.commit().await.is_err());
    assert_eq!(names(&db).await, ["first"]);
}

/// The database has undone the transaction. A later save must not run on a new connection, outside it.
#[tokio::test]
async fn nothing_is_kept_of_a_transaction_whose_connection_is_lost() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    for saves_again in [false, true] {
        let db = db().await;
        let ctx = customers_context(&db);
        let tx = ctx.begin().await.unwrap();
        let repo = tx.repo::<Customers>();
        repo.insert(customer("lost")).await.unwrap();
        let (own_id, end) = match db.get_database_backend() {
            DbBackend::Postgres => (
                "SELECT pg_backend_pid()::bigint AS id",
                "SELECT pg_terminate_backend(",
            ),
            _ => ("SELECT CAST(CONNECTION_ID() AS SIGNED) AS id", "KILL ("),
        };
        let own_id = Statement::from_string(db.get_database_backend(), own_id);
        let row = tx.conn().query_one_raw(own_id).await.unwrap().unwrap();
        let id: i64 = row.try_get("", "id").unwrap();
        let end = match db.get_database_backend() {
            DbBackend::Postgres => format!("{end}{id}::int)"),
            _ => format!("{end}{id})"),
        };
        db.execute_unprepared(&end).await.unwrap();

        if saves_again {
            for _ in 0..2 {
                assert!(repo.insert(customer("again")).await.is_err());
            }
        }

        assert!(tx.commit().await.is_err(), "{saves_again}");
        assert!(names(&db).await.is_empty(), "{saves_again}");
    }
}

/// The statement runs on in the database until it gets the lock.
#[tokio::test]
async fn a_save_cancelled_while_it_waits_for_a_lock_fails_its_transaction() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let ctx = customers_context(&db);
    let holder = ctx.begin().await.unwrap();
    let repo = holder.repo::<Customers>();
    repo.update(row.id, rename(row.id, "held")).await.unwrap();

    let tx = ctx.begin().await.unwrap();
    let repo = tx.repo::<Customers>();
    repo.insert(customer("undone")).await.unwrap();
    let waiting = repo.update(row.id, rename(row.id, "cancelled"));
    let waited = timeout(Duration::from_millis(300), waiting).await;
    assert!(waited.is_err(), "{waited:?}");

    assert!(repo.insert(customer("again")).await.is_err());
    assert!(tx.commit().await.is_err());
    holder.commit().await.unwrap();
    assert_eq!(names(&db).await, ["held"]);
}

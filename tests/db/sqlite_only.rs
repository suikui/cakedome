//! Tests that only hold on SQLite; those of the DBs with row locks are in `row_lock.rs`.

use crate::common::Conventions;
use crate::common::PlainDome;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use cakedome::Context;
use cakedome::association::HasManyOf;
use cakedome::dome::Dome;
use cakedome::marshal::WriteMode;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, ConnectionTrait, DbBackend};

use crate::backend::runs_on;
use crate::backend::sqlite::FileDb;
use crate::common::registry;
use crate::entities::{customer_notes, customers};
use crate::support::{
    context, insert_customer, insert_note, note_bodies, raw_customer, rename, user,
};

type Customers = PlainDome<customers::Entity>;

const ALL: &[&str] = &["entity.customers.*"];

fn full_registry() -> cakedome::registry::Registry {
    let mut r = registry();
    r.add(Customers::new()).conventions();
    r
}

/// The later save cannot see uncommitted values and passes the `modified` condition, but fails with a
/// DB error when it cannot take the write lock (PostgreSQL and MySQL wait for the first commit and
/// return `Conflict`).
#[tokio::test]
async fn a_save_racing_an_uncommitted_save_fails_without_overwriting_it() {
    if !runs_on(&[DbBackend::Sqlite]) {
        return;
    }
    let file = FileDb::new().await;
    let db = &file.db;
    let row = insert_customer(db, "row", true).await;
    let ctx = context(db, user(ALL), full_registry());

    let first = ctx.begin().await.unwrap();
    first
        .repo::<Customers>()
        .update_if(
            row.id,
            rename(row.id, "first"),
            customers::Column::Modified.eq(row.modified),
        )
        .await
        .unwrap();
    let second = ctx.begin().await.unwrap();
    let res = second
        .repo::<Customers>()
        .update_if(
            row.id,
            rename(row.id, "second"),
            customers::Column::Modified.eq(row.modified),
        )
        .await;
    assert!(matches!(res, Err(RepoError::Db(_))), "{res:?}");
    second.rollback().await.unwrap();
    first.commit().await.unwrap();

    let name = raw_customer(db, row.id).await.map(|c| c.name);
    assert_eq!(name.as_deref(), Some("first"));
}

/// Each `before_save` waits up to 500 ms for the other save to reach its own `before_save`.
struct Racing(Arc<AtomicUsize>);

#[async_trait]
impl Dome for Racing {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    async fn before_save(
        &self,
        _ctx: &Context,
        _am: &mut customers::ActiveModel,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        for _ in 0..50 {
            if self.0.load(Ordering::SeqCst) >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(())
    }
}

/// Runs two `update_if` calls on the same row at once, outside any transaction.
async fn race(
    db: &sea_orm::DatabaseConnection,
    row: &customers::Model,
) -> (Result<String, RepoError>, Result<String, RepoError>) {
    let arrived = Arc::new(AtomicUsize::new(0));
    let save = |name: &'static str| {
        let mut r = registry();
        r.add(Racing(arrived.clone())).conventions();
        let ctx = context(db, user(ALL), r);
        let (id, modified) = (row.id, row.modified);
        async move {
            ctx.repo::<Racing>()
                .update_if(
                    id,
                    rename(id, name),
                    customers::Column::Modified.eq(modified),
                )
                .await
                .map(|m| m.name)
        }
    };
    tokio::join!(save("a"), save("b"))
}

/// Each save takes the write lock before it reads the row, so the second one waits and then checks
/// its condition on the row the first one wrote.
#[tokio::test]
async fn racing_saves_outside_a_transaction_do_not_both_succeed() {
    if !runs_on(&[DbBackend::Sqlite]) {
        return;
    }
    let file = FileDb::new().await;
    let db = &file.db;
    let row = insert_customer(db, "row", true).await;

    let results = race(db, &row).await;

    let stored = raw_customer(db, row.id).await.unwrap().name;
    match results {
        (Ok(won), Err(RepoError::Conflict)) | (Err(RepoError::Conflict), Ok(won)) => {
            assert_eq!(stored, won);
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_single_save_waits_for_another_connection_to_commit() {
    if !runs_on(&[DbBackend::Sqlite]) {
        return;
    }
    let file = FileDb::new().await;
    let db = &file.db;
    let row = insert_customer(db, "row", true).await;
    let ctx = context(db, user(ALL), full_registry());

    let first = ctx.begin_immediate().await.unwrap();
    first
        .repo::<Customers>()
        .update(row.id, rename(row.id, "first"))
        .await
        .unwrap();
    let racing = context(db, user(ALL), full_registry());
    let second = tokio::spawn(async move {
        racing
            .repo::<Customers>()
            .update(row.id, rename(row.id, "second"))
            .await
            .map(|m| m.name)
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!second.is_finished());
    first.commit().await.unwrap();

    assert_eq!(second.await.unwrap().unwrap(), "second");
    assert_eq!(raw_customer(db, row.id).await.unwrap().name, "second");
}

/// With `begin`, both would read the same value and the one that writes second would fail.
#[tokio::test]
async fn transactions_of_begin_immediate_read_and_write_one_after_the_other() {
    if !runs_on(&[DbBackend::Sqlite]) {
        return;
    }
    let file = FileDb::new().await;
    let db = &file.db;
    let row = insert_customer(db, "row", true).await;

    let add_one = || {
        let ctx = context(db, user(ALL), full_registry());
        async move {
            let tx = ctx.begin_immediate().await.unwrap();
            let repo = tx.repo::<Customers>();
            let read = repo.get(row.id).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
            let added = customers::ActiveModel {
                account_no: Set(Some(read.account_no.unwrap_or(0) + 1)),
                ..Default::default()
            };
            repo.update(row.id, added).await.unwrap();
            tx.commit().await.unwrap();
        }
    };
    tokio::join!(add_one(), add_one());

    let stored = raw_customer(db, row.id).await.unwrap();
    assert_eq!(stored.account_no, Some(2));
}

struct NotedCustomers;

impl NotedCustomers {
    const NOTES: HasManyOf<Self, Notes> =
        HasManyOf::new("notes", customer_notes::Column::CustomerId);
}

impl Dome for NotedCustomers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(
        t: cakedome::dome::DomeConfig<'_, customers::Entity>,
    ) -> cakedome::dome::DomeConfig<'_, customers::Entity> {
        t.conventions().association(Self::NOTES)
    }
}

type Notes = PlainDome<customer_notes::Entity>;

/// The delete does not wait for the other transaction; it fails when it cannot take the write lock,
/// and deletes nothing.
#[tokio::test]
async fn a_delete_all_racing_an_uncommitted_child_fails_and_deletes_nothing() {
    if !runs_on(&[DbBackend::Sqlite]) {
        return;
    }
    let file = FileDb::new().await;
    let db = &file.db;
    let customer = insert_customer(db, "顧客", true).await;
    insert_note(db, customer.id, "a").await;
    insert_note(db, customer.id, "b").await;
    let mut r = registry();
    r.add(NotedCustomers);
    r.add(Notes::new()).conventions();
    let ctx = context(
        db,
        user(&["entity.customers.*", "entity.customer_notes.*"]),
        r,
    );

    let adding = ctx.begin().await.unwrap();
    adding
        .repo::<NotedCustomers>()
        .has_many(NotedCustomers::NOTES, customer.id)
        .insert(customer_notes::ActiveModel {
            body: Set("追加".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let deleting = ctx.begin().await.unwrap();
    let res = deleting
        .repo::<NotedCustomers>()
        .has_many(NotedCustomers::NOTES, customer.id)
        .delete_all()
        .await;
    assert!(matches!(res, Err(RepoError::Db(_))), "{res:?}");
    deleting.rollback().await.unwrap();
    adding.commit().await.unwrap();

    assert_eq!(note_bodies(db).await, ["a", "b", "追加"]);
}

#[tokio::test]
async fn begin_with_is_an_error_on_sqlite_and_begin_still_works() {
    if !runs_on(&[DbBackend::Sqlite]) {
        return;
    }
    let db = crate::support::db().await;
    let ctx = context(&db, user(ALL), full_registry());

    let with_level = ctx
        .begin_with(sea_orm::IsolationLevel::RepeatableRead)
        .await;
    let plain = ctx.begin().await.unwrap();
    plain.commit().await.unwrap();

    assert!(with_level.is_err());
}

/// SQLite ends the whole transaction on some errors, and sqlx reports the rollback of the savepoint
/// as done all the same. What follows would be written outside any transaction.
#[tokio::test]
async fn a_savepoint_in_which_sqlite_ended_the_transaction_fails_the_outer_one() {
    if !runs_on(&[DbBackend::Sqlite]) {
        return;
    }
    let db = crate::support::db().await;
    let row = insert_customer(&db, "row", true).await;
    let ctx = context(&db, user(ALL), full_registry());
    let tx = ctx.begin().await.unwrap();
    let customers = tx.repo::<Customers>();
    customers
        .update(row.id, rename(row.id, "undone"))
        .await
        .unwrap();

    let savepoint = tx.begin().await.unwrap();
    let ends = format!("INSERT OR ROLLBACK INTO customers (id) VALUES ({})", row.id);
    let ended = savepoint.conn().execute_unprepared(&ends).await;
    assert!(ended.is_err());
    savepoint.rollback().await.unwrap();

    let later = customers.update(row.id, rename(row.id, "later")).await;
    assert!(matches!(later, Err(RepoError::Db(_))), "{later:?}");
    drop(customers);
    assert!(tx.commit().await.is_err());
    let name = raw_customer(&db, row.id).await.map(|c| c.name);
    assert_eq!(name.as_deref(), Some("row"));
}

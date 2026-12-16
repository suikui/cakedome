//! Tests that only hold on SQLite; the row-lock DBs are in `db_pg/row_lock.rs`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use cakedome::Context;
use cakedome::association::HasManyOf;
use cakedome::marshal::WriteMode;
use cakedome::policy::{EntityPolicy, TablePolicy};
use cakedome::repo::{DefaultRepo, Repo, RepoError};
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::ConnectionTrait;
use sea_orm::prelude::async_trait::async_trait;

use crate::backend::FileDb;
use crate::common::registry;
use crate::entities::customers;
use crate::support::{context, identity, insert_customer, raw_customer};

type Customers = DefaultRepo<customers::Entity>;

const ALL: &[&str] = &["entity.customers.*"];

fn full_registry() -> cakedome::registry::Registry {
    let mut r = registry();
    r.add(Customers::new());
    r
}

fn rename(id: i64, name: &str) -> customers::ActiveModel {
    customers::ActiveModel {
        id: Unchanged(id),
        name: Set(name.to_string()),
        ..Default::default()
    }
}

/// SQLite has no row locks, so `FOR UPDATE` is dropped from the optimistic-lock read. The
/// later save cannot see uncommitted values and passes the `modified` check, but fails with a DB
/// error when it cannot take the write lock (MySQL waits for the first commit and returns `Conflict`).
#[tokio::test]
async fn a_save_racing_an_uncommitted_save_fails_without_overwriting_it() {
    let file = FileDb::new().await;
    let db = &file.db;
    let row = insert_customer(db, "row", true).await;
    let ctx = context(db, identity(ALL), full_registry());

    let first = ctx.begin().await.unwrap();
    first
        .repo::<Customers>()
        .save_if_unmodified(rename(row.id, "first"), row.modified)
        .await
        .unwrap();
    let second = ctx.begin().await.unwrap();
    let res = second
        .repo::<Customers>()
        .save_if_unmodified(rename(row.id, "second"), row.modified)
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
impl Repo for Racing {
    type Entity = customers::Entity;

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

impl TablePolicy for Racing {}
impl EntityPolicy for Racing {}

/// Runs two `save_if_unmodified` calls on the same row at once, outside any transaction.
async fn race(
    db: &sea_orm::DatabaseConnection,
    row: &customers::Model,
) -> (Result<String, RepoError>, Result<String, RepoError>) {
    let arrived = Arc::new(AtomicUsize::new(0));
    let save = |name: &'static str| {
        let mut r = registry();
        r.add(Racing(arrived.clone()));
        let ctx = context(db, identity(ALL), r);
        let (id, modified) = (row.id, row.modified);
        async move {
            ctx.repo::<Racing>()
                .save_if_unmodified(rename(id, name), modified)
                .await
                .map(|m| m.name)
        }
    };
    tokio::join!(save("a"), save("b"))
}

/// Each save runs in its own transaction, so the one that writes second cannot take the write lock.
#[tokio::test]
async fn racing_saves_outside_a_transaction_do_not_both_succeed() {
    let file = FileDb::new().await;
    let db = &file.db;
    let row = insert_customer(db, "row", true).await;

    let results = race(db, &row).await;

    let stored = raw_customer(db, row.id).await.unwrap().name;
    match results {
        (Ok(won), Err(RepoError::Db(_))) | (Err(RepoError::Db(_)), Ok(won)) => {
            assert_eq!(stored, won);
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn begin_with_is_an_error_on_sqlite_and_begin_still_works() {
    let db = crate::support::db().await;
    let ctx = context(&db, identity(ALL), full_registry());

    let with_level = ctx
        .begin_with(sea_orm::IsolationLevel::RepeatableRead)
        .await;
    let plain = ctx.begin().await.unwrap();
    plain.commit().await.unwrap();

    assert!(with_level.is_err());
}

/// Even if SQLite accepts a join on these columns, the registry must reject it.
#[tokio::test]
#[should_panic(
    expected = "bindingKey column customers.email has type string, which is not usable as a key"
)]
async fn a_text_binding_key_cannot_reach_aggregate_or_contain_queries() {
    let db = crate::support::db().await;
    let row = db
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Sqlite,
            "SELECT 'JP' COLLATE NOCASE = 'jp' AS equal",
        ))
        .await
        .unwrap()
        .unwrap();
    assert!(row.try_get::<bool>("", "equal").unwrap());
    let mut r = registry();
    let pairs: HasManyOf<Customers, Customers> =
        HasManyOf::new("pairs", customers::Column::Name).binding_key(customers::Column::Email);
    r.add(Customers::new()).association(pairs);
    r.verify();
}

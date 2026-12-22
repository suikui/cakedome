//! Tests that only hold on SQLite; the row-lock DBs are in `db_pg/row_lock.rs`.

use crate::common::Conventions;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use cakedome::Context;
use cakedome::association::HasManyOf;
use cakedome::dome::{DefaultDome, Dome};
use cakedome::marshal::WriteMode;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder};

use crate::backend::FileDb;
use crate::common::registry;
use crate::entities::{customer_notes, customers};
use crate::support::{context, identity, insert_customer, past, raw_customer};

type Customers = DefaultDome<customers::Entity>;

const ALL: &[&str] = &["entity.customers.*"];

fn full_registry() -> cakedome::registry::Registry {
    let mut r = registry();
    r.add(Customers::new()).conventions();
    r
}

fn rename(id: i64, name: &str) -> customers::ActiveModel {
    customers::ActiveModel {
        id: Unchanged(id),
        name: Set(name.to_string()),
        ..Default::default()
    }
}

/// SQLite has no row locks, so `FOR UPDATE` is dropped from the reads of `save_if`. The later
/// save cannot see uncommitted values and passes the `modified` condition, but fails with a DB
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
        .save_if(
            rename(row.id, "first"),
            customers::Column::Modified.eq(row.modified),
        )
        .await
        .unwrap();
    let second = ctx.begin().await.unwrap();
    let res = second
        .repo::<Customers>()
        .save_if(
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

/// Runs two `save_if` calls on the same row at once, outside any transaction.
async fn race(
    db: &sea_orm::DatabaseConnection,
    row: &customers::Model,
) -> (Result<String, RepoError>, Result<String, RepoError>) {
    let arrived = Arc::new(AtomicUsize::new(0));
    let save = |name: &'static str| {
        let mut r = registry();
        r.add(Racing(arrived.clone())).conventions();
        let ctx = context(db, identity(ALL), r);
        let (id, modified) = (row.id, row.modified);
        async move {
            ctx.repo::<Racing>()
                .save_if(rename(id, name), customers::Column::Modified.eq(modified))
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
    let file = FileDb::new().await;
    let db = &file.db;
    let row = insert_customer(db, "row", true).await;
    let ctx = context(db, identity(ALL), full_registry());

    let first = ctx.begin_immediate().await.unwrap();
    first
        .repo::<Customers>()
        .save(rename(row.id, "first"))
        .await
        .unwrap();
    let racing = context(db, identity(ALL), full_registry());
    let second = tokio::spawn(async move {
        racing
            .repo::<Customers>()
            .save(rename(row.id, "second"))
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
    let file = FileDb::new().await;
    let db = &file.db;
    let row = insert_customer(db, "row", true).await;

    let add_one = || {
        let ctx = context(db, identity(ALL), full_registry());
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

    fn initialize(
        t: cakedome::dome::DomeConfig<'_, customers::Entity>,
    ) -> cakedome::dome::DomeConfig<'_, customers::Entity> {
        t.conventions().association(Self::NOTES)
    }
}

type Notes = DefaultDome<customer_notes::Entity>;

async fn insert_note(db: &sea_orm::DatabaseConnection, customer: i64, body: &str) {
    customer_notes::ActiveModel {
        customer_id: Set(Some(customer)),
        body: Set(body.to_string()),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
}

async fn note_bodies(db: &sea_orm::DatabaseConnection, customer: i64) -> Vec<String> {
    customer_notes::Entity::find()
        .filter(customer_notes::Column::CustomerId.eq(customer))
        .order_by_asc(customer_notes::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|note| note.body)
        .collect()
}

/// Without row locks the delete cannot wait for an uncommitted child of another transaction; it
/// fails when it cannot take the write lock, and deletes nothing.
#[tokio::test]
async fn a_delete_all_racing_an_uncommitted_child_fails_and_deletes_nothing() {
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
        identity(&["entity.customers.*", "entity.customer_notes.*"]),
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

    assert_eq!(note_bodies(db, customer.id).await, ["a", "b", "追加"]);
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

mod string_keys {
    use crate::common::Conventions;

    use cakedome::association::HasManyOf;
    use cakedome::dome::{Dome, DomeConfig};
    use cakedome::registry::{Registry, VerifyKeysError};
    use sea_orm::entity::prelude::*;
    use sea_orm::{ConnectOptions, ConnectionTrait, DatabaseConnection};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "p")]
    pub struct Model {
        #[sea_orm(
            primary_key,
            auto_increment = false,
            column_type = "String(StringLen::N(10))"
        )]
        pub id: String,
        #[sea_orm(column_type = "String(StringLen::N(10))", nullable)]
        pub parent: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}
    impl ActiveModelBehavior for ActiveModel {}

    struct Nodes;
    impl Dome for Nodes {
        type Entity = Entity;

        fn initialize(e: DomeConfig<'_, Entity>) -> DomeConfig<'_, Entity> {
            e.conventions()
                .association(HasManyOf::<Self, Self>::new("children", Column::Parent))
        }
    }

    fn registry() -> Registry {
        let mut r = crate::common::registry();
        r.add(Nodes);
        r.verify();
        r
    }

    async fn refused(db: &DatabaseConnection, column: &str, collation: &str) {
        let Err(VerifyKeysError::Columns(problems)) = registry().verify_keys(db).await else {
            panic!("expected p.{column} to be refused");
        };
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].column, column);
        assert!(problems[0].reason.contains(collation), "{problems:?}");
    }

    #[tokio::test]
    async fn a_table_named_p_and_an_unrelated_lookup_index_are_allowed() {
        let db = crate::support::db().await;
        db.execute_unprepared(
            "CREATE TABLE p(id TEXT PRIMARY KEY, parent TEXT COLLATE binary); \
             CREATE INDEX lookup ON p(parent COLLATE NOCASE)",
        )
        .await
        .unwrap();
        registry().verify_keys(&db).await.unwrap();
    }

    #[tokio::test]
    async fn an_unindexed_foreign_key_cannot_use_a_custom_collation() {
        let mut options = ConnectOptions::new("sqlite::memory:");
        options.max_connections(1).map_sqlx_sqlite_opts(|o| {
            o.collation("sku", |a, b| a.replace('-', "").cmp(&b.replace('-', "")))
        });
        let db = crate::support::connect(options).await;
        // SQL would find A-B as a child of AB, but Rust would omit it on a round trip.
        db.execute_unprepared("CREATE TABLE p(id TEXT PRIMARY KEY, parent TEXT COLLATE sku)")
            .await
            .unwrap();
        refused(&db, "parent", "sku").await;
    }

    #[tokio::test]
    async fn a_primary_key_index_cannot_override_the_column_collation() {
        let db = crate::support::db().await;
        db.execute_unprepared(
            "CREATE TABLE p(id TEXT COLLATE BINARY NOT NULL, parent TEXT, \
             PRIMARY KEY(id COLLATE NOCASE))",
        )
        .await
        .unwrap();
        refused(&db, "id", "NOCASE").await;
    }
}

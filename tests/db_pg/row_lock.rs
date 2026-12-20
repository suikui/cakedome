//! Tests that need row locks (PostgreSQL, MySQL); the SQLite counterpart is `db/sqlite_only.rs`.

use crate::common::Conventions;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, ManyToManyOf};
use cakedome::dome::{DefaultDome, Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::patch::Patching;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{NotSet, Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
use serde_json::json;

use crate::backend::db;
use crate::common::registry;
use crate::entities::{customer_notes, customers, master_tags, orders, setting_order_tags};
use crate::relation_edit::{insert_order, raw_order};
use crate::support::{context, identity, insert_customer, insert_tag, raw_customer};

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

/// `save_if` reads the row with `SELECT … FOR UPDATE`, so a save queued behind an uncommitted one
/// waits, re-reads, finds its `modified` condition false and gets `Conflict`.
#[tokio::test]
async fn a_save_racing_an_uncommitted_save_waits_and_then_conflicts() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let ctx = context(&db, identity(ALL), full_registry());

    let first = ctx.begin().await.unwrap();
    first
        .repo::<Customers>()
        .save_if(
            rename(row.id, "first"),
            customers::Column::Modified.eq(row.modified),
        )
        .await
        .unwrap();
    // Run the second save on another connection to the same DB.
    let racing = context(&db, identity(ALL), full_registry());
    let second = tokio::spawn(async move {
        let tx = racing.begin().await.unwrap();
        let res = tx
            .repo::<Customers>()
            .save_if(
                rename(row.id, "second"),
                customers::Column::Modified.eq(row.modified),
            )
            .await;
        tx.rollback().await.unwrap();
        res.map(|_| ())
    });
    // Commit the first save while the second waits for its row lock.
    tokio::time::sleep(Duration::from_millis(300)).await;
    first.commit().await.unwrap();
    let res = second.await.unwrap();

    assert!(matches!(res, Err(RepoError::Conflict)), "{res:?}");
    let name = raw_customer(&db, row.id).await.map(|c| c.name);
    assert_eq!(name.as_deref(), Some("first"));
}

/// A row read with `lock_exclusive` in a transaction holds back another save of it until commit.
#[tokio::test]
async fn a_row_read_with_lock_exclusive_holds_back_a_save_until_commit() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let ctx = context(&db, identity(ALL), full_registry());

    let tx = ctx.begin().await.unwrap();
    let locked = tx
        .repo::<Customers>()
        .find()
        .filter(customers::Column::Id.eq(row.id))
        .lock_exclusive()
        .all()
        .await
        .unwrap();
    assert_eq!(locked.len(), 1);
    let racing = context(&db, identity(ALL), full_registry());
    let second = tokio::spawn(async move {
        racing
            .repo::<Customers>()
            .save(rename(row.id, "second"))
            .await
            .map(|m| m.name)
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!second.is_finished());
    tx.repo::<Customers>()
        .save(rename(row.id, "first"))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(second.await.unwrap().unwrap(), "second");
    assert_eq!(raw_customer(&db, row.id).await.unwrap().name, "second");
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

/// Without a transaction around it, the row lock of the first save would be released at once.
#[tokio::test]
async fn racing_saves_outside_a_transaction_do_not_both_succeed() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;

    let results = race(&db, &row).await;

    let stored = raw_customer(&db, row.id).await.unwrap().name;
    match results {
        (Ok(won), Err(RepoError::Conflict)) | (Err(RepoError::Conflict), Ok(won)) => {
            assert_eq!(stored, won);
        }
        other => panic!("{other:?}"),
    }
}

// ---- association operations ----

type Notes = DefaultDome<customer_notes::Entity>;

struct NotedCustomers;

impl NotedCustomers {
    const NOTES: HasManyOf<Self, Notes> =
        HasManyOf::new("notes", customer_notes::Column::CustomerId);
}

impl Dome for NotedCustomers {
    type Entity = customers::Entity;

    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.conventions().association(Self::NOTES)
    }
}

const NOTED: &[&str] = &["entity.customers.*", "entity.customer_notes.*"];

fn noted_context(db: &sea_orm::DatabaseConnection) -> Context {
    let mut r = registry();
    r.add(NotedCustomers);
    r.add(Notes::new()).conventions();
    r.verify();
    context(db, identity(NOTED), r)
}

fn note(body: &str) -> customer_notes::ActiveModel {
    customer_notes::ActiveModel {
        body: Set(body.to_string()),
        ..Default::default()
    }
}

async fn note_bodies(db: &sea_orm::DatabaseConnection) -> Vec<String> {
    customer_notes::Entity::find()
        .order_by_asc(customer_notes::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|n| n.body)
        .collect()
}

/// Inserts a note of `id` on another connection while `first` holds the parent.
fn spawn_second_insert(
    db: &sea_orm::DatabaseConnection,
    id: i64,
) -> tokio::task::JoinHandle<Result<(), RepoError>> {
    let racing = noted_context(db);
    tokio::spawn(async move {
        racing
            .repo::<NotedCustomers>()
            .has_many(NotedCustomers::NOTES, id)
            .insert(note("second"))
            .await
            .map(drop)
    })
}

/// An operation reads the parent with `SELECT … FOR UPDATE`, so an operation on the same parent
/// from another transaction waits for the first to commit, and neither writes the parent.
#[tokio::test]
async fn operations_on_one_parent_run_one_after_the_other() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let ctx = noted_context(&db);

    let first = ctx.begin().await.unwrap();
    first
        .repo::<NotedCustomers>()
        .has_many(NotedCustomers::NOTES, row.id)
        .insert(note("first"))
        .await
        .unwrap();
    let second = spawn_second_insert(&db, row.id);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !second.is_finished(),
        "the second operation waits for the parent"
    );
    first.commit().await.unwrap();
    second.await.unwrap().unwrap();

    assert_eq!(note_bodies(&db).await, ["first", "second"]);
    assert_eq!(raw_customer(&db, row.id).await.unwrap(), row);
}

type Tags = DefaultDome<master_tags::Entity>;
/// A new pair gets the position 0 unless one is sent.
struct OrderTags;

#[async_trait]
impl Dome for OrderTags {
    type Entity = setting_order_tags::Entity;

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut setting_order_tags::ActiveModel,
        mode: WriteMode,
        _before: Option<&setting_order_tags::Model>,
    ) -> Result<(), RepoError> {
        if mode == WriteMode::Add && matches!(am.seq, NotSet) {
            am.seq = Set(0);
        }
        Ok(())
    }
}

struct TagOrders;

impl TagOrders {
    const TAGS: ManyToManyOf<Self, OrderTags, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

impl Dome for TagOrders {
    type Entity = orders::Entity;

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::TAGS)
    }
}

fn tag_context(db: &sea_orm::DatabaseConnection) -> Context {
    let mut r = registry();
    r.add(TagOrders);
    r.add(OrderTags).conventions();
    r.add(Tags::new()).conventions();
    r.verify();
    context(
        db,
        identity(&[
            "entity.orders.*",
            "entity.setting_order_tags.*",
            "entity.master_tags.*",
        ]),
        r,
    )
}

async fn tag_ids_of(db: &sea_orm::DatabaseConnection, order_id: i64) -> Vec<i64> {
    setting_order_tags::Entity::find()
        .filter(setting_order_tags::Column::OrderId.eq(order_id))
        .order_by_asc(setting_order_tags::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.tag_id)
        .collect()
}

/// MySQL reads a transaction's plain selects from the snapshot of its first read, so the reads
/// that decide the pairs and the targets must lock to see rows committed after it.
#[tokio::test]
async fn sync_in_an_older_transaction_sees_pairs_and_targets_committed_after_its_first_read() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let early = insert_tag(&db, "early", true).await;
    let ctx = tag_context(&db);

    let tx = ctx.begin().await.unwrap();
    tx.repo::<TagOrders>().get(order.id).await.unwrap();
    let late = insert_tag(&db, "late", true).await;
    tag_context(&db)
        .repo::<TagOrders>()
        .belongs_to_many(TagOrders::TAGS, order.id)
        .attach(vec![late.id])
        .await
        .unwrap();
    let later = insert_tag(&db, "later", true).await;

    tx.repo::<TagOrders>()
        .belongs_to_many(TagOrders::TAGS, order.id)
        .sync(vec![early.id, later.id])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(tag_ids_of(&db, order.id).await, [early.id, later.id]);
}

#[tokio::test]
async fn a_parent_delete_in_an_older_transaction_sees_a_child_committed_after_its_first_read() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let ctx = noted_context(&db);

    let tx = ctx.begin().await.unwrap();
    tx.repo::<NotedCustomers>().get(row.id).await.unwrap();
    noted_context(&db)
        .repo::<NotedCustomers>()
        .has_many(NotedCustomers::NOTES, row.id)
        .insert(note("late"))
        .await
        .unwrap();

    let res = tx.repo::<NotedCustomers>().delete(row.id).await;
    assert!(
        matches!(&res, Err(RepoError::Restricted(name)) if name == "notes"),
        "{res:?}"
    );
    tx.rollback().await.unwrap();
    assert!(raw_customer(&db, row.id).await.unwrap().is_active);
    assert_eq!(note_bodies(&db).await, ["late"]);
}

/// A parent delete locks the parent before it reads the rows it manages, so it waits for an
/// operation that adds a child and then sees the child.
#[tokio::test]
async fn a_parent_delete_racing_an_operation_that_adds_a_child_waits_and_then_is_restricted() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let ctx = noted_context(&db);

    let first = ctx.begin().await.unwrap();
    first
        .repo::<NotedCustomers>()
        .has_many(NotedCustomers::NOTES, row.id)
        .insert(note("first"))
        .await
        .unwrap();
    let racing = noted_context(&db);
    let id = row.id;
    let second = tokio::spawn(async move { racing.repo::<NotedCustomers>().delete(id).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!second.is_finished(), "the delete waits for the parent");
    first.commit().await.unwrap();

    let res = second.await.unwrap();
    assert!(
        matches!(&res, Err(RepoError::Restricted(name)) if name == "notes"),
        "{res:?}"
    );
    assert!(raw_customer(&db, row.id).await.unwrap().is_active);
    assert_eq!(note_bodies(&db).await, ["first"]);
}

/// The target of a new pair is locked no more than the database's own foreign key locks it: on
/// PostgreSQL (`FOR KEY SHARE`) an update of its other columns goes on at once, while MySQL has
/// only `FOR SHARE`, so the update waits for the attach to commit.
#[tokio::test]
async fn a_target_checked_by_an_uncommitted_attach_blocks_its_update_only_on_mysql() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let tag = insert_tag(&db, "t1", true).await;
    let ctx = tag_context(&db);

    let first = ctx.begin().await.unwrap();
    first
        .repo::<TagOrders>()
        .belongs_to_many(TagOrders::TAGS, order.id)
        .attach(vec![tag.id])
        .await
        .unwrap();
    let conn: sea_orm::DatabaseConnection = (*db).clone();
    let tag_id = tag.id;
    let rename = tokio::spawn(async move {
        master_tags::Entity::update_many()
            .col_expr(
                master_tags::Column::Name,
                sea_orm::sea_query::Expr::value("改名"),
            )
            .filter(master_tags::Column::Id.eq(tag_id))
            .exec(&conn)
            .await
            .map(drop)
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let waits = !rename.is_finished();
    first.commit().await.unwrap();
    rename.await.unwrap().unwrap();

    let on_mysql = db.get_database_backend() == sea_orm::DbBackend::MySql;
    assert_eq!(waits, on_mysql, "the update waits only on MySQL");
}

struct OwnedOrders;

impl OwnedOrders {
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
}

impl Dome for OwnedOrders {
    type Entity = orders::Entity;

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::CUSTOMER)
    }
}

fn owned_context(db: &sea_orm::DatabaseConnection) -> Context {
    let mut r = full_registry();
    r.add(OwnedOrders);
    r.verify();
    context(db, identity(&["entity.orders.*", "entity.customers.*"]), r)
}

/// Values equal to the current row are left out of an update, so the row they are compared with
/// must be the latest committed one, not the snapshot MySQL keeps from the first read.
#[tokio::test]
async fn select_in_an_older_transaction_writes_over_a_key_committed_after_its_first_read() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let other = insert_customer(&db, "other", true).await;
    let ctx = owned_context(&db);

    let tx = ctx.begin().await.unwrap();
    tx.repo::<OwnedOrders>().get(order.id).await.unwrap();
    owned_context(&db)
        .repo::<OwnedOrders>()
        .belongs_to(OwnedOrders::CUSTOMER, order.id)
        .select(other.id)
        .await
        .unwrap();

    let selected = tx
        .repo::<OwnedOrders>()
        .belongs_to(OwnedOrders::CUSTOMER, order.id)
        .select(order.customer_id)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(selected.customer_id, order.customer_id);
    assert_eq!(
        raw_order(&db, order.id).await.customer_id,
        order.customer_id
    );
}

#[tokio::test]
async fn save_patch_in_an_older_transaction_writes_over_a_value_committed_after_its_first_read() {
    let db = db().await;
    let row = insert_customer(&db, "first", true).await;
    let ctx = context(&db, identity(ALL), full_registry());

    let tx = ctx.begin().await.unwrap();
    tx.repo::<Customers>().get(row.id).await.unwrap();
    context(&db, identity(ALL), full_registry())
        .repo::<Customers>()
        .save(rename(row.id, "between"))
        .await
        .unwrap();

    let repo = tx.repo::<Customers>();
    let patch = repo
        .patch(Some(row.id), &json!({"data": {"name": "first"}}))
        .await
        .unwrap();
    let saved = repo.save_patch(patch).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(saved.name, "first");
    let name = raw_customer(&db, row.id).await.map(|c| c.name);
    assert_eq!(name.as_deref(), Some("first"));
}

//! Tests that need row locks (PostgreSQL, MySQL); the SQLite counterpart is `db/sqlite_only.rs`.

use crate::common::Conventions;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use cakedome::Context;
use cakedome::association::{HasManyOf, ManyToManyOf};
use cakedome::marshal::WriteMode;
use cakedome::policy::{EntityPolicy, TablePolicy};
use cakedome::registry::RepoConfig;
use cakedome::repo::{DefaultRepo, Repo, RepoError};
use sea_orm::ActiveValue::{NotSet, Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};

use crate::backend::db;
use crate::common::registry;
use crate::entities::{
    customer_notes, customers, master_tags, order_items, orders, setting_order_tags,
};
use crate::relation_edit::{codes, insert_order, item};
use crate::relation_order::{insert_item, named, seqs_of, unique_seq_db};
use crate::support::{context, identity, insert_customer, insert_tag, raw_customer};

type Customers = DefaultRepo<customers::Entity>;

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

// ---- association edits ----

type Notes = DefaultRepo<customer_notes::Entity>;

struct NotedCustomers;

impl NotedCustomers {
    const NOTES: HasManyOf<Self, Notes> =
        HasManyOf::new("notes", customer_notes::Column::CustomerId);
}

impl Repo for NotedCustomers {
    type Entity = customers::Entity;

    fn initialize(e: RepoConfig<'_, customers::Entity>) -> RepoConfig<'_, customers::Entity> {
        e.conventions().association(Self::NOTES)
    }
}

impl TablePolicy for NotedCustomers {}
impl EntityPolicy for NotedCustomers {}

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

/// Runs a single-operation edit of `id` on another connection while `first` holds the parent.
fn spawn_second_edit(
    db: &sea_orm::DatabaseConnection,
    id: i64,
    expected: Option<chrono::DateTime<chrono::Utc>>,
) -> tokio::task::JoinHandle<Result<(), RepoError>> {
    let racing = noted_context(db);
    tokio::spawn(async move {
        let notes = racing.repo::<NotedCustomers>();
        let notes = notes.has_many(NotedCustomers::NOTES, id);
        let notes = match expected {
            Some(expected) => notes.only_if(customers::Column::Modified.eq(expected)),
            None => notes,
        };
        notes.insert(note("second")).await.map(drop)
    })
}

/// The parent is read with `SELECT … FOR UPDATE`, so a second edit of it waits for the first to
/// commit, then sees the new `modified` and gets `Conflict`.
#[tokio::test]
async fn an_edit_racing_an_uncommitted_edit_waits_and_then_conflicts() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let ctx = noted_context(&db);

    let first = ctx.begin().await.unwrap();
    let mut edit = first
        .repo::<NotedCustomers>()
        .edit_relations_if(row.id, customers::Column::Modified.eq(row.modified))
        .await
        .unwrap();
    edit.has_many(NotedCustomers::NOTES)
        .insert(note("first"))
        .await
        .unwrap();
    edit.finish().await.unwrap();
    let second = spawn_second_edit(&db, row.id, Some(row.modified));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !second.is_finished(),
        "the second edit waits for the parent"
    );
    first.commit().await.unwrap();
    let res = second.await.unwrap();

    assert!(matches!(res, Err(RepoError::Conflict)), "{res:?}");
    assert_eq!(note_bodies(&db).await, ["first"]);
}

/// Without an expected `modified`, the second edit waits and then runs after the first.
#[tokio::test]
async fn edits_of_one_parent_without_a_lock_check_run_one_after_the_other() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let ctx = noted_context(&db);

    let first = ctx.begin().await.unwrap();
    let mut edit = first
        .repo::<NotedCustomers>()
        .edit_relations(row.id)
        .await
        .unwrap();
    edit.has_many(NotedCustomers::NOTES)
        .insert(note("first"))
        .await
        .unwrap();
    let touched = edit.finish().await.unwrap();
    let second = spawn_second_edit(&db, row.id, None);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !second.is_finished(),
        "the second edit waits for the parent"
    );
    first.commit().await.unwrap();
    second.await.unwrap().unwrap();

    assert_eq!(note_bodies(&db).await, ["first", "second"]);
    let stored = raw_customer(&db, row.id).await.unwrap();
    assert!(stored.modified > touched.modified);
}

type Items = DefaultRepo<order_items::Entity>;

struct ItemOrders;

impl ItemOrders {
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
}

impl Repo for ItemOrders {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.conventions().association(Self::ITEMS)
    }
}

impl TablePolicy for ItemOrders {}
impl EntityPolicy for ItemOrders {}

fn item_context(db: &sea_orm::DatabaseConnection) -> Context {
    let mut r = registry();
    r.add(ItemOrders);
    r.add(Items::new()).conventions();
    r.verify();
    context(
        db,
        identity(&["entity.orders.*", "entity.order_items.*"]),
        r,
    )
}

fn spawn_reorder(
    db: &sea_orm::DatabaseConnection,
    order_id: i64,
    ids: Vec<i64>,
) -> tokio::task::JoinHandle<Result<(), RepoError>> {
    let racing = item_context(db);
    tokio::spawn(async move {
        racing
            .repo::<ItemOrders>()
            .has_many(ItemOrders::ITEMS, order_id)
            .reorder(ids)
            .await
    })
}

/// A reorder sent while another edit of the parent adds a child waits for it, and then fails
/// because the new child is left out.
#[tokio::test]
async fn a_reorder_racing_an_edit_that_adds_a_child_waits_and_then_needs_it() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", 1, true).await;
    let b = insert_item(&db, order.id, "b", 2, true).await;
    let ctx = item_context(&db);

    let first = ctx.begin().await.unwrap();
    let mut edit = first
        .repo::<ItemOrders>()
        .edit_relations(order.id)
        .await
        .unwrap();
    edit.has_many(ItemOrders::ITEMS)
        .insert(order_items::ActiveModel {
            seq: Set(3),
            ..item("c")
        })
        .await
        .unwrap();
    edit.finish().await.unwrap();
    let second = spawn_reorder(&db, order.id, vec![b.id, a.id]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!second.is_finished(), "the reorder waits for the parent");
    first.commit().await.unwrap();

    assert_eq!(
        codes(second.await.unwrap()),
        [("items".to_string(), "incomplete")]
    );
    assert_eq!(
        seqs_of(&db, order.id).await,
        named(&[("a", 1), ("b", 2), ("c", 3)])
    );
}

/// Two reorders of one parent run one after the other, so the swaps of a unique position do not
/// meet.
#[tokio::test]
async fn racing_reorders_run_one_after_the_other_past_a_unique_position() {
    let db = unique_seq_db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", 1, true).await;
    let b = insert_item(&db, order.id, "b", 2, true).await;
    let c = insert_item(&db, order.id, "c", 3, true).await;
    let ctx = item_context(&db);

    let first = ctx.begin().await.unwrap();
    first
        .repo::<ItemOrders>()
        .has_many(ItemOrders::ITEMS, order.id)
        .reorder(vec![c.id, b.id, a.id])
        .await
        .unwrap();
    let second = spawn_reorder(&db, order.id, vec![b.id, c.id, a.id]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !second.is_finished(),
        "the second reorder waits for the parent"
    );
    first.commit().await.unwrap();

    second.await.unwrap().unwrap();
    assert_eq!(
        seqs_of(&db, order.id).await,
        named(&[("a", 3), ("b", 1), ("c", 2)])
    );
}

type Tags = DefaultRepo<master_tags::Entity>;
/// A new pair gets the position 0 unless one is sent.
struct OrderTags;

#[async_trait]
impl Repo for OrderTags {
    type Entity = setting_order_tags::Entity;

    async fn before_rules(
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

impl TablePolicy for OrderTags {}
impl EntityPolicy for OrderTags {}

struct TagOrders;

impl TagOrders {
    const TAGS: ManyToManyOf<Self, OrderTags, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

impl Repo for TagOrders {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.conventions().association(Self::TAGS)
    }
}

impl TablePolicy for TagOrders {}
impl EntityPolicy for TagOrders {}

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

/// A parent delete locks the parent before it reads the rows it manages, so it waits for an edit
/// that adds a child and then sees the child.
#[tokio::test]
async fn a_parent_delete_racing_an_edit_that_adds_a_child_waits_and_then_is_restricted() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let ctx = noted_context(&db);

    let first = ctx.begin().await.unwrap();
    let mut edit = first
        .repo::<NotedCustomers>()
        .edit_relations(row.id)
        .await
        .unwrap();
    edit.has_many(NotedCustomers::NOTES)
        .insert(note("first"))
        .await
        .unwrap();
    edit.finish().await.unwrap();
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

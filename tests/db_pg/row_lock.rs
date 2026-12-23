//! Tests that need row locks (PostgreSQL, MySQL); the SQLite counterpart is `db/sqlite_only.rs`.

use crate::common::Conventions;
use crate::common::PlainDome;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cakedome::association::{BelongsToOf, HasManyOf, HasOneOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::patch::Patching;
use cakedome::policy::Action;
use cakedome::repo::{FindOptions, FindQuery, RepoError};
use cakedome::{Context, Transaction};
use sea_orm::ActiveValue::{NotSet, Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, EntityTrait,
    IsolationLevel, PaginatorTrait, QueryFilter, QueryOrder,
};
use serde_json::json;
use tokio::sync::Barrier;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::backend::db;
use crate::common::{columns, registry};
use crate::entities::{
    customer_billings, customer_notes, customers, master_tags, orders, setting_order_tags,
};
use crate::relation_edit::{insert_order, raw_order};
use crate::support::{
    context, insert_customer, insert_tag, past, raw_customer, system_context, user,
};

type Customers = PlainDome<customers::Entity>;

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
    let ctx = context(&db, user(ALL), full_registry());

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
    let racing = context(&db, user(ALL), full_registry());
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
    let ctx = context(&db, user(ALL), full_registry());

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
    let racing = context(&db, user(ALL), full_registry());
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

/// Runs two `save_if` calls on the same row at once, outside any transaction.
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

type Notes = PlainDome<customer_notes::Entity>;

/// Refuses to delete a customer that has a note.
struct NotedCustomers;

impl NotedCustomers {
    const NOTES: HasManyOf<Self, Notes> =
        HasManyOf::new("notes", customer_notes::Column::CustomerId);
}

#[async_trait]
impl Dome for NotedCustomers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.conventions().association(Self::NOTES)
    }

    async fn before_delete(
        &self,
        ctx: &Context,
        customer: &customers::Model,
    ) -> Result<(), RepoError> {
        let notes = customer_notes::Entity::find()
            .filter(customer_notes::Column::CustomerId.eq(customer.id))
            .count(&ctx.conn())
            .await?;
        if notes > 0 {
            return Err(RepoError::Restricted);
        }
        Ok(())
    }
}

const NOTED: &[&str] = &["entity.customers.*", "entity.customer_notes.*"];

fn noted_context(db: &sea_orm::DatabaseConnection) -> Context {
    let mut r = registry();
    r.add(NotedCustomers);
    r.add(Notes::new()).conventions();
    r.verify();
    context(db, user(NOTED), r)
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

/// An operation locks the parent as an UPDATE of it does, so an operation on the same parent from
/// another transaction waits for the first to commit, and neither writes the parent.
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

type Tags = PlainDome<master_tags::Entity>;
/// A new pair gets the position 0 unless one is sent.
struct OrderTags;

#[async_trait]
impl Dome for OrderTags {
    type Entity = setting_order_tags::Entity;

    crate::common::can_by_user!();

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

    crate::common::can_by_user!();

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
        user(&[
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

/// The pairs are read without a lock. On MySQL that is the snapshot of the transaction's first read
/// unless the transaction is READ COMMITTED, the default of PostgreSQL.
#[tokio::test]
async fn sync_in_a_read_committed_transaction_sees_pairs_committed_after_its_first_read() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let early = insert_tag(&db, "early", true).await;
    let ctx = tag_context(&db);

    let tx = ctx.begin_with(IsolationLevel::ReadCommitted).await.unwrap();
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
async fn before_delete_sees_a_child_committed_after_the_first_read_of_the_transaction() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let ctx = noted_context(&db);

    let tx = ctx.begin_with(IsolationLevel::ReadCommitted).await.unwrap();
    tx.repo::<NotedCustomers>().get(row.id).await.unwrap();
    noted_context(&db)
        .repo::<NotedCustomers>()
        .has_many(NotedCustomers::NOTES, row.id)
        .insert(note("late"))
        .await
        .unwrap();

    let res = tx.repo::<NotedCustomers>().delete(row.id).await;
    assert!(matches!(res, Err(RepoError::Restricted)), "{res:?}");
    tx.rollback().await.unwrap();
    assert!(raw_customer(&db, row.id).await.unwrap().is_active);
    assert_eq!(note_bodies(&db).await, ["late"]);
}

/// A parent delete locks the parent before `before_delete`, so it waits for an operation that adds
/// a child, and the hook then sees the child.
#[tokio::test]
async fn a_parent_delete_racing_an_operation_that_adds_a_child_waits_and_then_sees_it() {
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
    assert!(matches!(res, Err(RepoError::Restricted)), "{res:?}");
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

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::CUSTOMER)
    }
}

fn owned_context(db: &sea_orm::DatabaseConnection) -> Context {
    let mut r = full_registry();
    r.add(OwnedOrders);
    r.verify();
    context(db, user(&["entity.orders.*", "entity.customers.*"]), r)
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
    let ctx = context(&db, user(ALL), full_registry());

    let tx = ctx.begin().await.unwrap();
    tx.repo::<Customers>().get(row.id).await.unwrap();
    context(&db, user(ALL), full_registry())
        .repo::<Customers>()
        .save(rename(row.id, "between"))
        .await
        .unwrap();

    let repo = tx.repo::<Customers>();
    let patch = repo
        .patch(Some(row.id), &columns(json!({"name": "first"})))
        .await
        .unwrap();
    let saved = repo.save_patch(patch).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(saved.name, "first");
    let name = raw_customer(&db, row.id).await.map(|c| c.name);
    assert_eq!(name.as_deref(), Some("first"));
}

// ---- save, update and touch ----

/// A statement that another connection runs while `before_save` runs, and its task.
#[derive(Clone)]
struct Interference {
    db: DatabaseConnection,
    sql: &'static str,
    running: Arc<Mutex<Option<JoinHandle<()>>>>,
}

/// Rows named "locked" cannot be edited.
struct Guarded(Option<Interference>);

#[async_trait]
impl Dome for Guarded {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    async fn row_access(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::Edit => Condition::all().add(customers::Column::Name.ne("locked")),
            _ => Condition::all(),
        })
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        _am: &mut customers::ActiveModel,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        let Some(Interference { db, sql, running }) = self.0.clone() else {
            return Ok(());
        };
        let other = tokio::spawn(async move {
            db.execute_unprepared(sql).await.unwrap();
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !other.is_finished(),
            "`{sql}` changed the row between its check and its update"
        );
        *running.lock().unwrap() = Some(other);
        Ok(())
    }
}

fn guarded_context(db: &DatabaseConnection, interference: Option<Interference>) -> Context {
    let mut r = registry();
    r.add(Guarded(interference)).conventions();
    context(db, user(ALL), r)
}

fn numbered() -> customers::ActiveModel {
    customers::ActiveModel {
        account_no: Set(Some(5)),
        ..Default::default()
    }
}

const LOCK_ROWS: &str = "UPDATE customers SET name = 'locked'";
const DELETE_SOFTLY: &str = "UPDATE customers SET is_active = FALSE";

/// `row_access` and soft delete are checked on the row the update writes.
#[tokio::test]
async fn another_connection_cannot_change_a_row_between_its_check_and_its_update() {
    let db = db().await;
    for sql in [LOCK_ROWS, DELETE_SOFTLY, "DELETE FROM customers"] {
        let row = insert_customer(&db, "row", true).await;
        let interference = Interference {
            db: db.clone(),
            sql,
            running: Arc::default(),
        };
        let ctx = guarded_context(&db, Some(interference.clone()));

        let saved = ctx
            .repo::<Guarded>()
            .update(row.id, numbered())
            .await
            .unwrap();

        assert_eq!(
            (saved.name.as_str(), saved.is_active, saved.account_no),
            ("row", true, Some(5)),
            "{sql}"
        );
        let other = interference.running.lock().unwrap().take().unwrap();
        other.await.unwrap();
    }
}

/// MySQL's plain reads come from the snapshot of the transaction's first read.
#[tokio::test]
async fn an_update_and_a_touch_in_an_older_transaction_check_the_latest_row() {
    let db = db().await;
    for (sql, touching) in [
        (LOCK_ROWS, false),
        (LOCK_ROWS, true),
        (DELETE_SOFTLY, false),
        (DELETE_SOFTLY, true),
    ] {
        let row = insert_customer(&db, "row", true).await;
        let ctx = guarded_context(&db, None);
        let tx = ctx.begin().await.unwrap();
        let repo = tx.repo::<Guarded>();
        repo.get(row.id).await.unwrap();
        db.execute_unprepared(sql).await.unwrap();

        let written = if touching {
            repo.touch(row.id).await
        } else {
            repo.update(row.id, numbered()).await
        };
        tx.rollback().await.unwrap();

        assert!(
            matches!(written, Err(RepoError::NotFound)),
            "{sql}, touching: {touching}: {written:?}"
        );
        let stored = raw_customer(&db, row.id).await.unwrap();
        assert_eq!((stored.account_no, stored.modified), (None, row.modified));
    }
}

#[tokio::test]
async fn a_touch_waits_for_an_uncommitted_change_and_checks_the_changed_row() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let ctx = guarded_context(&db, None);

    let first = ctx.begin().await.unwrap();
    first.conn().execute_unprepared(LOCK_ROWS).await.unwrap();
    let racing = guarded_context(&db, None);
    let second = tokio::spawn(async move { racing.repo::<Guarded>().touch(row.id).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!second.is_finished());
    first.commit().await.unwrap();

    let touched = second.await.unwrap();
    assert!(matches!(touched, Err(RepoError::NotFound)), "{touched:?}");
    let stored = raw_customer(&db, row.id).await.unwrap();
    assert_eq!(stored.modified, row.modified);
}

/// A row that refers to this one holds a shared lock on it until it is committed. On PostgreSQL an
/// update that keeps the key does not wait for that lock. MySQL has only `FOR SHARE`, which holds
/// back every update.
#[tokio::test]
async fn an_update_does_not_wait_for_an_uncommitted_row_that_refers_to_it() {
    let db = db().await;
    if db.get_database_backend() == sea_orm::DbBackend::MySql {
        return;
    }
    let customer = insert_customer(&db, "row", true).await;
    let ctx = owned_context(&db);
    let tx = ctx.begin().await.unwrap();
    tx.repo::<OwnedOrders>()
        .save(orders::ActiveModel {
            customer_id: Set(customer.id),
            title: Set("注文".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();

    let other = owned_context(&db);
    let repo = other.repo::<Customers>();
    let updated = timeout(
        Duration::from_secs(5),
        repo.save(rename(customer.id, "new")),
    );
    assert_eq!(updated.await.expect("the save waits").unwrap().name, "new");
    let touched = timeout(Duration::from_secs(5), repo.touch(customer.id));
    touched.await.expect("the touch waits").unwrap();
    tx.commit().await.unwrap();
}

/// What a transaction got after it waited for the row `id`, which the other one holds.
struct AfterWaiting {
    failed: bool,
    reads: bool,
    commits: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Waiting {
    Touch,
    LockedRead,
    DirectStatement,
    TouchInSavepoint,
    TouchBesideSave,
}

async fn wait_for(tx: Transaction, id: i64, how: Waiting) -> AfterWaiting {
    let repo = tx.repo::<Customers>();
    let failed = match how {
        Waiting::Touch => repo.touch(id).await.is_err(),
        Waiting::LockedRead => {
            let find = repo.find().filter(customers::Column::Id.eq(id));
            find.lock_exclusive().all().await.is_err()
        }
        Waiting::DirectStatement => {
            let update = format!("UPDATE customers SET email = 'direct' WHERE id = {id}");
            tx.conn().execute_unprepared(&update).await.is_err()
        }
        Waiting::TouchInSavepoint => {
            let savepoint = tx.begin().await.unwrap();
            let touched = savepoint.repo::<Customers>().touch(id).await;
            savepoint.finish(touched).await.is_err()
        }
        Waiting::TouchBesideSave => {
            let beside = customers::ActiveModel {
                name: Set(format!("beside {id}")),
                ..Default::default()
            };
            let (touched, _) = tokio::join!(repo.touch(id), repo.save(beside));
            touched.is_err()
        }
    };
    AfterWaiting {
        failed,
        reads: repo.find().all().await.is_ok(),
        commits: tx.commit().await.is_ok(),
    }
}

/// The application ignores the error of the victim here. MySQL ends the whole transaction of the
/// victim, so there not even a savepoint keeps what came before it.
#[tokio::test]
async fn a_commit_after_an_ignored_deadlock_succeeds_only_if_the_earlier_rows_are_kept() {
    for how in [
        Waiting::Touch,
        Waiting::LockedRead,
        Waiting::DirectStatement,
        Waiting::TouchInSavepoint,
        Waiting::TouchBesideSave,
    ] {
        let db = db().await;
        let x = insert_customer(&db, "x", true).await;
        let y = insert_customer(&db, "y", true).await;
        let ctx = context(&db, user(ALL), full_registry());
        let (a, b) = (ctx.begin().await.unwrap(), ctx.begin().await.unwrap());
        for (tx, name, held) in [(&a, "a", x.id), (&b, "b", y.id)] {
            let repo = tx.repo::<Customers>();
            let added = customers::ActiveModel {
                name: Set(name.to_string()),
                ..Default::default()
            };
            repo.save(added).await.unwrap();
            repo.touch(held).await.unwrap();
        }

        let (a, b) = tokio::join!(wait_for(a, y.id, how), wait_for(b, x.id, how));

        assert!(
            a.failed != b.failed,
            "{how:?}: one of the two is the victim"
        );
        let on_mysql = db.get_database_backend() == sea_orm::DbBackend::MySql;
        let stored = customers::Entity::find().all(&*db).await.unwrap();
        for (result, name, waited) in [(a, "a", y.id), (b, "b", x.id)] {
            let kept = stored.iter().any(|c| c.name == name);
            let beside = stored.iter().any(|c| c.name == format!("beside {waited}"));
            assert_eq!(beside, kept && how == Waiting::TouchBesideSave, "{name}");
            let undone_alone = how == Waiting::TouchInSavepoint && !on_mysql;
            assert_eq!(kept, !result.failed || undone_alone, "{name}, {how:?}");
            assert_eq!(result.commits, kept, "{name}, {how:?}");
            assert_eq!(result.reads, kept, "{name}, {how:?}");
        }
    }
}

// ---- operations on the rows of a parent ----

/// Customers with notes (hasMany), a billing (hasOne) and orders that belong to them.
struct Accounts;

impl Accounts {
    const NOTES: HasManyOf<Self, Notes> =
        HasManyOf::new("notes", customer_notes::Column::CustomerId);
    const BILLING: HasOneOf<Self, Billings> =
        HasOneOf::new("billing", customer_billings::Column::CustomerId);
}

impl Dome for Accounts {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.conventions()
            .association(Self::NOTES)
            .association(Self::BILLING)
    }
}

struct AccountOrders;

impl Dome for AccountOrders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(BelongsToOf::<Self, Accounts>::new(
                "customer",
                orders::Column::CustomerId,
            ))
    }
}

/// The first read through the Dome lets another connection insert a billing of `customer` first.
#[derive(Default)]
struct Billings {
    other: Option<(DatabaseConnection, i64)>,
    done: AtomicBool,
}

#[async_trait]
impl Dome for Billings {
    type Entity = customer_billings::Entity;

    crate::common::can_by_user!();

    fn initialize(
        e: DomeConfig<'_, customer_billings::Entity>,
    ) -> DomeConfig<'_, customer_billings::Entity> {
        e.conventions()
    }

    async fn before_find(
        &self,
        _ctx: &Context,
        _query: &mut FindQuery<customer_billings::Entity>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        if let Some((db, customer)) = &self.other
            && !self.done.swap(true, Ordering::SeqCst)
        {
            let other = customer_billings::ActiveModel {
                customer_id: Set(*customer),
                created: Set(past()),
                modified: Set(past()),
                ..billing("other")
            };
            other.insert(db).await?;
        }
        Ok(())
    }
}

fn billing(name: &str) -> customer_billings::ActiveModel {
    customer_billings::ActiveModel {
        billing_name: Set(name.to_string()),
        ..Default::default()
    }
}

fn account_context(db: &DatabaseConnection, billings: Billings) -> Context {
    let mut r = registry();
    r.add(Accounts);
    r.add(Notes::new()).conventions();
    r.add(billings);
    r.add(AccountOrders);
    r.verify();
    system_context(db, r)
}

/// MySQL locks the gap where a locking read finds no row, and an insert into it by another
/// transaction then waits, so two of them end in a deadlock.
#[tokio::test]
async fn the_first_rows_of_one_parent_do_not_hold_back_those_of_another() {
    let db = db().await;
    let tag = insert_tag(&db, "t1", true).await.id;
    let attach = async |ctx: &Context, order: i64| {
        let repo = ctx.repo::<TagOrders>();
        let links = repo.belongs_to_many(TagOrders::TAGS, order);
        links.attach(vec![tag]).await.unwrap();
    };
    let insert_or_update = async |ctx: &Context, customer: i64| {
        let repo = ctx.repo::<Accounts>();
        let one = repo.has_one(Accounts::BILLING, customer);
        let savepoint = ctx.begin().await.unwrap();
        let updated = savepoint
            .repo::<Accounts>()
            .has_one(Accounts::BILLING, customer)
            .update(billing("changed"))
            .await;
        assert!(matches!(updated, Err(RepoError::NotFound)), "{updated:?}");
        savepoint.rollback().await.unwrap();
        one.insert(billing("new")).await.unwrap();
    };
    let (x, y) = (insert_order(&db, "x").await, insert_order(&db, "y").await);

    let ctx = tag_context(&db);
    let first = ctx.begin().await.unwrap();
    attach(&first, x.id).await;
    let second = timeout(Duration::from_secs(5), attach(&ctx, y.id));
    second.await.expect("the attach waits");
    first.commit().await.unwrap();

    let ctx = account_context(&db, Billings::default());
    let first = ctx.begin().await.unwrap();
    insert_or_update(&first, x.customer_id).await;
    let second = ctx.begin().await.unwrap();
    let other = timeout(
        Duration::from_secs(5),
        insert_or_update(&second, y.customer_id),
    );
    other.await.expect("the insert waits");
    second.commit().await.unwrap();
    first.commit().await.unwrap();
}

/// The shared lock that each save takes on the parent does not hold back the lock of an operation
/// on PostgreSQL. MySQL has no such lock, so there the application locks the parent first.
#[tokio::test]
async fn saving_a_child_and_then_operating_on_its_parent_does_not_deadlock() {
    let db = db().await;
    let on_mysql = db.get_database_backend() == sea_orm::DbBackend::MySql;
    for lock_first in [false, true] {
        if on_mysql && !lock_first {
            continue;
        }
        let customer = insert_customer(&db, "row", true).await.id;
        let both_saved = Arc::new(Barrier::new(2));
        let run = |ctx: Context, both_saved: Arc<Barrier>| async move {
            let tx = ctx.begin().await.unwrap();
            let accounts = tx.repo::<Accounts>();
            if lock_first {
                let row = accounts.find().filter(customers::Column::Id.eq(customer));
                row.lock_exclusive().all().await.unwrap();
            }
            let order = orders::ActiveModel {
                customer_id: Set(customer),
                title: Set("注文".to_string()),
                ..Default::default()
            };
            tx.repo::<AccountOrders>().save(order).await.unwrap();
            if !lock_first {
                both_saved.wait().await;
            }
            let notes = accounts.has_many(Accounts::NOTES, customer);
            let added = notes.insert(note("added")).await.map(drop);
            tx.finish(added).await
        };
        let one = run(
            account_context(&db, Billings::default()),
            both_saved.clone(),
        );
        let two = run(account_context(&db, Billings::default()), both_saved);

        let (one, two) = tokio::join!(tokio::spawn(one), tokio::spawn(two));

        one.unwrap().unwrap();
        two.unwrap().unwrap();
    }
}

/// With only a shared lock on the parent, MySQL could not let either transaction update it.
#[tokio::test]
async fn adding_a_child_and_then_updating_the_parent_does_not_deadlock() {
    let db = db().await;
    let customer = insert_customer(&db, "row", true).await.id;
    let run = |ctx: Context| async move {
        let tx = ctx.begin().await.unwrap();
        let accounts = tx.repo::<Accounts>();
        let notes = accounts.has_many(Accounts::NOTES, customer);
        notes.insert(note("added")).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let touched = accounts.touch(customer).await.map(drop);
        tx.finish(touched).await
    };
    let one = run(account_context(&db, Billings::default()));
    let two = run(account_context(&db, Billings::default()));

    let (one, two) = tokio::join!(tokio::spawn(one), tokio::spawn(two));

    one.unwrap().unwrap();
    two.unwrap().unwrap();
    assert_eq!(note_bodies(&db).await, ["added", "added"]);
}

/// The unique index keeps a pair single: a pair saved outside `attach` is not waited for when the
/// pairs are read.
#[tokio::test]
async fn attaching_a_pair_that_another_transaction_is_saving_is_a_duplicate() {
    let db = db().await;
    let unique = "CREATE UNIQUE INDEX ux_pairs ON setting_order_tags (order_id, tag_id)";
    db.execute_unprepared(unique).await.unwrap();
    let order = insert_order(&db, "注文").await.id;
    let tag = insert_tag(&db, "t1", true).await.id;
    let ctx = tag_context(&db);

    let first = ctx.begin().await.unwrap();
    let pair = setting_order_tags::ActiveModel {
        order_id: Set(order),
        tag_id: Set(tag),
        ..Default::default()
    };
    first.repo::<OrderTags>().insert(pair).await.unwrap();
    let racing = tag_context(&db);
    let second = tokio::spawn(async move {
        let repo = racing.repo::<TagOrders>();
        let links = repo.belongs_to_many(TagOrders::TAGS, order);
        links.attach(vec![tag]).await
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    first.commit().await.unwrap();

    let attached = second.await.unwrap();
    assert!(
        matches!(attached, Err(RepoError::Duplicate)),
        "{attached:?}"
    );
    assert_eq!(tag_ids_of(&db, order).await, [tag]);
}

/// The rows of a hasOne are read twice, with and without the permissions. A row committed between
/// the two reads is a second row, not a hidden one.
#[tokio::test]
async fn a_has_one_row_committed_between_the_two_reads_is_a_duplicate_and_not_forbidden() {
    let db = db().await;
    let customer = insert_customer(&db, "row", true).await.id;
    let billings = Billings {
        other: Some((db.clone(), customer)),
        done: AtomicBool::new(false),
    };
    let ctx = account_context(&db, billings);
    let accounts = ctx.repo::<Accounts>();

    let inserted = accounts
        .has_one(Accounts::BILLING, customer)
        .insert(billing("mine"))
        .await;

    let duplicate = match &inserted {
        Err(RepoError::Duplicate) => true,
        Err(RepoError::Validation(errors)) => {
            errors.0.keys().eq(["billing"]) && errors.0["billing"][0].code == "duplicate"
        }
        _ => false,
    };
    assert!(duplicate, "{inserted:?}");
}

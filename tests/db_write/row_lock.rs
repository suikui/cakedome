//! Writes that race each other, and the rows that an application locks with `lock_exclusive`
//! (PostgreSQL, MySQL); the SQLite counterpart is `sqlite_only.rs`.

use crate::common::Conventions;
use crate::common::PlainDome;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cakedome::association::{BelongsToOf, HasManyOf, HasOneOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::policy::Action;
use cakedome::repo::{FindOptions, FindQuery, RepoError};
use cakedome::{Context, Transaction};
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbBackend,
    EntityTrait, IsolationLevel, PaginatorTrait, QueryFilter, QueryOrder,
};
use tokio::sync::Barrier;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::backend::{db, runs_on};
use crate::common::registry;
use crate::entities::{
    customer_billings, customer_notes, customers, master_tags, orders, setting_order_tags,
};
use crate::support::{
    context, insert_customer, insert_order_of_new_customer, insert_tag, note_bodies, past,
    raw_customer, rename, system_context, user,
};

type Customers = PlainDome<customers::Entity>;

const ALL: &[&str] = &["entity.customers.*"];

fn full_registry() -> cakedome::registry::Registry {
    let mut r = registry();
    r.add(Customers::new()).conventions();
    r
}

/// The second save finds its condition true, as it cannot see the uncommitted row. Its UPDATE then
/// waits and checks the condition again on the committed row.
#[tokio::test]
async fn a_save_racing_an_uncommitted_save_waits_and_then_conflicts() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let ctx = context(&db, user(ALL), full_registry());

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
    // Run the second save on another connection to the same DB.
    let racing = context(&db, user(ALL), full_registry());
    let second = tokio::spawn(async move {
        let tx = racing.begin().await.unwrap();
        let res = tx
            .repo::<Customers>()
            .update_if(
                row.id,
                rename(row.id, "second"),
                customers::Column::Modified.eq(row.modified),
            )
            .await;
        tx.rollback().await.unwrap();
        res.map(|_| ())
    });
    // Commit the first save while the UPDATE of the second waits for it.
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
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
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
            .update(row.id, rename(row.id, "second"))
            .await
            .map(|m| m.name)
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!second.is_finished());
    tx.repo::<Customers>()
        .update(row.id, rename(row.id, "first"))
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

/// Both saves find the condition true before either writes.
#[tokio::test]
async fn racing_saves_outside_a_transaction_do_not_both_succeed() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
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

async fn lock_customer<D: Dome<Entity = customers::Entity>>(ctx: &Context, id: i64) {
    let find = ctx.repo::<D>().find().filter(customers::Column::Id.eq(id));
    assert_eq!(find.lock_exclusive().all().await.unwrap().len(), 1);
}

#[tokio::test]
async fn operations_on_one_parent_do_not_wait_for_each_other() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let ctx = noted_context(&db);
    let add = async |ctx: &Context, body: &str| {
        let repo = ctx.repo::<NotedCustomers>();
        let notes = repo.has_many(NotedCustomers::NOTES, row.id);
        notes.insert(note(body)).await.unwrap();
    };

    let first = ctx.begin().await.unwrap();
    add(&first, "first").await;
    let second = timeout(Duration::from_secs(5), add(&ctx, "second"));
    second.await.expect("the second operation waits");
    first.commit().await.unwrap();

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
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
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
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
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

/// `before_delete` counts the children. Without the lock it could count before the other transaction
/// commits one.
#[tokio::test]
async fn a_delete_that_locks_the_parent_first_sees_a_child_added_under_the_same_lock() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let ctx = noted_context(&db);

    let first = ctx.begin().await.unwrap();
    lock_customer::<NotedCustomers>(&first, row.id).await;
    first
        .repo::<NotedCustomers>()
        .has_many(NotedCustomers::NOTES, row.id)
        .insert(note("first"))
        .await
        .unwrap();
    let racing = noted_context(&db);
    let id = row.id;
    let second = tokio::spawn(async move {
        let tx = racing.begin().await.unwrap();
        lock_customer::<NotedCustomers>(&tx, id).await;
        let deleted = tx.repo::<NotedCustomers>().delete(id).await;
        tx.finish(deleted).await
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!second.is_finished(), "the delete waits for the parent");
    first.commit().await.unwrap();

    let res = second.await.unwrap();
    assert!(matches!(res, Err(RepoError::Restricted)), "{res:?}");
    assert!(raw_customer(&db, row.id).await.unwrap().is_active);
    assert_eq!(note_bodies(&db).await, ["first"]);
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

#[tokio::test]
async fn a_row_locked_first_does_not_change_between_the_checks_of_an_update_and_the_write() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    let db = db().await;
    for sql in [LOCK_ROWS, DELETE_SOFTLY, "DELETE FROM customers"] {
        let row = insert_customer(&db, "row", true).await;
        let interference = Interference {
            db: db.clone(),
            sql,
            running: Arc::default(),
        };
        let ctx = guarded_context(&db, Some(interference.clone()));

        let tx = ctx.begin().await.unwrap();
        lock_customer::<Guarded>(&tx, row.id).await;
        let saved = tx.repo::<Guarded>().update(row.id, numbered()).await;
        let saved = tx.finish(saved).await.unwrap();

        assert_eq!(
            (saved.name.as_str(), saved.is_active, saved.account_no),
            ("row", true, Some(5)),
            "{sql}"
        );
        let other = interference.running.lock().unwrap().take().unwrap();
        other.await.unwrap();
    }
}

/// With MySQL's own default, REPEATABLE READ, the row would be read as it was at the first read.
#[tokio::test]
async fn an_update_and_a_touch_in_a_read_committed_transaction_check_the_latest_row() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    let db = db().await;
    for (sql, touching) in [
        (LOCK_ROWS, false),
        (LOCK_ROWS, true),
        (DELETE_SOFTLY, false),
        (DELETE_SOFTLY, true),
    ] {
        let row = insert_customer(&db, "row", true).await;
        let ctx = guarded_context(&db, None);
        let tx = ctx.begin_with(IsolationLevel::ReadCommitted).await.unwrap();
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
async fn a_touch_or_update_of_a_row_that_another_transaction_deletes_waits_and_is_not_found() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    let db = db().await;
    for (delete, touching) in [
        ("DELETE FROM customers", true),
        ("DELETE FROM customers", false),
        (DELETE_SOFTLY, true),
        (DELETE_SOFTLY, false),
    ] {
        let row = insert_customer(&db, "row", true).await;
        let ctx = context(&db, user(ALL), full_registry());

        let first = ctx.begin().await.unwrap();
        first.conn().execute_unprepared(delete).await.unwrap();
        let racing = context(&db, user(ALL), full_registry());
        let second = tokio::spawn(async move {
            let repo = racing.repo::<Customers>();
            if touching {
                repo.touch(row.id).await
            } else {
                repo.update(row.id, numbered()).await
            }
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!second.is_finished());
        first.commit().await.unwrap();

        let written = second.await.unwrap();
        assert!(
            matches!(written, Err(RepoError::NotFound)),
            "{delete}, touching: {touching}: {written:?}"
        );
    }
}

/// Counts the calls of `after_delete` and `after_restore`.
struct Counted(Arc<AtomicUsize>);

#[async_trait]
impl Dome for Counted {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.conventions()
    }

    async fn after_delete(&self, _: &Context, _: &customers::Model) -> Result<(), RepoError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn after_restore(&self, _: &Context, _: &customers::Model) -> Result<(), RepoError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// The second transaction reads the row before the first one commits, and its UPDATE waits.
#[tokio::test]
async fn a_row_is_soft_deleted_or_restored_by_only_one_of_two_transactions() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    let db = db().await;
    for restoring in [false, true] {
        let row = insert_customer(&db, "row", !restoring).await;
        let calls = Arc::new(AtomicUsize::new(0));
        let mut r = registry();
        r.add(Counted(calls.clone()));
        let ctx = system_context(&db, r);
        let change = async move |tx: &Transaction| {
            let repo = tx.repo::<Counted>();
            if restoring {
                repo.restore(row.id).await.map(|_| ())
            } else {
                repo.delete(row.id).await
            }
        };

        let first = ctx.begin().await.unwrap();
        let second = ctx.begin().await.unwrap();
        change(&first).await.unwrap();
        let (late, ()) = tokio::join!(change(&second), async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            first.commit().await.unwrap();
        });
        second.rollback().await.unwrap();

        assert!(matches!(late, Err(RepoError::NotFound)), "{late:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "restoring: {restoring}");
        let stored = raw_customer(&db, row.id).await.unwrap();
        assert_eq!(stored.is_active, restoring);
    }
}

/// An edit that changes no column of the row itself, such as of its children only.
#[tokio::test]
async fn of_two_edits_that_only_touch_a_locked_row_the_second_sees_the_new_modified() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let read_at = row.modified;
    let edit = async move |tx: &Transaction| -> Result<(), RepoError> {
        let repo = tx.repo::<Customers>();
        let find = repo.find().filter(customers::Column::Id.eq(row.id));
        let locked = find.lock_exclusive().all().await?;
        if locked[0].modified != read_at {
            return Err(RepoError::Conflict);
        }
        repo.touch(row.id).await.map(|_| ())
    };
    let ctx = context(&db, user(ALL), full_registry());

    let first = ctx.begin().await.unwrap();
    let second = ctx.begin().await.unwrap();
    edit(&first).await.unwrap();
    let (late, ()) = tokio::join!(edit(&second), async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        first.commit().await.unwrap();
    });
    second.rollback().await.unwrap();

    assert!(matches!(late, Err(RepoError::Conflict)), "{late:?}");
}

/// Its hooks lock the row and read it again, and refuse one named "locked".
struct Rechecking;

impl Rechecking {
    async fn recheck(ctx: &Context, id: i64) -> Result<(), RepoError> {
        let rows = ctx
            .repo::<Self>()
            .find()
            .filter(customers::Column::Id.eq(id))
            .lock_exclusive()
            .all()
            .await?;
        match rows.first() {
            Some(row) if row.name != "locked" => Ok(()),
            _ => Err(RepoError::Forbidden),
        }
    }
}

#[async_trait]
impl Dome for Rechecking {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    async fn before_save(
        &self,
        ctx: &Context,
        _am: &mut customers::ActiveModel,
        _mode: WriteMode,
        before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        match before {
            Some(before) => Self::recheck(ctx, before.id).await,
            None => Ok(()),
        }
    }

    async fn before_delete(
        &self,
        ctx: &Context,
        customer: &customers::Model,
    ) -> Result<(), RepoError> {
        Self::recheck(ctx, customer.id).await
    }
}

#[tokio::test]
async fn a_hook_that_locks_the_row_sees_a_change_committed_after_the_row_was_read() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    let db = db().await;
    let rechecking = || {
        let mut r = registry();
        r.add(Rechecking).conventions();
        context(&db, user(ALL), r)
    };
    for deleting in [false, true] {
        let id = insert_customer(&db, "row", true).await.id;
        let write = |ctx: Context| async move {
            let repo = ctx.repo::<Rechecking>();
            if deleting {
                repo.delete(id).await
            } else {
                repo.update(id, numbered()).await.map(drop)
            }
        };

        let first = rechecking().begin().await.unwrap();
        first.conn().execute_unprepared(LOCK_ROWS).await.unwrap();
        let second = tokio::spawn(write(rechecking()));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!second.is_finished(), "deleting: {deleting}");
        first.commit().await.unwrap();

        let refused = second.await.unwrap();
        assert!(
            matches!(refused, Err(RepoError::Forbidden)),
            "deleting: {deleting}: {refused:?}"
        );
        let unlock = "UPDATE customers SET name = 'row'";
        db.execute_unprepared(unlock).await.unwrap();
        write(rechecking()).await.unwrap();
    }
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
    TouchBesideSave,
    StatementBesideAnother,
}

/// `held` is the row that `tx` has locked.
async fn wait_for(tx: Transaction, held: i64, id: i64, how: Waiting) -> AfterWaiting {
    let repo = tx.repo::<Customers>();
    let waits = format!("UPDATE customers SET email = 'direct' WHERE id = {id}");
    let beside = format!("UPDATE customers SET email = 'beside {held}' WHERE id = {held}");
    let failed = match how {
        Waiting::Touch => repo.touch(id).await.is_err(),
        Waiting::LockedRead => {
            let find = repo.find().filter(customers::Column::Id.eq(id));
            find.lock_exclusive().all().await.is_err()
        }
        Waiting::DirectStatement => tx.conn().execute_unprepared(&waits).await.is_err(),
        Waiting::TouchBesideSave => {
            let beside = customers::ActiveModel {
                name: Set(format!("beside {id}")),
                ..Default::default()
            };
            let (touched, _) = tokio::join!(repo.touch(id), repo.insert(beside));
            touched.is_err()
        }
        Waiting::StatementBesideAnother => {
            let conn = tx.conn();
            let (waited, written) = tokio::join!(
                conn.execute_unprepared(&waits),
                conn.execute_unprepared(&beside)
            );
            assert_eq!(written.is_err(), waited.is_err());
            waited.is_err()
        }
    };
    AfterWaiting {
        failed,
        reads: repo.find().all().await.is_ok(),
        commits: tx.commit().await.is_ok(),
    }
}

/// The application ignores the error of the victim here. MySQL ends the whole transaction of the
/// victim, and what came after it would be committed alone.
#[tokio::test]
async fn a_commit_after_an_ignored_deadlock_succeeds_only_if_the_earlier_rows_are_kept() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    for how in [
        Waiting::Touch,
        Waiting::LockedRead,
        Waiting::DirectStatement,
        Waiting::TouchBesideSave,
        Waiting::StatementBesideAnother,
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
            repo.insert(added).await.unwrap();
            repo.touch(held).await.unwrap();
        }

        let (a, b) = tokio::join!(wait_for(a, x.id, y.id, how), wait_for(b, y.id, x.id, how));

        assert!(
            a.failed != b.failed,
            "{how:?}: one of the two is the victim"
        );
        let stored = customers::Entity::find().all(&*db).await.unwrap();
        for (result, name, held, waited) in [(a, "a", x.id, y.id), (b, "b", y.id, x.id)] {
            let kept = stored.iter().any(|c| c.name == name);
            let beside = stored.iter().any(|c| c.name == format!("beside {waited}"));
            assert_eq!(beside, kept && how == Waiting::TouchBesideSave, "{name}");
            let email = format!("beside {held}");
            let updated = stored.iter().any(|c| c.email.as_ref() == Some(&email));
            let updates = how == Waiting::StatementBesideAnother;
            assert_eq!(updated, kept && updates, "{name}, {how:?}");
            assert_eq!(kept, !result.failed, "{name}, {how:?}");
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
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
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
        let updated = one.update(billing("changed")).await;
        assert!(matches!(updated, Err(RepoError::NotFound)), "{updated:?}");
        one.insert(billing("new")).await.unwrap();
    };
    let (x, y) = (
        insert_order_of_new_customer(&db, "x").await,
        insert_order_of_new_customer(&db, "y").await,
    );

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

async fn add_foreign_keys(db: &DatabaseConnection) {
    for table in ["orders", "customer_notes"] {
        let key = "FOREIGN KEY (customer_id) REFERENCES customers (id)";
        let sql = format!("ALTER TABLE {table} ADD {key}");
        db.execute_unprepared(&sql).await.unwrap();
    }
}

/// The database's own check of a foreign key locks the parent only against changes.
#[tokio::test]
async fn saving_a_child_and_then_operating_on_its_parent_does_not_deadlock() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    let db = db().await;
    add_foreign_keys(&db).await;
    let customer = insert_customer(&db, "row", true).await.id;
    let both_saved = Arc::new(Barrier::new(2));
    let run = |ctx: Context, both_saved: Arc<Barrier>| async move {
        let tx = ctx.begin().await.unwrap();
        let order = orders::ActiveModel {
            customer_id: Set(customer),
            title: Set("注文".to_string()),
            ..Default::default()
        };
        tx.repo::<AccountOrders>().insert(order).await.unwrap();
        both_saved.wait().await;
        let accounts = tx.repo::<Accounts>();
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

/// On MySQL the check of the foreign key leaves a shared lock on the parent, and two transactions
/// that both hold one cannot update it. Each locks the parent first instead.
#[tokio::test]
async fn adding_a_child_and_then_updating_the_locked_parent_does_not_deadlock() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    let db = db().await;
    add_foreign_keys(&db).await;
    let customer = insert_customer(&db, "row", true).await.id;
    let run = |ctx: Context| async move {
        let tx = ctx.begin().await.unwrap();
        lock_customer::<Accounts>(&tx, customer).await;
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

/// PostgreSQL refuses every row lock to a role that may only read the table.
#[tokio::test]
async fn a_save_needs_only_select_on_the_tables_it_refers_to() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    let db = db().await;
    if db.get_database_backend() != DbBackend::Postgres {
        return;
    }
    let customer = insert_customer(&db, "row", true).await.id;
    let ctx = account_context(&db, Billings::default());
    let schema = db.name().unwrap();
    let role = format!("{schema}_role");

    // The role goes away with the rollback.
    let tx = ctx.begin().await.unwrap();
    for sql in [
        format!("CREATE ROLE {role}"),
        format!("GRANT USAGE ON SCHEMA {schema} TO {role}"),
        format!("GRANT USAGE ON ALL SEQUENCES IN SCHEMA {schema} TO {role}"),
        format!("GRANT SELECT ON customers TO {role}"),
        format!("GRANT SELECT, INSERT ON orders, customer_notes TO {role}"),
        format!("SET LOCAL ROLE {role}"),
    ] {
        tx.conn().execute_unprepared(&sql).await.unwrap();
    }
    let order = orders::ActiveModel {
        customer_id: Set(customer),
        title: Set("注文".to_string()),
        ..Default::default()
    };
    let saved = tx.repo::<AccountOrders>().insert(order).await;
    saved.unwrap();
    let accounts = tx.repo::<Accounts>();
    let notes = accounts.has_many(Accounts::NOTES, customer);
    notes.insert(note("added")).await.unwrap();
    tx.rollback().await.unwrap();
}

/// The unique index keeps a pair single: a pair saved outside `attach` is not waited for when the
/// pairs are read.
#[tokio::test]
async fn attaching_a_pair_that_another_transaction_is_saving_is_a_duplicate() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    let db = db().await;
    let unique = "CREATE UNIQUE INDEX ux_pairs ON setting_order_tags (order_id, tag_id)";
    db.execute_unprepared(unique).await.unwrap();
    let order = insert_order_of_new_customer(&db, "注文").await.id;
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
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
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

struct ShownCustomers;

#[async_trait]
impl Dome for ShownCustomers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all().add(customers::Column::Name.ne("hidden")))
    }
}

/// What a read with `lock_exclusive` locks beside the row that it returns.
#[tokio::test]
async fn a_row_that_is_not_returned_can_be_locked_as_well() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    let db = db().await;
    let hidden = insert_customer(&db, "hidden", true).await.id;
    let skipped = insert_customer(&db, "skipped", true).await.id;
    let returned = insert_customer(&db, "returned", true).await.id;
    let mut r = registry();
    r.add(ShownCustomers).conventions();
    let ctx = system_context(&db, r);
    let locked = async || {
        let mut locked = Vec::new();
        for (name, id) in [
            ("hidden", hidden),
            ("skipped", skipped),
            ("returned", returned),
        ] {
            let sql = format!("SELECT id FROM customers WHERE id = {id} FOR UPDATE NOWAIT");
            if db.execute_unprepared(&sql).await.is_err() {
                locked.push(name);
            }
        }
        locked
    };
    let (returned_only, skipped_too, all) = (
        ["returned"].as_slice(),
        ["skipped", "returned"].as_slice(),
        ["hidden", "skipped", "returned"].as_slice(),
    );

    for level in [
        IsolationLevel::ReadCommitted,
        IsolationLevel::RepeatableRead,
    ] {
        let keeps_all = runs_on(&[DbBackend::MySql]) && level == IsolationLevel::RepeatableRead;
        let by_index = match db.get_database_backend() {
            _ if keeps_all => all,
            DbBackend::MySql => returned_only,
            _ => skipped_too,
        };
        let without_index = if keeps_all { all } else { skipped_too };
        for (what, expected) in [
            ("the key", returned_only),
            ("offset, by the key", by_index),
            ("offset, by the name", without_index),
        ] {
            let case = format!("{level:?}, {what}");
            let tx = ctx.begin_with(level).await.unwrap();
            let find = tx.repo::<ShownCustomers>().find().lock_exclusive();
            let find = match what {
                "the key" => find.filter(customers::Column::Id.eq(returned)),
                "offset, by the key" => find.order_by_asc(customers::Column::Id).offset(1).limit(1),
                _ => find
                    .order_by_desc(customers::Column::Name)
                    .offset(1)
                    .limit(1),
            };
            let rows = find.all().await.unwrap();
            assert_eq!(rows.len(), 1, "{case}");
            assert_eq!(rows[0].id, returned, "{case}");

            assert_eq!(locked().await, expected, "{case}");
            tx.rollback().await.unwrap();
            assert!(locked().await.is_empty(), "{case}");
        }
    }
}

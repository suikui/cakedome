use crate::common::User;
use std::ops::{Deref, DerefMut};
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::Poll;

use cakedome::Context;
use cakedome::dome::Dome;
use cakedome::marshal::WriteMode;
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use chrono::{DateTime, TimeZone, Utc};
use sea_orm::ActiveValue::{NotSet, Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectOptions, ConnectionTrait, Database, DatabaseConnection,
    DbBackend, EntityTrait, QueryFilter, QueryOrder, Schema,
};

use crate::entities::{
    configs, countries, customer_billings, customer_notes, customers, documents, logs, master_tags,
    measures, notes, order_items, order_tag_links, orders, prices, setting_order_tags,
};

pub use crate::backend::db;

/// A test's connection. On drop it also drops the test's own PostgreSQL schema or MySQL database,
/// so that a run does not fill the test server's disk.
pub struct TestDb {
    db: DatabaseConnection,
    name: Option<String>,
}

impl TestDb {
    pub fn new(db: DatabaseConnection, name: Option<String>) -> Self {
        Self { db, name }
    }

    /// The schema (PostgreSQL) or database (MySQL) the test owns; `None` on in-memory SQLite.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }
}

impl Deref for TestDb {
    type Target = DatabaseConnection;

    fn deref(&self) -> &DatabaseConnection {
        &self.db
    }
}

impl DerefMut for TestDb {
    fn deref_mut(&mut self) -> &mut DatabaseConnection {
        &mut self.db
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let Some(name) = self.name.take() else {
            return;
        };
        // Drop runs inside the test's runtime, which cannot be blocked on, so the drop runs on a
        // runtime of its own. Errors are ignored; the next run's sweep drops what is left.
        let _ = std::thread::spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            runtime.block_on(crate::backend::drop_test_db(&name));
        })
        .join();
    }
}

pub const TEST_DB_PREFIX: &str = "cakedome_test_";

/// The creation time (ms since the epoch) in the name of a test DB, which is `cakedome_test_`
/// followed by a simple-format UUID v7; `None` for any other name.
pub fn test_db_created_at_ms(name: &str) -> Option<u64> {
    let id = name.strip_prefix(TEST_DB_PREFIX)?;
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(&id[..12], 16).ok()
}

/// Longer than one test runs, and short enough that repeated runs do not fill the server's disk.
pub const STALE_AFTER_MS: u64 = 120_000;

/// Whether a test DB is old enough to be left over from an earlier test.
pub fn is_stale_test_db(name: &str) -> bool {
    let Some(created) = test_db_created_at_ms(name) else {
        return false;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    now.saturating_sub(created) >= STALE_AFTER_MS
}

pub async fn connect(options: ConnectOptions) -> DatabaseConnection {
    let db = Database::connect(options).await.unwrap();
    let schema = Schema::new(db.get_database_backend());
    create(&db, &schema, customers::Entity).await;
    create(&db, &schema, customer_notes::Entity).await;
    create(&db, &schema, customer_billings::Entity).await;
    create(&db, &schema, prices::Entity).await;
    create(&db, &schema, measures::Entity).await;
    create(&db, &schema, configs::Entity).await;
    create(&db, &schema, master_tags::Entity).await;
    create(&db, &schema, logs::Entity).await;
    create(&db, &schema, documents::Entity).await;
    create(&db, &schema, countries::Entity).await;
    create(&db, &schema, notes::Entity).await;
    create(&db, &schema, orders::Entity).await;
    create(&db, &schema, order_items::Entity).await;
    create(&db, &schema, setting_order_tags::Entity).await;
    create(&db, &schema, order_tag_links::Entity).await;
    db
}

pub async fn create_table<E: EntityTrait>(db: &DatabaseConnection, entity: E) {
    create(db, &Schema::new(db.get_database_backend()), entity).await;
}

async fn create<E: EntityTrait>(db: &DatabaseConnection, schema: &Schema, entity: E) {
    let backend = db.get_database_backend();
    let sql = backend.build(&schema.create_table_from_entity(entity)).sql;
    // sea-query maps MySQL datetime columns to TIMESTAMP (second precision), but Repo writes
    // microseconds, so use DATETIME(6).
    let sql = if backend == DbBackend::MySql {
        sql.replace(" timestamp", " datetime(6)")
    } else {
        sql
    };
    db.execute_unprepared(&sql).await.unwrap();
}

pub fn user(permissions: &[&str]) -> User {
    User::new(permissions)
}

pub fn context(db: &DatabaseConnection, user: User, registry: Registry) -> Context {
    Context::new(db.clone(), Arc::new(registry)).with_extension(user)
}

pub fn system_context(db: &DatabaseConnection, registry: Registry) -> Context {
    context(db, User::system(), registry)
}

/// created / modified for directly inserted rows; always differs from the time a Repo writes.
pub fn past() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2020, 1, 1, 0, 0, 0).unwrap()
}

pub fn assert_between(t: DateTime<Utc>, from: DateTime<Utc>, to: DateTime<Utc>) {
    assert!(from <= t && t <= to, "{from} <= {t} <= {to}");
}

/// A customer to insert directly, with the columns a Repo would fill. `order_row` and `item_row`
/// are the same for an order and an item; name other columns before `..customer_row(name)`.
pub fn customer_row(name: &str) -> customers::ActiveModel {
    customers::ActiveModel {
        name: Set(name.to_string()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
}

pub fn order_row(customer_id: i64, title: &str) -> orders::ActiveModel {
    orders::ActiveModel {
        customer_id: Set(customer_id),
        title: Set(title.to_string()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
}

pub fn item_row(order_id: i64, name: &str, seq: i32) -> order_items::ActiveModel {
    order_items::ActiveModel {
        order_id: Set(order_id),
        name: Set(name.to_string()),
        seq: Set(seq),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
}

pub async fn insert_customer(
    db: &DatabaseConnection,
    name: &str,
    active: bool,
) -> customers::Model {
    customers::ActiveModel {
        is_active: Set(active),
        ..customer_row(name)
    }
    .insert(db)
    .await
    .unwrap()
}

pub async fn insert_tag(db: &DatabaseConnection, code: &str, active: bool) -> master_tags::Model {
    master_tags::ActiveModel {
        code: Set(code.to_string()),
        name: Set(format!("{code} の名前")),
        is_active: Set(active),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

pub async fn insert_order(db: &DatabaseConnection, customer_id: i64, title: &str) -> orders::Model {
    order_row(customer_id, title).insert(db).await.unwrap()
}

pub async fn insert_order_of_new_customer(db: &DatabaseConnection, title: &str) -> orders::Model {
    let customer = insert_customer(db, "顧客", true).await;
    insert_order(db, customer.id, title).await
}

pub async fn insert_item(
    db: &DatabaseConnection,
    order_id: i64,
    name: &str,
    seq: i32,
) -> order_items::Model {
    item_row(order_id, name, seq).insert(db).await.unwrap()
}

pub async fn insert_link(
    db: &DatabaseConnection,
    order_id: i64,
    tag_id: i64,
    seq: i32,
) -> setting_order_tags::Model {
    setting_order_tags::ActiveModel {
        order_id: Set(order_id),
        tag_id: Set(tag_id),
        seq: Set(seq),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

pub async fn insert_note(
    db: &DatabaseConnection,
    customer_id: impl Into<Option<i64>>,
    body: &str,
) -> customer_notes::Model {
    customer_notes::ActiveModel {
        customer_id: Set(customer_id.into()),
        body: Set(body.to_string()),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

/// The bodies of every note, in the order they were added.
pub async fn note_bodies(db: &DatabaseConnection) -> Vec<String> {
    customer_notes::Entity::find()
        .order_by_asc(customer_notes::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|note| note.body)
        .collect()
}

pub async fn insert_billing(
    db: &DatabaseConnection,
    customer_id: i64,
    name: &str,
) -> customer_billings::Model {
    customer_billings::ActiveModel {
        customer_id: Set(customer_id),
        billing_name: Set(name.to_string()),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

/// A customer to add through a Repo.
pub fn new_customer(name: &str) -> customers::ActiveModel {
    customers::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    }
}

/// A change of only the name, for a save through a Repo.
pub fn rename(id: i64, name: &str) -> customers::ActiveModel {
    customers::ActiveModel {
        id: Unchanged(id),
        ..new_customer(name)
    }
}

/// Polls `future` up to `polls` times, then drops it. Returns whether it finished.
pub async fn cancelled_after<F: Future>(polls: usize, future: F) -> bool {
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

/// A transaction can only be rolled back after this.
pub async fn fail_a_statement(ctx: &Context) {
    let conn = ctx.conn();
    let failed = conn.execute_unprepared("INSERT INTO no_such_table VALUES (1)");
    assert!(failed.await.is_err());
}

/// Runs `op` in a transaction, which an `Err` rolls back.
pub async fn in_transaction<R>(
    ctx: &Context,
    op: impl AsyncFnOnce(&Context) -> Result<R, RepoError>,
) -> Result<R, RepoError> {
    let tx = ctx.begin().await?;
    let result = op(&tx).await;
    tx.finish(result).await
}

/// Whether a transaction can still be used.
pub async fn goes_on(ctx: &Context) -> bool {
    ctx.conn().execute_unprepared("SELECT 1").await.is_ok()
}

/// The error of a call that cannot work whatever the rows are.
pub fn is_usage_error<T>(res: &Result<T, RepoError>) -> bool {
    is_usage_error_with(res, "")
}

/// Such an error with `text` in its message.
pub fn is_usage_error_with<T>(res: &Result<T, RepoError>, text: &str) -> bool {
    matches!(res, Err(RepoError::Usage(message)) if message.contains(text))
}

pub async fn raw_customer(db: &DatabaseConnection, id: i64) -> Option<customers::Model> {
    customers::Entity::find_by_id(id).one(db).await.unwrap()
}

pub async fn raw_order(db: &DatabaseConnection, id: i64) -> orders::Model {
    orders::Entity::find_by_id(id)
        .one(db)
        .await
        .unwrap()
        .unwrap()
}

#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<Vec<String>>>);

impl Log {
    pub fn push(&self, entry: impl Into<String>) {
        self.0.lock().unwrap().push(entry.into());
    }

    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

/// Gives a new pair the position 0 unless one is sent, as an application default.
pub struct OrderTags;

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

pub async fn pairs_of(db: &DatabaseConnection, order_id: i64) -> Vec<(i64, i32, Option<String>)> {
    setting_order_tags::Entity::find()
        .filter(setting_order_tags::Column::OrderId.eq(order_id))
        .order_by_asc(setting_order_tags::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|p| (p.tag_id, p.seq, p.note))
        .collect()
}

/// Records the SQL of every statement run from now on, by contexts made after this call.
pub fn record_sql(db: &mut DatabaseConnection) -> Log {
    let sql = Log::default();
    let seen = sql.clone();
    db.set_metric_callback(move |info| seen.push(info.statement.sql.clone()));
    sql
}

/// The `(index, field, code)` of each error of an input.
pub type InputErrors = Vec<(usize, Option<String>, &'static str)>;

/// The association and the errors of an `IndexedValidation`, sorted.
pub fn indexed(result: Result<impl std::fmt::Debug, RepoError>) -> (&'static str, InputErrors) {
    match result {
        Err(RepoError::IndexedValidation {
            association,
            errors,
        }) => {
            let mut codes: InputErrors = errors
                .into_iter()
                .map(|e| (e.index, e.field, e.error.code))
                .collect();
            codes.sort();
            (association, codes)
        }
        other => panic!("expected IndexedValidation: {other:?}"),
    }
}

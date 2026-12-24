use crate::common::User;
use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex};

use cakedome::Context;
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use chrono::{DateTime, TimeZone, Utc};
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::{
    ActiveModelTrait, ConnectOptions, ConnectionTrait, Database, DatabaseConnection, DbBackend,
    EntityTrait, QueryOrder, Schema,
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

const TEST_DB_PREFIX: &str = "cakedome_test_";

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
const STALE_AFTER_MS: u64 = 120_000;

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

#[test]
fn the_creation_time_is_read_from_a_test_db_name() {
    let name = format!("{TEST_DB_PREFIX}{}", uuid::Uuid::now_v7().simple());
    let read = test_db_created_at_ms(&name).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    assert!(now.saturating_sub(read) < 60_000);
    assert!(!is_stale_test_db(&name));
    let aged = |ms: u64| format!("{TEST_DB_PREFIX}{:012x}70008000000000000000", now - ms);
    assert!(!is_stale_test_db(&aged(STALE_AFTER_MS / 2)));
    assert!(is_stale_test_db(&aged(STALE_AFTER_MS)));
    assert_eq!(test_db_created_at_ms("cakedome_test_abc"), None);
    assert_eq!(
        test_db_created_at_ms("other_0192f3b4c5d67890abcdef0123456789"),
        None
    );
    assert_eq!(
        test_db_created_at_ms(&format!("{TEST_DB_PREFIX}{}", "z".repeat(32))),
        None
    );
}

#[tokio::test]
async fn a_test_db_is_dropped_with_its_handle() {
    let db = db().await;
    // An in-memory SQLite DB has no name and goes away with its connection.
    let Some(name) = db.name().map(str::to_string) else {
        return;
    };
    assert!(crate::backend::test_db_exists(&name).await, "{name}");
    drop(db);
    assert!(!crate::backend::test_db_exists(&name).await, "{name}");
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

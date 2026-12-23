//! MySQL DB (a fresh DB per test).

use crate::common::Conventions;
use crate::common::PlainDome;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use cakedome::patch::Patching;
use cakedome::repo::RepoError;
use sea_orm::sqlx::Executor as _;
use sea_orm::{
    ActiveModelTrait, ConnectOptions, ConnectionTrait, Database, DatabaseConnection, Set, Statement,
};
use serde_json::json;

use crate::common::registry;
use crate::entities::master_tags;
use crate::support::{TestDb, connect, context, is_stale_test_db, user};

static SWEPT: AtomicBool = AtomicBool::new(false);

/// Each test drops its database when it ends; the first test of a run drops the ones that a killed
/// run or a failed drop left. Recent ones may belong to a run in progress and are kept. Errors are
/// ignored.
async fn sweep(admin: &DatabaseConnection) {
    let rows = admin
        .query_all_raw(Statement::from_string(
            admin.get_database_backend(),
            "SELECT schema_name FROM information_schema.schemata WHERE schema_name LIKE 'cakedome\\_test\\_%'",
        ))
        .await
        .unwrap_or_default();
    for row in rows {
        let Ok(name) = row.try_get_by_index::<String>(0) else {
            continue;
        };
        if is_stale_test_db(&name) {
            let _ = admin
                .execute_unprepared(&format!("DROP DATABASE IF EXISTS `{name}`"))
                .await;
        }
    }
}

/// Each test only creates and uses its own `cakedome_test_*` database, so the user needs
/// `CREATE` on those names.
pub async fn db() -> TestDb {
    let url = std::env::var("CAKEDOME_TEST_MYSQL_URL").expect("CAKEDOME_TEST_MYSQL_URL is not set");
    let name = format!("cakedome_test_{}", uuid::Uuid::now_v7().simple());
    let admin = Database::connect(url.as_str()).await.unwrap();
    if !SWEPT.swap(true, Ordering::SeqCst) {
        sweep(&admin).await;
    }
    admin
        .execute_unprepared(&format!(
            "CREATE DATABASE `{name}` CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_ci"
        ))
        .await
        .unwrap();
    let base = url.rsplit_once('/').map_or(url.as_str(), |(base, _)| base);
    let mut options = ConnectOptions::new(format!("{base}/{name}"));
    options
        .max_connections(4)
        .acquire_timeout(Duration::from_secs(5))
        .sqlx_logging(false);
    TestDb::new(connect(options).await, Some(name))
}

/// One connection, so that a session setting applies to the statements after it.
async fn admin() -> Option<DatabaseConnection> {
    let mut options = ConnectOptions::new(std::env::var("CAKEDOME_TEST_MYSQL_URL").ok()?);
    options
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(5))
        .sqlx_logging(false);
    Database::connect(options).await.ok()
}

pub async fn test_db_exists(name: &str) -> bool {
    let admin = admin()
        .await
        .expect("cannot connect to CAKEDOME_TEST_MYSQL_URL");
    admin
        .query_one_raw(Statement::from_sql_and_values(
            admin.get_database_backend(),
            "SELECT 1 FROM information_schema.schemata WHERE schema_name = ?",
            [name.into()],
        ))
        .await
        .unwrap()
        .is_some()
}

/// The test's pool is not closed first, as its connections return to it on the test's runtime,
/// which waits for this. A transaction that a failed test left open would block the drop, so the
/// test's sessions are ended. Errors are ignored.
pub async fn drop_test_db(name: &str) {
    let Some(admin) = admin().await else {
        return;
    };
    let backend = admin.get_database_backend();
    let _ = admin
        .execute_unprepared("SET SESSION lock_wait_timeout = 5")
        .await;
    let sessions = admin
        .query_all_raw(Statement::from_sql_and_values(
            backend,
            "SELECT id FROM information_schema.processlist WHERE db = ? AND id <> CONNECTION_ID()",
            [name.into()],
        ))
        .await
        .unwrap_or_default();
    for session in sessions {
        if let Ok(id) = session.try_get_by_index::<u64>(0) {
            let _ = admin.execute_unprepared(&format!("KILL {id}")).await;
        }
    }
    let _ = admin
        .execute_unprepared(&format!("DROP DATABASE IF EXISTS `{name}`"))
        .await;
}

type Tags = PlainDome<master_tags::Entity>;

async fn tag(db: &DatabaseConnection, code: &str, name: &str) -> master_tags::Model {
    master_tags::ActiveModel {
        code: Set(code.to_string()),
        name: Set(name.to_string()),
        is_active: Set(true),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn edit(
    db: &DatabaseConnection,
    id: i64,
    input: serde_json::Value,
) -> Result<master_tags::Model, RepoError> {
    let mut r = registry();
    r.add(Tags::new()).conventions();
    let ctx = context(db, user(&["entity.master_tags.*"]), r);
    let repo = ctx.repo::<Tags>();
    let patch = repo.patch(Some(id), &crate::common::columns(input)).await?;
    repo.save_patch(patch).await
}

#[tokio::test]
async fn unique_does_not_compare_a_row_with_itself_when_only_the_case_changes() {
    let db = db().await;
    let own = tag(&db, "abc", "own").await;
    let other = tag(&db, "xyz", "other").await;

    let saved = edit(&db, own.id, json!({"code": "ABC"})).await.unwrap();
    assert_eq!(saved.code, "ABC");

    match edit(&db, other.id, json!({"code": "abc"})).await {
        Err(RepoError::Validation(errors)) => assert_eq!(errors.0["code"][0].code, "unique"),
        other => panic!("expected Validation: {other:?}"),
    }
}

/// The pool setting of the usage guide.
#[tokio::test]
async fn transactions_are_read_committed_with_the_pool_setting_of_the_guide() {
    let url = std::env::var("CAKEDOME_TEST_MYSQL_URL").expect("CAKEDOME_TEST_MYSQL_URL is not set");
    let mut options = ConnectOptions::new(url);
    options.max_connections(1).sqlx_logging(false);
    options.map_sqlx_mysql_pool_opts(|pool| {
        pool.after_connect(|conn, _| {
            Box::pin(async move {
                conn.execute("SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED")
                    .await?;
                Ok(())
            })
        })
    });
    let db = Database::connect(options).await.unwrap();

    let ctx = context(&db, user(&[]), registry());
    let tx = ctx.begin().await.unwrap();
    let level = Statement::from_string(db.get_database_backend(), "SELECT @@transaction_isolation");
    let row = tx.conn().query_one_raw(level).await.unwrap().unwrap();
    tx.rollback().await.unwrap();

    let level: String = row.try_get_by_index(0).unwrap();
    assert_eq!(level, "READ-COMMITTED");
}

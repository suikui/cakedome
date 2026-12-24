//! PostgreSQL DB (a fresh schema per test).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sea_orm::{ConnectOptions, ConnectionTrait, Database, DatabaseConnection, Statement};

use crate::support::{TestDb, connect, is_stale_test_db};

static SWEPT: AtomicBool = AtomicBool::new(false);

/// Each test drops its schema when it ends; the first test of a run drops the ones that a killed
/// run or a failed drop left. Recent ones may belong to a run in progress and are kept. Errors are
/// ignored.
async fn sweep(admin: &DatabaseConnection) {
    let rows = admin
        .query_all_raw(Statement::from_string(
            admin.get_database_backend(),
            "SELECT nspname FROM pg_namespace WHERE nspname LIKE 'cakedome\\_test\\_%'",
        ))
        .await
        .unwrap_or_default();
    for row in rows {
        let Ok(name) = row.try_get_by_index::<String>(0) else {
            continue;
        };
        if is_stale_test_db(&name) {
            let _ = admin
                .execute_unprepared(&format!("DROP SCHEMA IF EXISTS {name} CASCADE"))
                .await;
        }
    }
}

/// Each test only creates and uses its own `cakedome_test_*` schema.
pub async fn db() -> TestDb {
    let url = std::env::var("CAKEDOME_TEST_PG_URL").expect("CAKEDOME_TEST_PG_URL is not set");
    let schema = format!("cakedome_test_{}", uuid::Uuid::now_v7().simple());
    let admin = Database::connect(url.as_str()).await.unwrap();
    if !SWEPT.swap(true, Ordering::SeqCst) {
        sweep(&admin).await;
    }
    admin
        .execute_unprepared(&format!("CREATE SCHEMA {schema}"))
        .await
        .unwrap();
    let mut options = ConnectOptions::new(url);
    options
        .max_connections(4)
        .acquire_timeout(Duration::from_secs(5))
        .set_schema_search_path(schema.clone())
        .sqlx_logging(false);
    TestDb::new(connect(options).await, Some(schema))
}

/// One connection, so that a session setting applies to the statements after it.
async fn admin() -> Option<DatabaseConnection> {
    let mut options = ConnectOptions::new(std::env::var("CAKEDOME_TEST_PG_URL").ok()?);
    options
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(5))
        .sqlx_logging(false);
    Database::connect(options).await.ok()
}

pub async fn test_db_exists(name: &str) -> bool {
    let admin = admin()
        .await
        .expect("cannot connect to CAKEDOME_TEST_PG_URL");
    admin
        .query_one_raw(Statement::from_sql_and_values(
            admin.get_database_backend(),
            "SELECT 1 FROM pg_namespace WHERE nspname = $1",
            [name.into()],
        ))
        .await
        .unwrap()
        .is_some()
}

/// The test's pool is not closed first, as its connections return to it on the test's runtime,
/// which waits for this. A transaction that a failed test left open would hold locks in the schema,
/// so the sessions holding them are ended. Errors are ignored.
pub async fn drop_test_db(name: &str) {
    let Some(admin) = admin().await else {
        return;
    };
    let _ = admin.execute_unprepared("SET lock_timeout = '5s'").await;
    let _ = admin
        .execute_unprepared(&format!(
            "SELECT pg_terminate_backend(pid) FROM (SELECT DISTINCT l.pid FROM pg_locks l \
             JOIN pg_class c ON c.oid = l.relation \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = '{name}' AND l.pid <> pg_backend_pid() \
             AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database())) s"
        ))
        .await;
    let _ = admin
        .execute_unprepared(&format!("DROP SCHEMA IF EXISTS {name} CASCADE"))
        .await;
}

//! MySQL DB (a fresh DB per test).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sea_orm::{ConnectOptions, ConnectionTrait, Database, DatabaseConnection, Statement};

use crate::support::{TestDb, connect, is_stale_test_db};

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

//! The database the tests run on: `sqlite` (in memory, the default), `postgres` or `mysql`, chosen
//! with `CAKEDOME_TEST_DB`.

mod mysql;
mod postgres;
pub mod sqlite;

use std::env::VarError;
use std::sync::LazyLock;

use sea_orm::DbBackend;

use crate::support::TestDb;

static CHOSEN: LazyLock<DbBackend> =
    LazyLock::new(|| match std::env::var("CAKEDOME_TEST_DB").as_deref() {
        Ok("sqlite") | Err(VarError::NotPresent) => DbBackend::Sqlite,
        Ok("postgres") => DbBackend::Postgres,
        Ok("mysql") => DbBackend::MySql,
        other => panic!("CAKEDOME_TEST_DB must be sqlite, postgres or mysql: {other:?}"),
    });

/// Whether the tests run on one of `databases`. A test of what only those do returns if not, and so
/// passes without checking anything; `--show-output` shows which ones did.
pub fn runs_on(databases: &[DbBackend]) -> bool {
    let runs = databases.contains(&CHOSEN);
    if !runs {
        println!("only for {databases:?}, not run on {:?}", *CHOSEN);
    }
    runs
}

pub async fn db() -> TestDb {
    match *CHOSEN {
        DbBackend::Sqlite => sqlite::db().await,
        DbBackend::Postgres => postgres::db().await,
        DbBackend::MySql => mysql::db().await,
        other => unreachable!("{other:?}"),
    }
}

/// `name` is that of a `TestDb`. An in-memory SQLite DB has none and goes away with its connection.
pub async fn test_db_exists(name: &str) -> bool {
    match *CHOSEN {
        DbBackend::Postgres => postgres::test_db_exists(name).await,
        DbBackend::MySql => mysql::test_db_exists(name).await,
        other => unreachable!("{other:?}"),
    }
}

pub async fn drop_test_db(name: &str) {
    match *CHOSEN {
        DbBackend::Postgres => postgres::drop_test_db(name).await,
        DbBackend::MySql => mysql::drop_test_db(name).await,
        other => unreachable!("{other:?}"),
    }
}

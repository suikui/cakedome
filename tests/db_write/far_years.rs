//! Dates that code puts in a statement and that the database may not take, such as those of a search
//! that a user fills in: whatever becomes of the statement, the next one runs.

use std::time::Duration;

use cakedome::Context;
use cakedome::repo::{PathFilter, RepoError};
use chrono::{Local, NaiveDate, NaiveDateTime};
use sea_orm::ActiveValue::Set;
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, DbBackend, ExprTrait};
use tokio::time::timeout;

use crate::common::{PlainDome, registry};
use crate::entity_macro::entity;
use crate::support::{context, create_table, db, user};

entity!(visits, "visits", {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub day: Date,
    pub naive: DateTime,
    pub utc: DateTimeUtc,
    pub local: DateTimeLocal,
    pub zoned: DateTimeWithTimeZone,
});

type Visits = PlainDome<visits::Entity>;

/// More than the connections of the pool of a test.
const TIMES: usize = 5;

fn time(year: i32) -> NaiveDateTime {
    let day = NaiveDate::from_ymd_opt(year, 1, 2).unwrap();
    day.and_hms_opt(3, 4, 5).unwrap()
}

fn visit(year: i32) -> visits::ActiveModel {
    let time = time(year);
    visits::ActiveModel {
        day: Set(time.date()),
        naive: Set(time),
        utc: Set(time.and_utc()),
        local: Set(time.and_utc().with_timezone(&Local)),
        zoned: Set(time.and_utc().fixed_offset()),
        ..Default::default()
    }
}

/// `day = ..` and so on, a condition for each type.
fn conditions(year: i32) -> [(&'static str, Expr); 5] {
    let time = time(year);
    let utc = time.and_utc();
    [
        ("day", visits::Column::Day.eq(time.date())),
        ("naive", visits::Column::Naive.eq(time)),
        ("utc", visits::Column::Utc.eq(utc)),
        ("local", visits::Column::Local.eq(utc.with_timezone(&Local))),
        ("zoned", visits::Column::Zoned.eq(utc.fixed_offset())),
    ]
}

/// The result of `op`, which must come: a connection that lost its place waits for ever.
async fn soon<T>(what: &str, op: impl Future<Output = T>) -> T {
    let result = timeout(Duration::from_secs(20), op).await;
    result.unwrap_or_else(|_| panic!("{what} does not return"))
}

async fn count(ctx: &Context, condition: Expr) -> Result<u64, RepoError> {
    ctx.repo::<Visits>().find().filter(condition).count().await
}

#[tokio::test]
async fn a_condition_with_a_year_out_of_range_leaves_the_connections_usable() {
    for year in [-1, 65_536] {
        let db = db().await;
        create_table(&db, visits::Entity).await;
        let is_mysql = db.get_database_backend() == DbBackend::MySql;
        let mut r = registry();
        r.add(Visits::new());
        let ctx = context(&db, user(&["*"]), r);
        let repo = ctx.repo::<Visits>();
        let row = repo.insert(visit(2020)).await.unwrap();

        for (name, condition) in conditions(year) {
            let what = format!("{name} of {year}");
            for _ in 0..TIMES {
                let found = soon(&what, count(&ctx, condition.clone())).await;
                // The driver sends the zoned one as text.
                if is_mysql && name != "zoned" {
                    assert!(matches!(found, Err(RepoError::Db(_))), "{what}: {found:?}");
                } else {
                    assert!(!matches!(found, Ok(1..)), "{what}: {found:?}");
                }
                let changed = repo.update_if(row.id, visit(2021), condition.clone());
                let changed = soon(&what, changed).await;
                assert!(
                    matches!(changed, Err(RepoError::Db(_) | RepoError::Conflict)),
                    "{what}: {changed:?}"
                );
            }
            let rows = soon(&what, repo.find().all()).await.unwrap();
            assert_eq!(rows.len(), 1, "{what}");
            assert_eq!(*rows[0], row, "{what}");
        }

        for _ in 0..TIMES {
            let day = time(year).date();
            let named = PathFilter::all().column("day", move |column: Expr| column.eq(day));
            let found = soon("by name", repo.find().filter_path(named).count()).await;
            assert!(!matches!(found, Ok(1..)), "{found:?}");
        }
        assert_eq!(soon("the end", repo.find().count()).await.unwrap(), 1);
    }
}

#[tokio::test]
async fn a_transaction_with_a_year_out_of_range_is_rolled_back() {
    let db = db().await;
    create_table(&db, visits::Entity).await;
    let is_mysql = db.get_database_backend() == DbBackend::MySql;
    let mut r = registry();
    r.add(Visits::new());
    let ctx = context(&db, user(&["*"]), r);

    for _ in 0..TIMES {
        let tx = ctx.begin().await.unwrap();
        let repo = tx.repo::<Visits>();
        repo.insert(visit(2020)).await.unwrap();
        let day = visits::Column::Day.eq(time(-1).date());
        let found = soon("the condition", count(&tx, day)).await;
        assert_eq!(found.is_err(), is_mysql, "{found:?}");
        if is_mysql {
            // As after any statement that fails.
            let next = soon("the next statement", repo.find().count()).await;
            assert!(matches!(next, Err(RepoError::Db(_))), "{next:?}");
        }
        soon("the rollback", tx.rollback()).await.unwrap();
    }
    assert_eq!(ctx.repo::<Visits>().find().count().await.unwrap(), 0);
}

/// `patch` refuses these. From code, a database that takes them saves them.
#[tokio::test]
async fn a_save_with_a_year_out_of_range_leaves_the_connections_usable() {
    let db = db().await;
    create_table(&db, visits::Entity).await;
    let is_mysql = db.get_database_backend() == DbBackend::MySql;
    let mut r = registry();
    r.add(Visits::new());
    let ctx = context(&db, user(&["*"]), r);
    let repo = ctx.repo::<Visits>();
    let row = repo.insert(visit(2020)).await.unwrap();

    for _ in 0..TIMES {
        let only_day = visits::ActiveModel {
            day: Set(time(-1).date()),
            ..visit(2020)
        };
        let inserted = soon("the insert", repo.insert(only_day.clone())).await;
        let updated = soon("the update", repo.update(row.id, only_day)).await;
        if is_mysql {
            assert!(matches!(inserted, Err(RepoError::Db(_))), "{inserted:?}");
            assert!(matches!(updated, Err(RepoError::Db(_))), "{updated:?}");
        }
    }
    let rows = soon("the read", repo.find().count()).await.unwrap();
    if is_mysql {
        assert_eq!(rows, 1);
    }
}

/// Every year that the driver can send, though MySQL has none after 9999.
#[tokio::test]
async fn a_condition_with_an_unusual_year_finds_no_row() {
    let db = db().await;
    create_table(&db, visits::Entity).await;
    let mut r = registry();
    r.add(Visits::new());
    let ctx = context(&db, user(&["*"]), r);
    ctx.repo::<Visits>().insert(visit(2020)).await.unwrap();

    for year in [0, 1, 9_999, 10_000, 65_535] {
        for (name, condition) in conditions(year) {
            let found = soon(name, count(&ctx, condition)).await;
            assert!(!matches!(found, Ok(1..)), "{name} of {year}: {found:?}");
            if name == "day" {
                assert_eq!(found.unwrap(), 0, "{year}");
            }
        }
    }
    let [(_, day), ..] = conditions(2020);
    assert_eq!(count(&ctx, day).await.unwrap(), 1);
}

//! Tests that only hold on MySQL.

use cakedome::repo::RepoError;
use sea_orm::sqlx::Executor as _;
use sea_orm::{
    ActiveModelTrait, ConnectOptions, ConnectionTrait, Database, DatabaseConnection, DbBackend,
    Set, Statement,
};
use serde_json::json;

use crate::backend::runs_on;
use crate::common::{Conventions, PlainDome, registry};
use crate::entities::master_tags;
use crate::support::{context, db, user};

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
    let am = repo.patch(Some(id), &crate::common::columns(input)).await?;
    repo.update(id, am).await
}

#[tokio::test]
async fn unique_does_not_compare_a_row_with_itself_when_only_the_case_changes() {
    if !runs_on(&[DbBackend::MySql]) {
        return;
    }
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
    if !runs_on(&[DbBackend::MySql]) {
        return;
    }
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

//! The longest string `patch` accepts: that of the column type, and for `Text` that of the database.

use cakedome::Context;
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Schema};
use serde_json::{Value, json};

use crate::common::{PlainDome, columns};
use crate::support::{db, system_context};

mod articles {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "articles")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "Text", nullable)]
        pub body: Option<String>,
        #[sea_orm(column_type = "custom(\"TINYTEXT\")", nullable)]
        pub tiny: Option<String>,
        #[sea_orm(column_type = "custom(\"mediumtext\")", nullable)]
        pub medium: Option<String>,
        #[sea_orm(column_type = "custom(\"LONGTEXT\")", nullable)]
        pub long: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

type Articles = PlainDome<articles::Entity>;

const HIRAGANA: &str = "あ";

fn articles_context(db: &DatabaseConnection) -> Context {
    let mut r = Registry::new();
    r.add(Articles::new());
    system_context(db, r)
}

async fn create_articles(db: &DatabaseConnection) {
    let backend = db.get_database_backend();
    let table = Schema::new(backend).create_table_from_entity(articles::Entity);
    let mut sql = backend.build(&table).sql;
    if backend == DbBackend::Postgres {
        for name in ["TINYTEXT", "mediumtext", "LONGTEXT"] {
            sql = sql.replace(name, "text");
        }
    }
    db.execute_unprepared(&sql).await.unwrap();
}

/// The `max` of the error for `text` in `column`, or `None` if it is accepted.
async fn limit_of(ctx: &Context, column: &str, text: String) -> Option<Value> {
    let input = columns(json!({ column: text }));
    match ctx.repo::<Articles>().patch(Some(1), &input).await {
        Ok(_) => None,
        Err(RepoError::Validation(errors)) => {
            let error = &errors.0[column][0];
            assert_eq!(error.code, "max_length");
            assert_eq!(error.params["unit"], json!("bytes"));
            Some(error.params["max"].clone())
        }
        Err(other) => panic!("not a validation error: {other:?}"),
    }
}

#[tokio::test]
async fn text_is_limited_only_on_mysql() {
    let db = db().await;
    let ctx = articles_context(&db);
    let limit = (db.get_database_backend() == DbBackend::MySql).then(|| json!(65_535));

    assert_eq!(limit_of(&ctx, "body", "a".repeat(65_535)).await, None);
    assert_eq!(limit_of(&ctx, "body", "a".repeat(65_536)).await, limit);
    // 21,846 characters of 3 bytes are 65,538 bytes.
    let text = HIRAGANA.repeat(21_846);
    assert_eq!(limit_of(&ctx, "body", text).await, limit);
}

#[tokio::test]
async fn the_text_types_of_mysql_have_their_own_limit_on_every_database() {
    let db = db().await;
    let ctx = articles_context(&db);
    const MEDIUM: usize = 16_777_215;

    assert_eq!(limit_of(&ctx, "tiny", HIRAGANA.repeat(85)).await, None);
    let refused = limit_of(&ctx, "tiny", HIRAGANA.repeat(86)).await;
    assert_eq!(refused, Some(json!(255)));
    assert_eq!(limit_of(&ctx, "medium", "a".repeat(MEDIUM)).await, None);
    let refused = limit_of(&ctx, "medium", "a".repeat(MEDIUM + 1)).await;
    assert_eq!(refused, Some(json!(MEDIUM)));
    assert_eq!(limit_of(&ctx, "long", "a".repeat(MEDIUM + 1)).await, None);
}

#[tokio::test]
async fn a_default_of_an_insert_has_the_same_limit() {
    let db = db().await;
    create_articles(&db).await;
    let mut r = Registry::new();
    r.add(Articles::new())
        .default(articles::Column::Body, json!("a".repeat(65_536)));
    let ctx = system_context(&db, r);

    let result = ctx.repo::<Articles>().insert(Default::default()).await;

    if db.get_database_backend() == DbBackend::MySql {
        match result {
            Err(RepoError::Validation(errors)) => {
                assert_eq!(errors.0["body"][0].code, "max_length");
            }
            other => panic!("expected max_length: {other:?}"),
        }
    } else {
        assert_eq!(result.unwrap().body.unwrap().len(), 65_536);
    }
}

#[tokio::test]
async fn a_text_over_64_kilobytes_is_saved_and_read_back() {
    let db = db().await;
    create_articles(&db).await;
    let ctx = articles_context(&db);
    let repo = ctx.repo::<Articles>();
    let text = HIRAGANA.repeat(30_000);
    let mut fields = vec!["medium", "long"];
    if db.get_database_backend() != DbBackend::MySql {
        fields.push("body");
    }
    let input: serde_json::Map<String, Value> = fields
        .iter()
        .map(|field| (field.to_string(), json!(text)))
        .collect();

    let am = repo.patch(None, &input).await.unwrap();
    let saved = repo.insert(am).await.unwrap();

    let read = repo.get(saved.id).await.unwrap();
    assert_eq!(read, saved);
    let read = repo.to_json_one(&read.into()).await.unwrap();
    for field in fields {
        assert!(read[field] == json!(text), "{field}");
    }
}

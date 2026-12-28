//! Times, bytes, enums and arrays of the database, datetimes with an offset and unsigned integers,
//! saved from JSON and read back.

use cakedome::Context;
use cakedome::dome::DomeEntity;
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use chrono::{DateTime, FixedOffset, NaiveTime, Utc};
use sea_orm::entity::prelude::*;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Set};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::backend::runs_on;
use crate::common::{PlainDome, columns};
use crate::support::{create_table, db, system_context};

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "Enum", db_type = "Enum", enum_name = "status")]
pub enum Status {
    #[sea_orm(string_value = "draft")]
    Draft,
    #[sea_orm(string_value = "on sale")]
    OnSale,
}

/// The same type of the database, written with `rs_type = "String"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "String", db_type = "Enum", enum_name = "status")]
pub enum TextStatus {
    #[sea_orm(string_value = "draft")]
    Draft,
    #[sea_orm(string_value = "on sale")]
    OnSale,
}

mod shops {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    use super::{Status, TextStatus};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "shops")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub status: Status,
        pub previous: Option<TextStatus>,
        pub opens_at: Time,
        pub closes_at: Option<Time>,
        #[sea_orm(column_type = "VarBinary(StringLen::N(4))")]
        pub digest: Vec<u8>,
        #[sea_orm(column_type = "Binary(255)", nullable)]
        pub photo: Option<Vec<u8>>,
        pub visited: Option<DateTimeWithTimeZone>,
        pub created: DateTimeWithTimeZone,
        pub modified: DateTimeWithTimeZone,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod posts {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    use super::{Status, TextStatus};

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "posts")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "Array(sea_orm::sea_query::RcOrArc::new(ColumnType::Text))")]
        pub tags: Vec<String>,
        pub scores: Option<Vec<i32>>,
        pub ratios: Option<Vec<f64>>,
        pub flags: Option<Vec<bool>>,
        pub tokens: Option<Vec<Uuid>>,
        pub prices: Option<Vec<Decimal>>,
        pub days: Option<Vec<Date>>,
        pub times: Option<Vec<Time>>,
        pub locals: Option<Vec<DateTime>>,
        pub at: Option<Vec<DateTimeUtc>>,
        pub offsets: Option<Vec<DateTimeWithTimeZone>>,
        pub hashes: Option<Vec<Vec<u8>>>,
        pub documents: Option<Vec<Json>>,
        pub history: Option<Vec<Status>>,
        pub text_history: Option<Vec<TextStatus>>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod counters {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "counters")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub tiny: u8,
        pub small: Option<u16>,
        pub medium: Option<u32>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod totals {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "totals")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub big: Option<u64>,
        #[sea_orm(column_type = "custom(\"LONGBLOB\")", nullable)]
        pub file: Option<Vec<u8>>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

type Shops = PlainDome<shops::Entity>;

async fn create_status(db: &DatabaseConnection) {
    if db.get_database_backend() == DbBackend::Postgres {
        db.execute_unprepared("CREATE TYPE status AS ENUM ('draft', 'on sale')")
            .await
            .unwrap();
    }
}

async fn shops_context(db: &DatabaseConnection) -> Context {
    create_status(db).await;
    create_table(db, shops::Entity).await;
    if db.get_database_backend() == DbBackend::MySql {
        // sea-orm-cli writes a BLOB as `Binary(255)`, which SeaORM creates as a BINARY(255).
        db.execute_unprepared("ALTER TABLE shops MODIFY photo BLOB, MODIFY closes_at TIME(6)")
            .await
            .unwrap();
    }
    let mut r = Registry::new();
    r.add(Shops::new())
        .created_column(shops::Column::Created)
        .modified_column(shops::Column::Modified)
        .unique([shops::Column::Status, shops::Column::OpensAt])
        .default(shops::Column::Status, json!("Draft"))
        .default(shops::Column::Previous, json!("OnSale"))
        .default(shops::Column::OpensAt, json!("08:00"))
        .default(shops::Column::Digest, json!([1, 2]));
    r.verify();
    system_context(db, r)
}

async fn plain_context<E: DomeEntity>(db: &DatabaseConnection) -> Context {
    create_table(db, E::default()).await;
    let mut r = Registry::new();
    r.add(PlainDome::<E>::new());
    r.verify();
    system_context(db, r)
}

async fn insert<E: DomeEntity>(ctx: &Context, row: Value) -> Result<E::Model, RepoError> {
    let repo = ctx.repo::<PlainDome<E>>();
    let am = repo.patch(None, &columns(row)).await?;
    repo.insert(am).await
}

async fn json_of<E: DomeEntity>(ctx: &Context, row: E::Model) -> Value {
    let repo = ctx.repo::<PlainDome<E>>();
    repo.to_json_one(&row.into()).await.unwrap()
}

/// Inserts `row`, and checks that the row read from the database has the same JSON.
async fn assert_round_trip<E>(ctx: &Context, row: Value)
where
    E: DomeEntity<PrimaryKey: PrimaryKeyTrait<ValueType = i64>>,
{
    let saved = insert::<E>(ctx, row.clone()).await.unwrap();
    let id = json_of::<E>(ctx, saved).await["id"].as_i64().unwrap();
    let repo = ctx.repo::<PlainDome<E>>();
    let read = repo.get(id).await.unwrap();
    let mut json = json_of::<E>(ctx, read).await;
    json.as_object_mut().unwrap().remove("id");
    assert_eq!(json, row);
}

fn code_of<T: std::fmt::Debug>(result: Result<T, RepoError>, column: &str) -> &'static str {
    match result {
        Err(RepoError::Validation(errors)) => errors.0[column][0].code,
        other => panic!("expected Validation: {other:?}"),
    }
}

fn time(text: &str) -> NaiveTime {
    text.parse().unwrap()
}

fn at(text: &str) -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339(text).unwrap()
}

#[tokio::test]
async fn a_row_is_saved_from_json_and_read_back_the_same() {
    let db = db().await;
    let ctx = shops_context(&db).await;
    let input = json!({
        "status": "OnSale", "previous": "Draft", "opens_at": "09:30:00",
        "closes_at": "18:00:00.000120", "digest": [0, 255, 1], "photo": [],
        "visited": "2026-10-17T01:02:03.123456Z",
    });

    let id = insert::<shops::Entity>(&ctx, input.clone())
        .await
        .unwrap()
        .id;

    let row = ctx.repo::<Shops>().get(id).await.unwrap();
    assert_eq!(
        (row.status, row.previous),
        (Status::OnSale, Some(TextStatus::Draft))
    );
    assert_eq!(row.opens_at, time("09:30:00"));
    assert_eq!(row.closes_at, Some(time("18:00:00.000120")));
    assert_eq!(
        (row.digest.as_slice(), &row.photo),
        (&[0, 255, 1][..], &Some(vec![]))
    );
    assert_eq!(row.visited, Some(at("2026-10-17T01:02:03.123456Z")));
    let mut json = json_of::<shops::Entity>(&ctx, row).await;
    let json = json.as_object_mut().unwrap();
    for name in ["id", "created", "modified"] {
        json.remove(name).unwrap();
    }
    assert_eq!(Value::Object(json.clone()), input);
}

#[tokio::test]
async fn defaults_and_nulls_are_saved() {
    let db = db().await;
    let ctx = shops_context(&db).await;

    let row = ctx
        .repo::<Shops>()
        .insert(Default::default())
        .await
        .unwrap();

    assert_eq!(
        (row.status, row.previous),
        (Status::Draft, Some(TextStatus::OnSale))
    );
    assert_eq!((row.opens_at, row.digest), (time("08:00:00"), vec![1, 2]));
    assert_eq!((row.closes_at, row.photo, row.visited), (None, None, None));

    let repo = ctx.repo::<Shops>();
    let nulls = json!({"previous": null, "closes_at": null, "photo": null, "visited": null});
    let am = repo.patch(Some(row.id), &columns(nulls)).await.unwrap();
    assert_eq!(repo.update(row.id, am).await.unwrap().previous, None);
}

#[tokio::test]
async fn the_creation_and_update_times_can_have_an_offset() {
    let db = db().await;
    let ctx = shops_context(&db).await;
    let repo = ctx.repo::<Shops>();
    let start = Utc::now();
    let row = repo.insert(Default::default()).await.unwrap();
    assert_eq!(row.created, row.modified);
    assert!((Utc::now() - row.created.to_utc()).num_seconds() < 60);
    assert!((row.created.to_utc() - start).num_milliseconds() >= -1);
    assert_eq!(repo.get(row.id).await.unwrap(), row, "in microseconds");

    let given = shops::ActiveModel {
        status: Set(Status::OnSale),
        modified: Set(at("2026-10-17T10:02:03.123456789+09:00")),
        ..Default::default()
    };
    let row = repo.update(row.id, given).await.unwrap();
    assert_eq!(row.modified, at("2026-10-17T01:02:03.123456Z"));
    let json = json_of::<shops::Entity>(&ctx, row).await;
    assert_eq!(json["modified"], json!("2026-10-17T01:02:03.123456Z"));
}

#[tokio::test]
async fn an_update_with_equal_values_writes_nothing() {
    let db = db().await;
    let ctx = shops_context(&db).await;
    let repo = ctx.repo::<Shops>();
    let values = || shops::ActiveModel {
        status: Set(Status::OnSale),
        previous: Set(Some(TextStatus::Draft)),
        opens_at: Set(time("09:30:00")),
        digest: Set(vec![1]),
        photo: Set(Some(vec![2])),
        visited: Set(Some(at("2026-10-17T10:00:00+09:00"))),
        ..Default::default()
    };
    let row = repo.insert(values()).await.unwrap();

    assert_eq!(repo.update(row.id, values()).await.unwrap(), row);
    let same_time = shops::ActiveModel {
        visited: Set(Some(at("2026-10-17T01:00:00Z"))),
        ..Default::default()
    };
    assert_eq!(repo.update(row.id, same_time).await.unwrap(), row);

    let changed = shops::ActiveModel {
        status: Set(Status::Draft),
        ..values()
    };
    let changed = repo.update(row.id, changed).await.unwrap();
    assert_eq!(changed.status, Status::Draft);
    assert!(changed.modified >= row.modified);
}

#[tokio::test]
async fn the_columns_work_in_conditions_orders_and_unique_groups() {
    let db = db().await;
    let ctx = shops_context(&db).await;
    let repo = ctx.repo::<Shops>();
    let shop = |status, opens_at: &str| shops::ActiveModel {
        status: Set(status),
        opens_at: Set(time(opens_at)),
        ..Default::default()
    };
    let late = repo
        .insert(shop(Status::Draft, "10:00:00"))
        .await
        .unwrap()
        .id;
    let early = repo
        .insert(shop(Status::Draft, "09:00:00"))
        .await
        .unwrap()
        .id;
    let on_sale = repo
        .insert(shop(Status::OnSale, "09:00:00"))
        .await
        .unwrap()
        .id;

    let taken = repo.insert(shop(Status::Draft, "09:00:00")).await;
    assert_eq!(code_of(taken, "status"), "unique");

    let rows = repo
        .find()
        .order_by_desc(shops::Column::Status)
        .order_by_asc(shops::Column::OpensAt)
        .all()
        .await
        .unwrap();
    let ids: Vec<i64> = rows.iter().map(|row| row.id).collect();
    assert_eq!(ids, [on_sale, early, late]);
    let drafts = repo
        .find()
        .filter(shops::Column::Status.eq(Status::Draft))
        .filter(shops::Column::Previous.is_in([TextStatus::OnSale]))
        .filter(shops::Column::Digest.eq(vec![1_u8, 2]))
        .count()
        .await
        .unwrap();
    assert_eq!(drafts, 2);

    let is_draft = || shops::Column::Status.eq(Status::Draft);
    let publish = || shop(Status::OnSale, "10:00:00");
    let row = repo.update_if(late, publish(), is_draft()).await.unwrap();
    assert_eq!(row.status, Status::OnSale);
    let again = repo.update_if(late, publish(), is_draft()).await;
    assert!(matches!(again, Err(RepoError::Conflict)), "{again:?}");
}

#[tokio::test]
async fn bytes_that_do_not_fit_are_refused() {
    let db = db().await;
    let ctx = shops_context(&db).await;

    let result = insert::<shops::Entity>(&ctx, json!({"digest": vec![0; 5]})).await;
    assert_eq!(code_of(result, "digest"), "max_length");

    let photo = insert::<shops::Entity>(&ctx, json!({"photo": vec![0; 65_535]})).await;
    let photo = photo.unwrap().photo.unwrap();
    assert_eq!(photo, vec![0; 65_535]);
    let long = json!({"opens_at": "07:00", "photo": vec![0; 65_536]});
    let result = insert::<shops::Entity>(&ctx, long).await;
    if db.get_database_backend() == DbBackend::MySql {
        assert_eq!(code_of(result, "photo"), "max_length");
    } else {
        assert_eq!(result.unwrap().photo.unwrap().len(), 65_536);
    }
}

#[tokio::test]
async fn arrays_are_saved_from_json_and_read_back_the_same() {
    if !runs_on(&[DbBackend::Postgres]) {
        return;
    }
    let db = db().await;
    create_status(&db).await;
    let ctx = plain_context::<posts::Entity>(&db).await;

    let full = json!({
        "tags": ["a", "b,\"c", "", "NULL", "日本"],
        "scores": [1, -2],
        "ratios": [0.5],
        "flags": [true, false],
        "tokens": ["00000000-0000-0000-0000-000000000005"],
        "prices": ["12.50", "-3"],
        "days": ["2026-10-17"],
        "times": ["09:30:00", "09:30:00.000120"],
        "locals": ["2026-10-17T01:02:03.123456"],
        "at": ["2026-10-17T01:02:03.123456Z"],
        "offsets": ["2026-10-17T01:02:03.123456Z"],
        "hashes": [[0, 255], []],
        "documents": [{"a": [1]}, []],
        "history": ["OnSale", "Draft", "OnSale"],
        "text_history": ["OnSale"],
    });
    assert_round_trip::<posts::Entity>(&ctx, full.clone()).await;

    let with_all = |value: Value| {
        let mut row = full.clone();
        let columns = row.as_object_mut().unwrap();
        for (name, column) in columns.iter_mut().filter(|(name, _)| *name != "tags") {
            assert!(!name.is_empty());
            *column = value.clone();
        }
        columns["tags"] = json!([]);
        row
    };
    assert_round_trip::<posts::Entity>(&ctx, with_all(json!([]))).await;
    assert_round_trip::<posts::Entity>(&ctx, with_all(Value::Null)).await;
}

#[tokio::test]
async fn an_array_is_changed_as_a_whole() {
    if !runs_on(&[DbBackend::Postgres]) {
        return;
    }
    let db = db().await;
    create_status(&db).await;
    let ctx = plain_context::<posts::Entity>(&db).await;
    let repo = ctx.repo::<PlainDome<posts::Entity>>();
    let row = insert::<posts::Entity>(&ctx, json!({"tags": ["a"], "history": ["Draft"]})).await;
    let id = row.unwrap().id;

    let input = json!({"tags": ["b", "a"], "history": ["Draft", "OnSale"]});
    let am = repo.patch(Some(id), &columns(input)).await.unwrap();
    let row = repo.update(id, am.clone()).await.unwrap();
    assert_eq!(row.tags, ["b", "a"]);
    assert_eq!(row.history, Some(vec![Status::Draft, Status::OnSale]));
    assert_eq!(repo.update(id, am).await.unwrap(), row);

    let is_read = posts::Column::Tags.eq(row.tags.clone());
    let am = posts::ActiveModel {
        tags: Set(vec![]),
        ..Default::default()
    };
    let row = repo.update_if(id, am, is_read).await.unwrap();
    assert!(row.tags.is_empty());
}

#[tokio::test]
async fn unsigned_integers_keep_their_whole_range() {
    if !runs_on(&[DbBackend::Sqlite, DbBackend::MySql]) {
        return;
    }
    let db = db().await;
    let ctx = plain_context::<counters::Entity>(&db).await;
    for row in [
        json!({"tiny": u8::MAX, "small": u16::MAX, "medium": u32::MAX}),
        json!({"tiny": 0, "small": 0, "medium": 0}),
        json!({"tiny": 1, "small": null, "medium": null}),
    ] {
        assert_round_trip::<counters::Entity>(&ctx, row).await;
    }
}

#[tokio::test]
async fn a_bigint_unsigned_and_a_longblob_of_mysql_are_saved() {
    if !runs_on(&[DbBackend::MySql]) {
        return;
    }
    let db = db().await;
    let ctx = plain_context::<totals::Entity>(&db).await;
    for row in [
        json!({"big": u64::MAX, "file": vec![7; 90_000]}),
        json!({"big": 0, "file": []}),
        json!({"big": null, "file": null}),
    ] {
        assert_round_trip::<totals::Entity>(&ctx, row).await;
    }
}

//! Body conversion and save (`cakedome::patch`) called directly, without an HTTP layer.

use crate::common::Conventions;
use crate::common::PlainDome;
use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::key::Key;
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use sea_orm::prelude::Decimal;
use sea_orm::{ActiveModelTrait, ColumnTrait, DbBackend, EntityTrait, Set};
use serde_json::{Value, json};

use crate::common::{columns, registry};
use crate::entities::{configs, customers, logs, measures, order_items, orders, prices};
use crate::support::{context, db, insert_customer, insert_item, insert_order, past, user};

type Customers = PlainDome<customers::Entity>;
type Items = PlainDome<order_items::Entity>;

struct OrdersDome;

impl OrdersDome {
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
}

impl Dome for OrdersDome {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::CUSTOMER)
            .association(Self::ITEMS)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        vec!["items"]
    }
}

fn orders_registry() -> Registry {
    let mut r = registry();
    r.add(Customers::new()).conventions();
    r.add(Items::new()).conventions();
    r.add(OrdersDome);
    r.verify();
    r
}

const ALL: &[&str] = &[
    "entity.orders.*",
    "entity.order_items.*",
    "entity.customers.*",
];

/// The names are columns and nothing else, whatever their values look like.
#[tokio::test]
async fn every_key_is_a_column_name() {
    let db = db().await;
    let ctx = context(&db, user(ALL), orders_registry());
    let repo = ctx.repo::<OrdersDome>();
    let input = columns(json!({
        "data": {"title": "x"},
        "associated": ["items"],
        "acceptWarnings": 1,
        "items": [{"name": "A"}],
        "customer": {"id": 1},
        "modified": "2020-01-01T00:00:00Z",
        "id": 1,
    }));

    for id in [None, Some(1)] {
        match repo.patch(id, &input).await {
            Err(RepoError::Validation(errors)) => {
                for name in ["data", "associated", "acceptWarnings", "items", "customer"] {
                    assert_eq!(errors.0[name][0].code, "unknown", "{name}");
                }
                for name in ["modified", "id"] {
                    assert_eq!(errors.0[name][0].code, "read_only", "{name}");
                }
            }
            other => panic!("expected Validation: {:?}", other.err()),
        }
    }
}

#[tokio::test]
async fn a_false_condition_is_a_conflict_without_reading_the_row_again() {
    let db = db().await;
    let c = insert_customer(&db, "c", true).await;
    let o = insert_order(&db, c.id, "now").await;
    let ctx = context(&db, user(ALL), orders_registry());
    insert_item(&db, o.id, "A", 1).await;
    let repo = ctx.repo::<OrdersDome>();

    let stale = past() - chrono::Duration::seconds(1);
    let am = repo
        .patch(Some(o.id), &columns(json!({"title": "x"})))
        .await
        .unwrap();
    let res = repo
        .update_if(o.id, am, orders::Column::Modified.eq(stale))
        .await;

    assert!(matches!(res, Err(RepoError::Conflict)), "{:?}", res.err());
    let stored = orders::Entity::find_by_id(o.id)
        .one(&*db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored, o);
}

#[tokio::test]
async fn decimal_is_saved_and_read_back() {
    type Prices = PlainDome<prices::Entity>;
    let db = db().await;
    let mut r = registry();
    r.add(Prices::new()).conventions();
    let ctx = context(&db, user(&["entity.prices.*"]), r);
    let repo = ctx.repo::<Prices>();

    let saved = repo
        .insert(
            repo.patch(
                None,
                &columns(json!({"amount": "1234.5", "discount": "0.10"})),
            )
            .await
            .unwrap(),
        )
        .await
        .unwrap();
    let read = repo.get(saved.id).await.unwrap();
    let out = repo.to_json_one(&read.clone().into()).await.unwrap();

    assert_eq!(read.amount, Decimal::new(12345, 1));
    assert_eq!(read.discount, Some(Decimal::new(10, 2)));
    // SQLite stores a REAL, which has no trailing zeros.
    let digits = if db.get_database_backend() == DbBackend::Sqlite {
        ["1234.5", "0.1"]
    } else {
        ["1234.50", "0.10"]
    };
    assert_eq!([&out["amount"], &out["discount"]], digits);
}

#[tokio::test]
async fn double_is_saved_and_read_back() {
    type Measures = PlainDome<measures::Entity>;
    let db = db().await;
    let mut r = registry();
    r.add(Measures::new()).conventions();
    let ctx = context(&db, user(&["entity.measures.*"]), r);
    let repo = ctx.repo::<Measures>();

    let saved = repo
        .insert(
            repo.patch(None, &columns(json!({"ratio": 1.25, "weight": null})))
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    let read = repo.get(saved.id).await.unwrap();
    let out = repo.to_json_one(&read.clone().into()).await.unwrap();

    assert_eq!(read.ratio, 1.25);
    assert_eq!(out["ratio"], 1.25);
    assert_eq!(out["weight"], Value::Null);
}

#[tokio::test]
async fn a_double_sent_back_as_text_is_the_same() {
    type Measures = PlainDome<measures::Entity>;
    let db = db().await;
    let mut r = registry();
    r.add(Measures::new()).conventions();
    let ctx = context(&db, user(&["entity.measures.*"]), r);
    let repo = ctx.repo::<Measures>();

    for parts in [7.0, 21.0, 49.0, 13.0] {
        let given = json!({"ratio": 9335.0 / parts, "weight": null});
        let am = repo.patch(None, &columns(given)).await.unwrap();
        let saved = repo.insert(am).await.unwrap();
        let json = repo.to_json_one(&saved.clone().into()).await.unwrap();
        let text = json!({ "ratio": json["ratio"] }).to_string();

        let sent = serde_json::from_str(&text).unwrap();
        let am = repo.patch(Some(saved.id), &columns(sent)).await.unwrap();
        assert_eq!(repo.update(saved.id, am).await.unwrap(), saved, "{text}");
    }
}

#[tokio::test]
async fn json_is_saved_and_read_back() {
    type Configs = PlainDome<configs::Entity>;
    let db = db().await;
    let mut r = registry();
    r.add(Configs::new()).conventions();
    let ctx = context(&db, user(&["entity.configs.*"]), r);
    let repo = ctx.repo::<Configs>();
    let data = json!({"tags": ["a", "b"], "limit": 3, "nested": {"on": true}});

    let saved = repo
        .insert(
            repo.patch(None, &columns(json!({"data": data, "extra": null})))
                .await
                .unwrap(),
        )
        .await
        .unwrap();
    let read = repo.get(saved.id).await.unwrap();
    let out = repo.to_json_one(&read.clone().into()).await.unwrap();

    assert_eq!(read.data, data);
    assert_eq!(read.extra, None);
    assert_eq!(out["data"], data);
    assert_eq!(out["extra"], Value::Null);
}

#[tokio::test]
async fn messages_on_the_registry_replace_validation_texts() {
    type Customers = PlainDome<customers::Entity>;
    let db = db().await;
    let mut r = registry();
    r.add(Customers::new()).conventions();
    r.set_messages(&[
        ("required", "必須です"),
        ("max_length", "{max}文字までです"),
    ]);
    let ctx = context(&db, user(&["entity.customers.*"]), r);
    let repo = ctx.repo::<Customers>();

    match repo.patch(None, &columns(json!({"nothing": 1}))).await {
        Err(RepoError::Validation(errors)) => {
            assert_eq!(errors.0["name"][0].message, "必須です");
            assert_eq!(
                errors.0["nothing"][0].message, "This field does not exist",
                "keys missing from the table use the default message"
            );
        }
        other => panic!("expected Validation: {:?}", other.err()),
    }
    match repo
        .patch(None, &columns(json!({"name": "x".repeat(51)})))
        .await
    {
        Err(RepoError::Validation(errors)) => {
            assert_eq!(errors.0["name"][0].message, "50文字までです");
        }
        other => panic!("expected Validation: {:?}", other.err()),
    }
}

type Logs = PlainDome<logs::Entity>;

async fn patch_and_save<D: Dome>(
    ctx: &Context,
    id: Key<D>,
    input: Value,
) -> Result<<D::Entity as EntityTrait>::Model, RepoError> {
    let repo = ctx.repo::<D>();
    let am = repo.patch(Some(id.clone()), &columns(input)).await?;
    repo.update(id, am).await
}

#[tokio::test]
async fn a_table_without_a_modified_column_is_updated_without_the_lock() {
    let db = db().await;
    let log = logs::ActiveModel {
        message: Set("a".to_string()),
        ..Default::default()
    }
    .insert(&*db)
    .await
    .unwrap();
    let mut r = registry();
    r.add(Logs::new()).conventions();
    let ctx = context(&db, user(&["entity.logs.*"]), r);

    let saved = patch_and_save::<Logs>(&ctx, log.id, json!({"message": "b"}))
        .await
        .unwrap();

    assert_eq!(saved.message, "b");
}

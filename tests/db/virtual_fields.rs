//! Virtual fields: values a Dome computes per row for the JSON output and the display name of a
//! target, typed in the schema, never written.

use crate::common::Conventions;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig, VirtualField, VirtualFuture};
use cakedome::patch::{PatchError, Patching};
use cakedome::policy::ColumnAccess;
use cakedome::registry::Registry;
use cakedome::repo::{Loaded, RepoError};
use chrono::{DateTime, NaiveDate, Utc};
use sea_orm::prelude::Decimal;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, DbErr, Set};
use serde_json::{Value, json};

use crate::common::registry;
use crate::entities::{customers, master_tags, order_items, orders, setting_order_tags};
use crate::support::{context, db, identity, insert_customer, insert_tag, past};

const TS: &str = "2020-01-01T00:00:00.000000Z";
const ALL: &[&str] = &["entity.*"];
const WITH_NAMES: &[&str] = &["entity.*", "customers.view_name"];

/// Counts the calls of the value functions that look for it on the Context.
#[derive(Clone, Default)]
struct Calls(Arc<AtomicUsize>);

impl Calls {
    fn get(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

fn count(ctx: &Context) {
    if let Some(calls) = ctx.extension::<Calls>() {
        calls.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn caption_of(row: &customers::Model) -> String {
    format!("{}（{}）", row.name, row.id)
}

fn caption<'a>(ctx: &'a Context, row: &'a customers::Model) -> VirtualFuture<'a, String> {
    Box::pin(async move {
        count(ctx);
        Ok(caption_of(row))
    })
}

/// Customers whose display name is the virtual `caption`, hidden with `name` from an identity
/// without `customers.view_name`.
struct Customers;

impl Customers {
    const CAPTION: VirtualField<customers::Entity, String> = VirtualField::new("caption");
}

#[async_trait]
impl Dome for Customers {
    type Entity = customers::Entity;

    fn initialize(t: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        t.conventions()
            .virtual_field(Self::CAPTION, |f| f.label("表示名").value(caption))
            .display_field(Self::CAPTION)
    }

    async fn column_access(
        &self,
        ctx: &Context,
    ) -> Result<ColumnAccess<customers::Entity>, RepoError> {
        let access = ColumnAccess::all();
        if ctx.identity().can("customers.view_name") {
            return Ok(access);
        }
        Ok(access.hide(customers::Column::Name).hide(Self::CAPTION))
    }
}

struct Tags;

impl Dome for Tags {
    type Entity = master_tags::Entity;

    fn initialize(t: DomeConfig<'_, master_tags::Entity>) -> DomeConfig<'_, master_tags::Entity> {
        t.conventions()
    }
}

fn line<'a>(ctx: &'a Context, row: &'a order_items::Model) -> VirtualFuture<'a, String> {
    Box::pin(async move {
        count(ctx);
        Ok(format!("{}: {}", row.seq, row.name))
    })
}

struct Items;

impl Items {
    const LINE: VirtualField<order_items::Entity, String> = VirtualField::new("line");
}

impl Dome for Items {
    type Entity = order_items::Entity;

    fn initialize(t: DomeConfig<'_, order_items::Entity>) -> DomeConfig<'_, order_items::Entity> {
        t.conventions()
            .virtual_field(Self::LINE, |f| f.label("明細").value(line))
    }
}

fn note_text<'a>(
    ctx: &'a Context,
    row: &'a setting_order_tags::Model,
) -> VirtualFuture<'a, String> {
    Box::pin(async move {
        count(ctx);
        Ok(row.note.clone().unwrap_or_else(|| "なし".to_string()))
    })
}

struct Links;

impl Links {
    const NOTE_TEXT: VirtualField<setting_order_tags::Entity, String> =
        VirtualField::new("note_text");
}

impl Dome for Links {
    type Entity = setting_order_tags::Entity;

    fn initialize(
        t: DomeConfig<'_, setting_order_tags::Entity>,
    ) -> DomeConfig<'_, setting_order_tags::Entity> {
        t.conventions()
            .virtual_field(Self::NOTE_TEXT, |f| f.label("メモ").value(note_text))
    }
}

struct Orders;

impl Orders {
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, Links, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

impl Dome for Orders {
    type Entity = orders::Entity;

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions()
            .association(Self::CUSTOMER)
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }
}

fn orders_registry() -> Registry {
    let mut r = registry();
    r.add(Customers);
    r.add(Tags);
    r.add(Items);
    r.add(Links);
    r.add(Orders);
    r.verify();
    r
}

/// A Context with the Calls counter; `names` lets the identity view the names.
fn counted(db: &DatabaseConnection, names: bool) -> (Context, Calls) {
    let calls = Calls::default();
    let patterns = if names { WITH_NAMES } else { ALL };
    let ctx = context(db, identity(patterns), orders_registry()).with_extension(calls.clone());
    (ctx, calls)
}

async fn insert_order(db: &DatabaseConnection, customer_id: i64) -> orders::Model {
    orders::ActiveModel {
        customer_id: Set(customer_id),
        title: Set("注文".to_string()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn insert_item(db: &DatabaseConnection, order_id: i64, name: &str, seq: i32) {
    order_items::ActiveModel {
        order_id: Set(order_id),
        name: Set(name.to_string()),
        seq: Set(seq),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
}

async fn insert_link(
    db: &DatabaseConnection,
    order_id: i64,
    tag_id: i64,
    note: Option<&str>,
) -> setting_order_tags::Model {
    setting_order_tags::ActiveModel {
        order_id: Set(order_id),
        tag_id: Set(tag_id),
        seq: Set(1),
        note: Set(note.map(str::to_string)),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn customers_json(ctx: &Context) -> Result<Vec<Value>, RepoError> {
    let rows: Vec<Loaded<customers::Model>> = ctx
        .repo::<Customers>()
        .find()
        .all()
        .await?
        .into_iter()
        .map(Loaded::from)
        .collect();
    ctx.repo::<Customers>().to_json(&rows).await
}

async fn order_json(ctx: &Context, id: i64) -> Result<Value, RepoError> {
    let row = ctx
        .repo::<Orders>()
        .find()
        .filter(orders::Column::Id.eq(id))
        .contain(Orders::CUSTOMER)
        .all()
        .await?
        .remove(0);
    ctx.repo::<Orders>().to_json_one(&row).await
}

fn schema_field<'a>(schema: &'a Value, name: &str) -> Option<&'a Value> {
    schema["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == name)
}

fn relation<'a>(schema: &'a Value, name: &str) -> &'a Value {
    schema["relations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == name)
        .unwrap()
}

#[tokio::test]
async fn a_visible_virtual_field_is_output_and_labels_a_target_once_per_row() {
    let db = db().await;
    let (ctx, calls) = counted(&db, true);
    let c = insert_customer(&db, "山田", true).await;
    let o = insert_order(&db, c.id).await;
    let caption = caption_of(&c);

    let top = customers_json(&ctx).await.unwrap();
    assert_eq!(
        top,
        [json!({
            "id": c.id, "name": "山田", "email": null, "account_no": null,
            "created": TS, "modified": TS, "caption": caption,
        })]
    );
    assert_eq!(calls.get(), 1);

    let order = order_json(&ctx, o.id).await.unwrap();
    assert_eq!(
        order["customer"],
        json!({
            "id": c.id, "name": "山田", "email": null, "account_no": null,
            "created": TS, "modified": TS, "caption": caption, "_label": caption,
        })
    );
    assert_eq!(
        calls.get(),
        2,
        "the JSON and the _label share one computation"
    );
}

#[tokio::test]
async fn a_hidden_virtual_field_is_not_computed_and_the_label_is_the_key() {
    let db = db().await;
    let (ctx, calls) = counted(&db, false);
    let c = insert_customer(&db, "山田", true).await;
    let o = insert_order(&db, c.id).await;

    let top = customers_json(&ctx).await.unwrap();
    assert_eq!(
        top,
        [json!({
            "id": c.id, "email": null, "account_no": null, "created": TS, "modified": TS,
        })]
    );

    let order = order_json(&ctx, o.id).await.unwrap();
    assert_eq!(
        order["customer"],
        json!({
            "id": c.id, "email": null, "account_no": null, "created": TS, "modified": TS,
            "_label": c.id.to_string(),
        })
    );
    assert_eq!(calls.get(), 0);
}

#[tokio::test]
async fn the_schema_shows_a_visible_virtual_field_read_only_without_computing_it() {
    let db = db().await;
    let (named, named_calls) = counted(&db, true);
    let (unnamed, unnamed_calls) = counted(&db, false);

    let schema =
        serde_json::to_value(named.repo::<Customers>().schema().build().await.unwrap()).unwrap();
    assert_eq!(
        schema_field(&schema, "caption"),
        Some(&json!({
            "name": "caption", "type": "string", "label": "表示名",
            "required": false, "nullable": false, "readOnly": true,
        }))
    );
    assert_eq!(schema["entity"]["displayField"], "caption");

    let schema =
        serde_json::to_value(unnamed.repo::<Customers>().schema().build().await.unwrap()).unwrap();
    assert_eq!(schema_field(&schema, "caption"), None);
    assert_eq!(schema_field(&schema, "name"), None);
    assert_eq!(schema["entity"]["displayField"], "id");

    assert_eq!((named_calls.get(), unnamed_calls.get()), (0, 0));
}

#[tokio::test]
async fn the_join_data_and_the_nested_schemas_show_the_virtual_fields_of_their_dome() {
    let db = db().await;
    let (ctx, _) = counted(&db, true);
    let c = insert_customer(&db, "山田", true).await;
    let o = insert_order(&db, c.id).await;
    insert_item(&db, o.id, "ペン", 2).await;
    let tag = insert_tag(&db, "urgent", true).await;
    let link = insert_link(&db, o.id, tag.id, None).await;

    let row = ctx
        .repo::<Orders>()
        .find()
        .filter(orders::Column::Id.eq(o.id))
        .contain(Orders::ITEMS)
        .contain(Orders::TAGS)
        .all()
        .await
        .unwrap()
        .remove(0);
    let json = ctx.repo::<Orders>().to_json_one(&row).await.unwrap();
    assert_eq!(json["items"][0]["line"], "2: ペン");
    assert_eq!(
        json["tags"][0]["_joinData"],
        json!({
            "id": link.id, "order_id": o.id, "tag_id": tag.id, "seq": 1, "note": null,
            "note_text": "なし",
        })
    );

    let schema = serde_json::to_value(
        ctx.repo::<Orders>()
            .schema()
            .contain(Orders::ITEMS)
            .contain(Orders::TAGS)
            .build()
            .await
            .unwrap(),
    )
    .unwrap();
    let items = &relation(&schema, "items")["schema"];
    assert_eq!(schema_field(items, "line").unwrap()["readOnly"], true);
    let join = &relation(&schema, "tags")["joinSchema"];
    assert_eq!(
        schema_field(join, "note_text"),
        Some(&json!({
            "name": "note_text", "type": "string", "label": "メモ",
            "required": false, "nullable": false, "readOnly": true,
        }))
    );
}

/// Every type a virtual field can have, computed from a customer.
struct Typed;

impl Typed {
    const NAME_LENGTH: VirtualField<customers::Entity, i32> = VirtualField::new("name_length");
    const BIG_ID: VirtualField<customers::Entity, i64> = VirtualField::new("big_id");
    const ACTIVE: VirtualField<customers::Entity, bool> = VirtualField::new("active");
    const CREATED_ON: VirtualField<customers::Entity, NaiveDate> = VirtualField::new("created_on");
    const CREATED_AT: VirtualField<customers::Entity, DateTime<Utc>> =
        VirtualField::new("created_at");
    const POINTS: VirtualField<customers::Entity, Decimal> = VirtualField::new("points");
    const MAIL: VirtualField<customers::Entity, Option<String>> = VirtualField::new("mail");
    const ACCOUNT: VirtualField<customers::Entity, Option<i64>> = VirtualField::new("account");
    const RATE: VirtualField<customers::Entity, Option<Decimal>> = VirtualField::new("rate");
}

impl Dome for Typed {
    type Entity = customers::Entity;

    fn initialize(t: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        t.conventions()
            .virtual_field(Self::NAME_LENGTH, |f| {
                f.value(|_, row| Box::pin(async move { Ok(row.name.chars().count() as i32) }))
            })
            .virtual_field(Self::BIG_ID, |f| {
                f.value(|_, row| Box::pin(async move { Ok(row.id * 10_000_000_000) }))
            })
            .virtual_field(Self::ACTIVE, |f| {
                f.value(|_, row| Box::pin(async move { Ok(row.is_active) }))
            })
            .virtual_field(Self::CREATED_ON, |f| {
                f.value(|_, row| Box::pin(async move { Ok(row.created.date_naive()) }))
            })
            .virtual_field(Self::CREATED_AT, |f| {
                f.value(|_, row| Box::pin(async move { Ok(row.created) }))
            })
            .virtual_field(Self::POINTS, |f| {
                f.decimal(10, 2).value(|_, row| {
                    Box::pin(async move { Ok(Decimal::new(row.account_no.unwrap_or(0), 1)) })
                })
            })
            .virtual_field(Self::MAIL, |f| {
                f.value(|_, row| Box::pin(async move { Ok(row.email.clone()) }))
            })
            .virtual_field(Self::ACCOUNT, |f| {
                f.value(|_, row| Box::pin(async move { Ok(row.account_no) }))
            })
            .virtual_field(Self::RATE, |f| {
                f.decimal(5, 1)
                    .value(|_, _| Box::pin(async move { Ok(None) }))
            })
    }
}

#[tokio::test]
async fn each_type_of_virtual_field_has_its_json_value_and_schema_type() {
    let db = db().await;
    let mut r = registry();
    r.add(Typed);
    r.verify();
    let ctx = context(&db, identity(ALL), r);
    let c = customers::ActiveModel {
        name: Set("山田".to_string()),
        account_no: Set(Some(123)),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(&*db)
    .await
    .unwrap();

    let json = ctx
        .repo::<Typed>()
        .to_json_one(&Loaded::from(c.clone()))
        .await
        .unwrap();
    let values: Vec<Value> = [
        "name_length",
        "big_id",
        "active",
        "created_on",
        "created_at",
        "points",
        "mail",
        "account",
        "rate",
    ]
    .iter()
    .map(|name| json[*name].clone())
    .collect();
    assert_eq!(
        values,
        [
            json!(2),
            json!(c.id * 10_000_000_000),
            json!(true),
            json!("2020-01-01"),
            json!(TS),
            json!("12.30"),
            Value::Null,
            json!(123),
            Value::Null,
        ]
    );

    let schema = serde_json::to_value(ctx.repo::<Typed>().schema().build().await.unwrap()).unwrap();
    let kinds: Vec<(&str, Value, Value)> = [
        "name_length",
        "big_id",
        "active",
        "created_on",
        "created_at",
        "points",
        "mail",
        "account",
        "rate",
    ]
    .iter()
    .map(|name| {
        let f = schema_field(&schema, name).unwrap();
        (*name, f["type"].clone(), f["nullable"].clone())
    })
    .collect();
    assert_eq!(
        kinds,
        [
            ("name_length", json!("integer"), json!(false)),
            ("big_id", json!("big_integer"), json!(false)),
            ("active", json!("boolean"), json!(false)),
            ("created_on", json!("date"), json!(false)),
            ("created_at", json!("datetime"), json!(false)),
            ("points", json!("decimal"), json!(false)),
            ("mail", json!("string"), json!(true)),
            ("account", json!("big_integer"), json!(true)),
            ("rate", json!("decimal"), json!(true)),
        ]
    );
    let points = schema_field(&schema, "points").unwrap();
    assert_eq!(
        (&points["precision"], &points["scale"]),
        (&json!(10), &json!(2))
    );
    let rate = schema_field(&schema, "rate").unwrap();
    assert_eq!((&rate["precision"], &rate["scale"]), (&json!(5), &json!(1)));
    let mail = schema_field(&schema, "mail").unwrap();
    assert_eq!(
        (&mail["label"], mail.get("maxLength")),
        (&json!("mail"), None),
        "without a label the name is used, and a string has no length"
    );
}

fn codes<T>(res: Result<T, PatchError>) -> Vec<(String, &'static str)> {
    match res {
        Err(PatchError::Invalid(errors)) => errors
            .0
            .into_iter()
            .flat_map(|(key, list)| list.into_iter().map(move |e| (key.clone(), e.code)))
            .collect(),
        Err(e) => panic!("expected invalid input: {e:?}"),
        Ok(_) => panic!("expected invalid input"),
    }
}

#[tokio::test]
async fn patch_refuses_a_virtual_field_read_only_when_visible_and_unknown_when_hidden() {
    let db = db().await;
    let (named, calls) = counted(&db, true);
    let (unnamed, _) = counted(&db, false);
    let c = insert_customer(&db, "山田", true).await;
    let body = json!({"data": {"caption": "別名"}});

    let edit = named.repo::<Customers>().patch(Some(c.id), &body).await;
    let add = named
        .repo::<Customers>()
        .patch(None, &json!({"data": {"name": "新規", "caption": "別名"}}))
        .await;
    let hidden = unnamed.repo::<Customers>().patch(Some(c.id), &body).await;

    assert_eq!(codes(edit), [("caption".to_string(), "read_only")]);
    assert_eq!(codes(add), [("caption".to_string(), "read_only")]);
    assert_eq!(codes(hidden), [("caption".to_string(), "unknown")]);
    assert_eq!(calls.get(), 0);
}

/// The ranks of an app, read for a whole list in advance.
#[derive(Clone)]
struct Ranks(HashMap<i64, i64>);

fn rank<'a>(ctx: &'a Context, row: &'a customers::Model) -> VirtualFuture<'a, i64> {
    Box::pin(async move {
        if let Some(ranks) = ctx.extension::<Ranks>() {
            return Ok(ranks.0[&row.id]);
        }
        count(ctx);
        let stored = ctx.repo::<Ranked>().get(row.id).await?;
        Ok(stored.account_no.unwrap_or(0))
    })
}

struct Ranked;

impl Ranked {
    const RANK: VirtualField<customers::Entity, i64> = VirtualField::new("rank");
}

impl Dome for Ranked {
    type Entity = customers::Entity;

    fn initialize(t: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        t.conventions()
            .virtual_field(Self::RANK, |f| f.label("ランク").value(rank))
    }
}

#[tokio::test]
async fn a_value_reads_the_db_or_what_the_app_put_on_the_context() {
    let db = db().await;
    let mut ids = Vec::new();
    for (name, account) in [("山田", 7), ("佐藤", 9)] {
        let c = customers::ActiveModel {
            name: Set(name.to_string()),
            account_no: Set(Some(account)),
            is_active: Set(true),
            created: Set(past()),
            modified: Set(past()),
            ..Default::default()
        }
        .insert(&*db)
        .await
        .unwrap();
        ids.push(c.id);
    }
    let ranked = || {
        let mut r = registry();
        r.add(Ranked);
        r.verify();
        r
    };
    let ranks_of = |jsons: Vec<Value>| -> Vec<Value> {
        jsons.into_iter().map(|j| j["rank"].clone()).collect()
    };
    let rows = |ctx: Context| async move {
        let rows: Vec<Loaded<customers::Model>> = ctx
            .repo::<Ranked>()
            .find()
            .all()
            .await
            .unwrap()
            .into_iter()
            .map(Loaded::from)
            .collect();
        ctx.repo::<Ranked>().to_json(&rows).await.unwrap()
    };

    let looked_up = Calls::default();
    let ctx = context(&db, identity(ALL), ranked()).with_extension(looked_up.clone());
    assert_eq!(ranks_of(rows(ctx).await), [json!(7), json!(9)]);
    assert_eq!(looked_up.get(), 2);

    let prefetched = Calls::default();
    let ranks = Ranks(HashMap::from([(ids[0], 7), (ids[1], 9)]));
    let ctx = context(&db, identity(ALL), ranked())
        .with_extension(prefetched.clone())
        .with_extension(ranks);
    assert_eq!(ranks_of(rows(ctx).await), [json!(7), json!(9)]);
    assert_eq!(prefetched.get(), 0);
}

fn broken<'a>(_ctx: &'a Context, _row: &'a customers::Model) -> VirtualFuture<'a, String> {
    Box::pin(async move { Err(RepoError::Db(DbErr::Custom("broken value".to_string()))) })
}

struct Failing;

impl Failing {
    const BROKEN: VirtualField<customers::Entity, String> = VirtualField::new("broken");
}

impl Dome for Failing {
    type Entity = customers::Entity;

    fn initialize(t: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        t.conventions()
            .virtual_field(Self::BROKEN, |f| f.value(broken))
    }
}

struct FailingOrders;

impl FailingOrders {
    const CUSTOMER: BelongsToOf<Self, Failing> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
}

impl Dome for FailingOrders {
    type Entity = orders::Entity;

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions().association(Self::CUSTOMER)
    }
}

fn is_broken<T: std::fmt::Debug>(res: &Result<T, RepoError>) -> bool {
    matches!(res, Err(RepoError::Db(e)) if e.to_string().contains("broken value"))
}

#[tokio::test]
async fn an_error_of_a_value_is_returned_for_a_top_row_and_a_target() {
    let db = db().await;
    let mut r = registry();
    r.add(Failing);
    r.add(FailingOrders);
    r.verify();
    let ctx = context(&db, identity(ALL), r);
    let c = insert_customer(&db, "山田", true).await;
    let o = insert_order(&db, c.id).await;

    let top = ctx
        .repo::<Failing>()
        .to_json_one(&Loaded::from(c.clone()))
        .await;
    assert!(is_broken(&top), "{top:?}");

    let row = ctx
        .repo::<FailingOrders>()
        .find()
        .filter(orders::Column::Id.eq(o.id))
        .contain(FailingOrders::CUSTOMER)
        .all()
        .await
        .unwrap()
        .remove(0);
    let target = ctx.repo::<FailingOrders>().to_json_one(&row).await;
    assert!(is_broken(&target), "{target:?}");

    ctx.repo::<Failing>().schema().build().await.unwrap();
}

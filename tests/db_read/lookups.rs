//! The default contain by permission, and `load` with a declaration that does not match the
//! registration or comes from a Dome that is not registered.

use crate::common::Conventions;
use crate::common::PlainDome;

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::Set;
use sea_orm::{ActiveModelTrait, DatabaseConnection};
use serde_json::json;

use crate::common::registry;
use crate::entities::{customers, master_tags, order_items, orders, setting_order_tags};
use crate::support::{context, db, insert_customer, insert_order, item_row, user};

type Tags = PlainDome<master_tags::Entity>;
type Customers = PlainDome<customers::Entity>;
type OrderTags = PlainDome<setting_order_tags::Entity>;

async fn tag_named(
    db: &DatabaseConnection,
    code: &str,
    name: &str,
    active: bool,
) -> master_tags::Model {
    master_tags::ActiveModel {
        code: Set(code.to_string()),
        name: Set(name.to_string()),
        is_active: Set(active),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

struct ItemsDome;

impl ItemsDome {
    const TAG: BelongsToOf<Self, Tags> = BelongsToOf::new("tag", order_items::Column::TagId);
}

impl Dome for ItemsDome {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, order_items::Entity>) -> DomeConfig<'_, order_items::Entity> {
        e.conventions().association(Self::TAG)
    }
}

struct OrdersDome;

impl OrdersDome {
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    const ITEMS: HasManyOf<Self, ItemsDome> = HasManyOf::new("items", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, OrderTags, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

impl Dome for OrdersDome {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::CUSTOMER)
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        vec!["items", "items.tag", "customer"]
    }
}

fn orders_registry() -> Registry {
    let mut r = registry();
    r.add(Customers::new()).conventions();
    r.add(Tags::new()).conventions();
    r.add(OrderTags::new()).conventions();
    r.add(ItemsDome);
    r.add(OrdersDome);
    r.verify();
    r
}

const ALL: &[&str] = &[
    "entity.orders.*",
    "entity.order_items.*",
    "entity.customers.*",
    "entity.master_tags.*",
    "entity.setting_order_tags.*",
];

async fn order_with_tagged_item(db: &DatabaseConnection) -> (orders::Model, i64) {
    let c = insert_customer(db, "lk_顧客", true).await;
    let tag = tag_named(db, "lk_item_tag", "lk_タグ", true).await;
    let o = insert_order(db, c.id, "注文").await;
    order_items::ActiveModel {
        tag_id: Set(Some(tag.id)),
        ..item_row(o.id, "明細", 0)
    }
    .insert(db)
    .await
    .unwrap();
    (o, tag.id)
}

#[tokio::test]
async fn the_default_contain_stops_at_the_level_the_user_cannot_view() {
    let db = db().await;
    let (order, tag_id) = order_with_tagged_item(&db).await;
    let no_tags: &[&str] = &[
        "entity.orders.*",
        "entity.order_items.*",
        "entity.customers.*",
    ];
    let no_items: &[&str] = &[
        "entity.orders.*",
        "entity.customers.*",
        "entity.master_tags.*",
    ];

    for (patterns, items, tag) in [
        (ALL, true, true),
        (no_tags, true, false),
        (no_items, false, false),
    ] {
        let ctx = context(&db, user(patterns), orders_registry());
        let repo = ctx.repo::<OrdersDome>();
        let detail = repo.get_detail(order.id).await.unwrap();
        let row = repo.to_json_one(&detail).await.unwrap();

        assert_eq!(row["customer"]["id"], json!(order.customer_id));
        assert_eq!(row.get("items").is_some(), items, "{patterns:?}");
        assert_eq!(row["items"][0].get("tag").is_some(), tag, "{patterns:?}");
        if tag {
            assert_eq!(row["items"][0]["tag"]["id"], json!(tag_id));
        }
    }
}

#[tokio::test]
async fn load_with_a_declaration_that_does_not_match_the_registration_is_a_usage_error() {
    let db = db().await;
    let (order, _) = order_with_tagged_item(&db).await;
    let ctx = context(&db, user(ALL), orders_registry());
    let repo = ctx.repo::<OrdersDome>();
    let rows = std::slice::from_ref(&order);

    let unknown: BelongsToOf<OrdersDome, Customers> =
        BelongsToOf::new("ghost", orders::Column::CustomerId);
    match repo.load(rows, unknown).await {
        Err(RepoError::Usage(e)) => assert!(
            e.contains("no association with that name is registered"),
            "{e}"
        ),
        other => panic!("expected Usage: {:?}", other.err()),
    }

    let other_kind: HasManyOf<OrdersDome, ItemsDome> =
        HasManyOf::new("customer", order_items::Column::OrderId);
    match repo.load(rows, other_kind).await {
        Err(RepoError::Usage(e)) => {
            assert!(e.contains("the kind or type differs"), "{e}");
        }
        other => panic!("expected Usage: {:?}", other.err()),
    }
}

#[tokio::test]
async fn many_to_many_load_of_no_rows_is_empty() {
    let db = db().await;
    let ctx = context(&db, user(ALL), orders_registry());

    let none: [orders::Model; 0] = [];
    let loaded = ctx
        .repo::<OrdersDome>()
        .load(&none, OrdersDome::TAGS)
        .await
        .unwrap();

    assert!(loaded.is_empty());
}

#[tokio::test]
async fn an_association_of_a_dome_that_is_not_registered_is_not_registered() {
    let db = db().await;
    let (order, _) = order_with_tagged_item(&db).await;
    // Another Dome of the entity does not stand in for it.
    for other_dome in [false, true] {
        let mut r = registry();
        if other_dome {
            r.add(PlainDome::<orders::Entity>::new());
        }
        let ctx = context(&db, user(ALL), r);
        let repo = ctx.repo::<OrdersDome>();
        let rows = std::slice::from_ref(&order);

        let loaded = repo.load(rows, OrdersDome::ITEMS).await.map(drop);
        let has = repo.find().has(OrdersDome::ITEMS).all().await.map(drop);
        let contained = repo.find().contain(OrdersDome::CUSTOMER).all().await;
        let items = repo.has_many(OrdersDome::ITEMS, order.id);
        let deleted_items = items.delete_all().await;
        let deleted = repo.find().only_deleted().all().await;

        for (operation, result) in [
            ("load", loaded),
            ("has", has),
            ("contain", contained.map(drop)),
            ("delete_all", deleted_items),
            ("only_deleted", deleted.map(drop)),
        ] {
            assert!(
                matches!(&result, Err(RepoError::NotRegistered(name)) if name == "orders"),
                "{operation}, another Dome: {other_dome}: {result:?}"
            );
        }
    }
}

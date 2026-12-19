//! A contained association takes its keys from the registered declaration, also when the caller
//! passes another declaration of the same name and type (whose keys are not part of the type).

use crate::common::Conventions;
use cakedome::association::{BelongsToOf, HasManyOf, HasOneOf, ManyToManyOf};
use cakedome::policy::{EntityPolicy, TablePolicy};
use cakedome::registry::{Registry, RepoConfig};
use cakedome::repo::{DefaultRepo, Loaded, Repo};
use sea_orm::{ActiveModelTrait, DatabaseConnection, Set};

use crate::common::registry;
use crate::entities::{master_tags, order_items, orders, setting_order_tags};
use crate::support::{context, db, identity, past};

const ALL: &[&str] = &[
    "entity.orders.*",
    "entity.order_items.*",
    "entity.master_tags.*",
    "entity.setting_order_tags.*",
];

type Tags = DefaultRepo<master_tags::Entity>;
type Links = DefaultRepo<setting_order_tags::Entity>;

struct ItemsRepo;

impl ItemsRepo {
    const ORDER: BelongsToOf<Self, OrdersRepo> =
        BelongsToOf::new("order", order_items::Column::OrderId);
    /// Not registered: `ORDER` with another foreign key.
    const ORDER_BY_TAG: BelongsToOf<Self, OrdersRepo> =
        BelongsToOf::new("order", order_items::Column::TagId);
}

impl Repo for ItemsRepo {
    type Entity = order_items::Entity;

    fn initialize(e: RepoConfig<'_, order_items::Entity>) -> RepoConfig<'_, order_items::Entity> {
        e.conventions().association(Self::ORDER)
    }
}

impl TablePolicy for ItemsRepo {}
impl EntityPolicy for ItemsRepo {}

/// Registered with `binding_key(customer_id)`: the children of an order are those whose order id
/// is the order's customer id. The `_BARE` declarations are not registered and bind to `id`.
struct OrdersRepo;

impl OrdersRepo {
    const ITEMS: HasManyOf<Self, ItemsRepo> = HasManyOf::new("items", order_items::Column::OrderId)
        .binding_key(orders::Column::CustomerId);
    const ITEMS_BARE: HasManyOf<Self, ItemsRepo> =
        HasManyOf::new("items", order_items::Column::OrderId);
    const ITEM: HasOneOf<Self, ItemsRepo> =
        HasOneOf::new("item", order_items::Column::OrderId).binding_key(orders::Column::CustomerId);
    const ITEM_BARE: HasOneOf<Self, ItemsRepo> =
        HasOneOf::new("item", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, Links, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    )
    .binding_key(orders::Column::CustomerId);
    const TAGS_BARE: ManyToManyOf<Self, Links, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

impl Repo for OrdersRepo {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::ITEMS)
            .association(Self::ITEM)
            .association(Self::TAGS)
    }
}

impl TablePolicy for OrdersRepo {}
impl EntityPolicy for OrdersRepo {}

/// Orders 1 and 2 with crossed customer ids (2 and 1). Item "x" has order 1 and tag 2, "y" order
/// 2 and tag 1; tag "t1" is linked to order 1 and "t2" to order 2.
async fn setup(db: &DatabaseConnection) -> cakedome::Context {
    for (id, customer) in [(1, 2), (2, 1)] {
        orders::ActiveModel {
            id: Set(id),
            customer_id: Set(customer),
            title: Set(format!("o{id}")),
            is_active: Set(true),
            created: Set(past()),
            modified: Set(past()),
        }
        .insert(db)
        .await
        .unwrap();
    }
    for (name, order, tag) in [("x", 1, 2), ("y", 2, 1)] {
        order_items::ActiveModel {
            order_id: Set(order),
            tag_id: Set(Some(tag)),
            name: Set(name.to_string()),
            is_active: Set(true),
            created: Set(past()),
            modified: Set(past()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
    }
    for id in [1, 2] {
        master_tags::ActiveModel {
            id: Set(id),
            code: Set(format!("t{id}")),
            name: Set(format!("t{id}")),
            is_active: Set(true),
        }
        .insert(db)
        .await
        .unwrap();
        setting_order_tags::ActiveModel {
            order_id: Set(id),
            tag_id: Set(id),
            seq: Set(0),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
    }
    let mut r: Registry = registry();
    r.add(Tags::new()).conventions();
    r.add(Links::new()).conventions();
    r.add(ItemsRepo);
    r.add(OrdersRepo);
    r.verify();
    context(db, identity(ALL), r)
}

type Summary = (i64, Vec<String>, Option<String>, Vec<String>);

fn summary(
    rows: &[Loaded<orders::Model>],
    items: HasManyOf<OrdersRepo, ItemsRepo>,
    item: HasOneOf<OrdersRepo, ItemsRepo>,
    tags: ManyToManyOf<OrdersRepo, Links, Tags>,
) -> Vec<Summary> {
    let mut out: Vec<Summary> = rows
        .iter()
        .map(|o| {
            (
                o.id,
                o.related(items)
                    .unwrap()
                    .iter()
                    .map(|i| i.name.clone())
                    .collect(),
                o.related(item).unwrap().map(|i| i.name.clone()),
                o.related(tags)
                    .unwrap()
                    .iter()
                    .map(|t| t.code.clone())
                    .collect(),
            )
        })
        .collect();
    out.sort();
    out
}

fn expected() -> Vec<Summary> {
    let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    vec![
        (1, names(&["y"]), Some("y".to_string()), names(&["t2"])),
        (2, names(&["x"]), Some("x".to_string()), names(&["t1"])),
    ]
}

#[tokio::test]
async fn has_and_many_to_many_children_go_to_the_parent_the_registration_names() {
    let db = db().await;
    let ctx = setup(&db).await;
    let read = |items, item, tags| {
        let ctx = &ctx;
        async move {
            let rows = ctx
                .repo::<OrdersRepo>()
                .find()
                .contain(items)
                .contain(item)
                .contain(tags)
                .all()
                .await
                .unwrap();
            summary(&rows, items, item, tags)
        }
    };

    let registered = read(OrdersRepo::ITEMS, OrdersRepo::ITEM, OrdersRepo::TAGS).await;
    let bare = read(
        OrdersRepo::ITEMS_BARE,
        OrdersRepo::ITEM_BARE,
        OrdersRepo::TAGS_BARE,
    )
    .await;
    let mut chunks = ctx
        .repo::<OrdersRepo>()
        .find()
        .contain(OrdersRepo::ITEMS_BARE)
        .contain(OrdersRepo::ITEM_BARE)
        .contain(OrdersRepo::TAGS_BARE)
        .chunk_by_id(1)
        .unwrap();
    let mut paged = Vec::new();
    while let Some(page) = chunks.next_page().await.unwrap() {
        paged.extend(summary(
            &page,
            OrdersRepo::ITEMS_BARE,
            OrdersRepo::ITEM_BARE,
            OrdersRepo::TAGS_BARE,
        ));
    }

    assert_eq!(registered, expected());
    assert_eq!(bare, expected());
    assert_eq!(paged, expected());
}

#[tokio::test]
async fn a_belongs_to_target_and_its_nested_children_follow_the_registration() {
    let db = db().await;
    let ctx = setup(&db).await;
    let read = |order: BelongsToOf<ItemsRepo, OrdersRepo>,
                tags: ManyToManyOf<OrdersRepo, Links, Tags>| {
        let ctx = &ctx;
        async move {
            let rows = ctx
                .repo::<ItemsRepo>()
                .find()
                .contain(order.with(tags))
                .all()
                .await
                .unwrap();
            let mut out: Vec<(String, i64, Vec<String>)> = rows
                .iter()
                .map(|i| {
                    let o = i.related(order).unwrap().unwrap();
                    let codes = o.related(tags).unwrap().iter().map(|t| t.code.clone());
                    (i.name.clone(), o.id, codes.collect())
                })
                .collect();
            out.sort();
            out
        }
    };

    let registered = read(ItemsRepo::ORDER, OrdersRepo::TAGS).await;
    let bare = read(ItemsRepo::ORDER_BY_TAG, OrdersRepo::TAGS_BARE).await;

    let expected = vec![
        ("x".to_string(), 1, vec!["t2".to_string()]),
        ("y".to_string(), 2, vec!["t1".to_string()]),
    ];
    assert_eq!(registered, expected);
    assert_eq!(bare, expected);
}

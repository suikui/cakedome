//! A contained association takes its keys from the registered declaration, also when the caller
//! passes another declaration of the same name and type (whose keys are not part of the type).

use crate::common::Conventions;
use crate::common::PlainDome;
use cakedome::association::{BelongsToOf, HasManyOf, HasOneOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::registry::Registry;
use cakedome::repo::Loaded;
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, IntoActiveModel, Set};

use crate::common::registry;
use crate::entities::{master_tags, order_items, orders, setting_order_tags};
use crate::entity_macro::entity;
use crate::support::{
    context, create_table, db, insert_link, item_row, order_row, system_context, user,
};

const ALL: &[&str] = &[
    "entity.orders.*",
    "entity.order_items.*",
    "entity.master_tags.*",
    "entity.setting_order_tags.*",
];

type Tags = PlainDome<master_tags::Entity>;
type Links = PlainDome<setting_order_tags::Entity>;

struct ItemsDome;

impl ItemsDome {
    const ORDER: BelongsToOf<Self, OrdersDome> =
        BelongsToOf::new("order", order_items::Column::OrderId)
            .binding_key(orders::Column::CustomerId);
    /// Not registered: `ORDER` with another foreign key and bound to `id`.
    const ORDER_BY_TAG: BelongsToOf<Self, OrdersDome> =
        BelongsToOf::new("order", order_items::Column::TagId);
}

impl Dome for ItemsDome {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, order_items::Entity>) -> DomeConfig<'_, order_items::Entity> {
        e.conventions().association(Self::ORDER)
    }
}

/// Registered with `binding_key(customer_id)`: the children of an order are those whose order id
/// is the order's customer id. The `_BARE` declarations are not registered and bind to `id`.
struct OrdersDome;

impl OrdersDome {
    const ITEMS: HasManyOf<Self, ItemsDome> = HasManyOf::new("items", order_items::Column::OrderId)
        .binding_key(orders::Column::CustomerId);
    const ITEMS_BARE: HasManyOf<Self, ItemsDome> =
        HasManyOf::new("items", order_items::Column::OrderId);
    const ITEM: HasOneOf<Self, ItemsDome> =
        HasOneOf::new("item", order_items::Column::OrderId).binding_key(orders::Column::CustomerId);
    const ITEM_BARE: HasOneOf<Self, ItemsDome> =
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

impl Dome for OrdersDome {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::ITEMS)
            .association(Self::ITEM)
            .association(Self::TAGS)
    }
}

/// Orders 1 and 2 with crossed customer ids (2 and 1). Item "x" has order 1 and tag 2, "y" order
/// 2 and tag 1; tag "t1" is linked to order 1 and "t2" to order 2.
async fn setup(db: &DatabaseConnection) -> cakedome::Context {
    for (id, customer) in [(1, 2), (2, 1)] {
        orders::ActiveModel {
            id: Set(id),
            ..order_row(customer, &format!("o{id}"))
        }
        .insert(db)
        .await
        .unwrap();
    }
    for (name, order, tag) in [("x", 1, 2), ("y", 2, 1)] {
        order_items::ActiveModel {
            tag_id: Set(Some(tag)),
            ..item_row(order, name, 0)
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
        insert_link(db, id, id, 0).await;
    }
    let mut r: Registry = registry();
    r.add(Tags::new()).conventions();
    r.add(Links::new()).conventions();
    r.add(ItemsDome);
    r.add(OrdersDome);
    r.verify();
    context(db, user(ALL), r)
}

type Summary = (i64, Vec<String>, Option<String>, Vec<String>);

fn summary(
    rows: &[Loaded<orders::Model>],
    items: HasManyOf<OrdersDome, ItemsDome>,
    item: HasOneOf<OrdersDome, ItemsDome>,
    tags: ManyToManyOf<OrdersDome, Links, Tags>,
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
                .repo::<OrdersDome>()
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

    let registered = read(OrdersDome::ITEMS, OrdersDome::ITEM, OrdersDome::TAGS).await;
    let bare = read(
        OrdersDome::ITEMS_BARE,
        OrdersDome::ITEM_BARE,
        OrdersDome::TAGS_BARE,
    )
    .await;
    let mut chunks = ctx
        .repo::<OrdersDome>()
        .find()
        .contain(OrdersDome::ITEMS_BARE)
        .contain(OrdersDome::ITEM_BARE)
        .contain(OrdersDome::TAGS_BARE)
        .chunk_by_id(1)
        .unwrap();
    let mut paged = Vec::new();
    while let Some(page) = chunks.next_page().await.unwrap() {
        paged.extend(summary(
            &page,
            OrdersDome::ITEMS_BARE,
            OrdersDome::ITEM_BARE,
            OrdersDome::TAGS_BARE,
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
    let read = |order: BelongsToOf<ItemsDome, OrdersDome>,
                tags: ManyToManyOf<OrdersDome, Links, Tags>| {
        let ctx = &ctx;
        async move {
            let rows = ctx
                .repo::<ItemsDome>()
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

    let registered = read(ItemsDome::ORDER, OrdersDome::TAGS).await;
    let bare = read(ItemsDome::ORDER_BY_TAG, OrdersDome::TAGS_BARE).await;

    let expected = vec![
        ("x".to_string(), 2, vec!["t1".to_string()]),
        ("y".to_string(), 1, vec!["t2".to_string()]),
    ];
    assert_eq!(registered, expected);
    assert_eq!(bare, expected);
}

entity!(units, "units", {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
    pub code: i64,
    pub parent_code: i64,
});

type Units = PlainDome<units::Entity>;

/// The top unit has itself as the parent, so that it is gone when the others are deleted. Another unit
/// that had the same code before makes no difference.
#[tokio::test]
async fn delete_all_deletes_a_parent_that_is_its_own_child() {
    const UNITS: HasManyOf<Units, Units, i64> =
        HasManyOf::new("units", units::Column::ParentCode).binding_key(units::Column::Code);
    let db = db().await;
    create_table(&db, units::Entity).await;
    let mut r = registry();
    r.add(Units::new()).association(UNITS);
    r.verify();
    let ctx = system_context(&db, r);

    let unit = |id, code, parent_code| units::Model {
        id,
        code,
        parent_code,
    };
    for others in [vec![], vec![unit(4, 10, 99)]] {
        units::Entity::delete_many().exec(&*db).await.unwrap();
        let mut units = vec![unit(1, 10, 10), unit(2, 20, 10), unit(3, 30, 10)];
        units.extend(others.iter().cloned());
        let units = units.into_iter().map(IntoActiveModel::into_active_model);
        units::Entity::insert_many(units).exec(&*db).await.unwrap();

        let result = ctx.repo::<Units>().has_many(UNITS, 1).delete_all().await;

        result.unwrap();
        assert_eq!(units::Entity::find().all(&*db).await.unwrap(), others);
    }
}

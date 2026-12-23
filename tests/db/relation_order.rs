//! The order column of the child and join Domes: operations other than an explicit update of it
//! keep the positions, and do not number the rows from the order sent.

use crate::common::Conventions;
use crate::common::PlainDome;
use cakedome::Context;
use cakedome::association::{HasManyOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder,
};

use crate::common::registry;
use crate::entities::{master_tags, order_items, orders, setting_order_tags};
use crate::relation_edit::{insert_order, item, rename};
use crate::support::{context, db, insert_tag, past, user};

type Items = PlainDome<order_items::Entity>;
type Tags = PlainDome<master_tags::Entity>;

/// Orders: items (soft delete, `seq` order column) and tags through join rows with `seq`.
struct Orders;

impl Orders {
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, OrderTags, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }
}

struct OrderTags;

#[async_trait]
impl Dome for OrderTags {
    type Entity = setting_order_tags::Entity;

    crate::common::can_by_user!();

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut setting_order_tags::ActiveModel,
        mode: WriteMode,
        _before: Option<&setting_order_tags::Model>,
    ) -> Result<(), RepoError> {
        if mode == WriteMode::Add && matches!(am.seq, NotSet) {
            am.seq = Set(0);
        }
        Ok(())
    }
}

const ALL: &[&str] = &[
    "entity.orders.*",
    "entity.order_items.*",
    "entity.setting_order_tags.*",
    "entity.master_tags.*",
];

fn order_context(db: &DatabaseConnection, patterns: &[&str]) -> Context {
    let mut r = registry();
    r.add(Orders);
    r.add(Items::new()).conventions();
    r.add(OrderTags).conventions();
    r.add(Tags::new()).conventions();
    r.verify();
    context(db, user(patterns), r)
}

async fn insert_item(
    db: &DatabaseConnection,
    order_id: i64,
    name: &str,
    seq: i32,
    active: bool,
) -> order_items::Model {
    order_items::ActiveModel {
        order_id: Set(order_id),
        name: Set(name.to_string()),
        seq: Set(seq),
        is_active: Set(active),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

/// `(name, seq)` of the items of the order, by id.
async fn seqs_of(db: &DatabaseConnection, order_id: i64) -> Vec<(String, i32)> {
    order_items::Entity::find()
        .filter(order_items::Column::OrderId.eq(order_id))
        .order_by_asc(order_items::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|i| (i.name, i.seq))
        .collect()
}

async fn insert_pair(
    db: &DatabaseConnection,
    order_id: i64,
    tag_id: i64,
    seq: i32,
) -> setting_order_tags::Model {
    setting_order_tags::ActiveModel {
        order_id: Set(order_id),
        tag_id: Set(tag_id),
        seq: Set(seq),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

/// `(tag_id, seq)` of the join rows of the order, by id.
async fn pair_seqs(db: &DatabaseConnection, order_id: i64) -> Vec<(i64, i32)> {
    setting_order_tags::Entity::find()
        .filter(setting_order_tags::Column::OrderId.eq(order_id))
        .order_by_asc(setting_order_tags::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|p| (p.tag_id, p.seq))
        .collect()
}

fn named(rows: &[(&str, i32)]) -> Vec<(String, i32)> {
    rows.iter().map(|(n, s)| (n.to_string(), *s)).collect()
}

#[tokio::test]
async fn other_operations_keep_the_positions_and_do_not_number_from_the_order_sent() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", 1, true).await;
    let b = insert_item(&db, order.id, "b", 2, true).await;
    let c = insert_item(&db, order.id, "c", 3, true).await;
    let t1 = insert_tag(&db, "t1", true).await;
    let t2 = insert_tag(&db, "t2", true).await;
    let t3 = insert_tag(&db, "t3", true).await;
    let t4 = insert_tag(&db, "t4", true).await;
    insert_pair(&db, order.id, t1.id, 1).await;
    insert_pair(&db, order.id, t2.id, 2).await;
    insert_pair(&db, order.id, t3.id, 3).await;
    let ctx = order_context(&db, ALL);
    let items = ctx.repo::<Orders>().has_many(Orders::ITEMS, order.id);
    let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);

    let d = items
        .insert(order_items::ActiveModel {
            seq: Set(7),
            ..item("d")
        })
        .await
        .unwrap();
    items.update(a.id, rename("a2")).await.unwrap();
    for id in [d.id, c.id, b.id, a.id] {
        items.update(id, Default::default()).await.unwrap();
    }
    items.delete(b.id).await.unwrap();
    assert_eq!(
        seqs_of(&db, order.id).await,
        named(&[("a2", 1), ("b", 2), ("c", 3), ("d", 7)])
    );

    tags.sync(vec![t3.id, t4.id, t1.id]).await.unwrap();
    assert_eq!(
        pair_seqs(&db, order.id).await,
        [(t1.id, 1), (t3.id, 3), (t4.id, 0)]
    );
    tags.attach(vec![t2.id]).await.unwrap();
    tags.detach(vec![t1.id]).await.unwrap();
    assert_eq!(
        pair_seqs(&db, order.id).await,
        [(t3.id, 3), (t4.id, 0), (t2.id, 0)]
    );
}

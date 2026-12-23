//! What association operations need of the parent: `can(View)` and `row_access(View)`, without
//! its Edit, its save hooks or a touch; and releasing the children before the parent is deleted.

use crate::common::Conventions;
use crate::common::PlainDome;

use cakedome::Context;
use cakedome::association::{HasManyOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::policy::Action;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder,
};

use crate::common::registry;
use crate::entities::{master_tags, order_items, order_tag_links, orders};
use crate::support::{Log, context, db, insert_customer, insert_tag, past, user};

type Items = PlainDome<order_items::Entity>;
type OrderTags = PlainDome<order_tag_links::Entity>;
type Tags = PlainDome<master_tags::Entity>;

/// Leaves out orders titled "hidden" from View and refuses to delete one titled "locked". The
/// save and delete hooks are logged.
#[derive(Default)]
struct Orders {
    log: Log,
}

impl Orders {
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, OrderTags, Tags> = ManyToManyOf::new(
        "tags",
        order_tag_links::Column::OrderId,
        order_tag_links::Column::TagId,
    );
}

#[async_trait]
impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions()
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }

    async fn row_access(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::View => Condition::all().add(orders::Column::Title.ne("hidden")),
            _ => Condition::all(),
        })
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        _am: &mut orders::ActiveModel,
        _mode: WriteMode,
        _before: Option<&orders::Model>,
    ) -> Result<(), RepoError> {
        self.log.push("before_save");
        Ok(())
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        _model: &orders::Model,
        _mode: WriteMode,
        _before: Option<&orders::Model>,
    ) -> Result<(), RepoError> {
        self.log.push("after_save");
        Ok(())
    }

    async fn before_delete(&self, _ctx: &Context, model: &orders::Model) -> Result<(), RepoError> {
        self.log.push("before_delete");
        if model.title == "locked" {
            return Err(RepoError::Forbidden);
        }
        Ok(())
    }
}

fn orders_registry(log: &Log) -> cakedome::registry::Registry {
    let mut r = registry();
    r.add(Orders { log: log.clone() });
    r.add(Items::new()).conventions();
    r.add(OrderTags::new()).conventions();
    r.add(Tags::new()).conventions();
    r
}

const CHILDREN: &[&str] = &[
    "entity.order_items.*",
    "entity.order_tag_links.*",
    "entity.master_tags.*",
];

fn with_children(extra: &[&'static str]) -> Vec<&'static str> {
    CHILDREN.iter().chain(extra).copied().collect()
}

async fn insert_order(db: &DatabaseConnection, title: &str, active: bool) -> orders::Model {
    let customer = insert_customer(db, "顧客", true).await;
    orders::ActiveModel {
        customer_id: Set(customer.id),
        title: Set(title.to_string()),
        is_active: Set(active),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn insert_item(db: &DatabaseConnection, order_id: i64, name: &str) -> order_items::Model {
    order_items::ActiveModel {
        order_id: Set(order_id),
        name: Set(name.to_string()),
        seq: Set(0),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn insert_pair(db: &DatabaseConnection, order_id: i64, tag_id: i64) {
    order_tag_links::ActiveModel {
        order_id: Set(order_id),
        tag_id: Set(tag_id),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
}

async fn raw_order(db: &DatabaseConnection, id: i64) -> orders::Model {
    orders::Entity::find_by_id(id)
        .one(db)
        .await
        .unwrap()
        .unwrap()
}

/// The names of the order's active items, in id order.
async fn item_names(db: &DatabaseConnection, order_id: i64) -> Vec<String> {
    order_items::Entity::find()
        .filter(order_items::Column::OrderId.eq(order_id))
        .filter(order_items::Column::IsActive.eq(true))
        .order_by_asc(order_items::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.name)
        .collect()
}

async fn tag_ids(db: &DatabaseConnection, order_id: i64) -> Vec<i64> {
    order_tag_links::Entity::find()
        .filter(order_tag_links::Column::OrderId.eq(order_id))
        .order_by_asc(order_tag_links::Column::TagId)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|pair| pair.tag_id)
        .collect()
}

fn new_item(name: &str) -> order_items::ActiveModel {
    order_items::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    }
}

#[tokio::test]
async fn children_are_written_with_only_the_parents_view() {
    let db = db().await;
    let order = insert_order(&db, "注文", true).await;
    let kept = insert_item(&db, order.id, "残す").await;
    let removed = insert_item(&db, order.id, "消す").await;
    let log = Log::default();
    let ctx = context(
        &db,
        user(&with_children(&["entity.orders.view"])),
        orders_registry(&log),
    );
    let items = ctx.repo::<Orders>().has_many(Orders::ITEMS, order.id);

    items.insert(new_item("足す")).await.unwrap();
    items.update(kept.id, new_item("直す")).await.unwrap();
    items.delete(removed.id).await.unwrap();

    assert_eq!(item_names(&db, order.id).await, ["直す", "足す"]);
    assert_eq!(raw_order(&db, order.id).await, order);
    assert!(log.take().is_empty());
}

#[tokio::test]
async fn pairs_are_written_with_only_the_parents_view() {
    let db = db().await;
    let order = insert_order(&db, "注文", true).await;
    let a = insert_tag(&db, "rp_a", true).await;
    let b = insert_tag(&db, "rp_b", true).await;
    let log = Log::default();
    let ctx = context(
        &db,
        user(&with_children(&["entity.orders.view"])),
        orders_registry(&log),
    );
    let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);

    tags.attach(vec![a.id]).await.unwrap();
    tags.sync(vec![b.id]).await.unwrap();

    assert_eq!(tag_ids(&db, order.id).await, [b.id]);
    assert_eq!(raw_order(&db, order.id).await, order);
    assert!(log.take().is_empty());
}

#[tokio::test]
async fn the_parent_must_be_viewable() {
    let db = db().await;
    let shown = insert_order(&db, "注文", true).await;
    let hidden = insert_order(&db, "hidden", true).await;
    let deleted = insert_order(&db, "注文", false).await;
    let log = Log::default();
    let without_view = context(&db, user(CHILDREN), orders_registry(&log));
    let viewer = context(
        &db,
        user(&with_children(&["entity.orders.view"])),
        orders_registry(&log),
    );

    let res = without_view
        .repo::<Orders>()
        .has_many(Orders::ITEMS, shown.id)
        .insert(new_item("x"))
        .await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    for parent in [hidden.id, deleted.id] {
        let res = viewer
            .repo::<Orders>()
            .has_many(Orders::ITEMS, parent)
            .insert(new_item("x"))
            .await;
        assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
        assert!(item_names(&db, parent).await.is_empty());
    }
    assert!(item_names(&db, shown.id).await.is_empty());
}

#[tokio::test]
async fn a_child_of_another_parent_is_not_found() {
    let db = db().await;
    let mine = insert_order(&db, "注文", true).await;
    let other = insert_order(&db, "別の注文", true).await;
    let item = insert_item(&db, other.id, "明細").await;
    let ctx = context(
        &db,
        user(&with_children(&["entity.orders.view"])),
        orders_registry(&Log::default()),
    );
    let items = ctx.repo::<Orders>().has_many(Orders::ITEMS, mine.id);

    let res = items.update(item.id, new_item("直す")).await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    let res = items.delete(item.id).await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    assert_eq!(item_names(&db, other.id).await, ["明細"]);
}

#[tokio::test]
async fn detach_all_removes_every_pair_of_the_parent() {
    let db = db().await;
    let order = insert_order(&db, "注文", true).await;
    let other = insert_order(&db, "別の注文", true).await;
    let shown = insert_tag(&db, "rp_shown", true).await;
    let gone = insert_tag(&db, "rp_gone", true).await;
    insert_pair(&db, order.id, shown.id).await;
    insert_pair(&db, order.id, gone.id).await;
    insert_pair(&db, other.id, shown.id).await;
    master_tags::Entity::delete_by_id(gone.id)
        .exec(&*db)
        .await
        .unwrap();
    let ctx = context(
        &db,
        user(&with_children(&["entity.orders.view"])),
        orders_registry(&Log::default()),
    );

    ctx.repo::<Orders>()
        .belongs_to_many(Orders::TAGS, order.id)
        .detach_all()
        .await
        .unwrap();

    assert!(tag_ids(&db, order.id).await.is_empty());
    assert_eq!(tag_ids(&db, other.id).await, [shown.id]);
}

#[tokio::test]
async fn a_refused_parent_delete_rolls_back_the_released_children() {
    let db = db().await;
    let order = insert_order(&db, "locked", true).await;
    insert_item(&db, order.id, "明細").await;
    let tag = insert_tag(&db, "rp_tag", true).await;
    insert_pair(&db, order.id, tag.id).await;
    let log = Log::default();
    let ctx = context(
        &db,
        user(&with_children(&["entity.orders.*"])),
        orders_registry(&log),
    );

    let res: Result<(), RepoError> = async {
        let tx = ctx.begin().await?;
        let orders = tx.repo::<Orders>();
        orders
            .has_many(Orders::ITEMS, order.id)
            .delete_all()
            .await?;
        orders
            .belongs_to_many(Orders::TAGS, order.id)
            .detach_all()
            .await?;
        orders.delete(order.id).await?;
        tx.commit().await?;
        Ok(())
    }
    .await;

    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert_eq!(log.take(), ["before_delete"]);
    assert_eq!(item_names(&db, order.id).await, ["明細"]);
    assert_eq!(tag_ids(&db, order.id).await, [tag.id]);
    assert_eq!(raw_order(&db, order.id).await, order);
}

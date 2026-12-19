//! What `before_save` cannot change: the managed columns, and the keys an association operation
//! set on a child or a join row. Each is a `ManagedColumn`, and nothing is written.

use crate::common::Conventions;

use cakedome::Context;
use cakedome::association::{HasManyOf, ManyToManyOf};
use cakedome::dome::{DefaultDome, Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder,
};

use crate::common::registry;
use crate::entities::{customers, master_tags, order_items, order_tag_links, orders};
use crate::support::{context, db, identity, insert_customer, insert_tag, past};

const ALL: &[&str] = &["entity.*"];

type Tags = DefaultDome<master_tags::Entity>;

/// Moves every item it saves to the order `to`.
struct MovingItems {
    to: i64,
}

#[async_trait]
impl Dome for MovingItems {
    type Entity = order_items::Entity;

    fn initialize(t: DomeConfig<'_, order_items::Entity>) -> DomeConfig<'_, order_items::Entity> {
        t.conventions()
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut order_items::ActiveModel,
        _mode: WriteMode,
        _before: Option<&order_items::Model>,
    ) -> Result<(), RepoError> {
        am.order_id = Set(self.to);
        Ok(())
    }
}

/// Moves every pair it saves to the order `order` or the tag `tag`.
struct MovingPairs {
    order: Option<i64>,
    tag: Option<i64>,
}

#[async_trait]
impl Dome for MovingPairs {
    type Entity = order_tag_links::Entity;

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut order_tag_links::ActiveModel,
        _mode: WriteMode,
        _before: Option<&order_tag_links::Model>,
    ) -> Result<(), RepoError> {
        if let Some(order) = self.order {
            am.order_id = Set(order);
        }
        if let Some(tag) = self.tag {
            am.tag_id = Set(tag);
        }
        Ok(())
    }
}

struct Orders;

impl Orders {
    const ITEMS: HasManyOf<Self, MovingItems> =
        HasManyOf::new("items", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, MovingPairs, Tags> = ManyToManyOf::new(
        "tags",
        order_tag_links::Column::OrderId,
        order_tag_links::Column::TagId,
    );
}

#[async_trait]
impl Dome for Orders {
    type Entity = orders::Entity;

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions()
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }
}

fn moving(items_to: i64, pairs: MovingPairs) -> Registry {
    let mut r = registry();
    r.add(Orders);
    r.add(MovingItems { to: items_to });
    r.add(pairs);
    r.add(Tags::new()).conventions();
    r
}

async fn insert_order(db: &DatabaseConnection, title: &str) -> orders::Model {
    let customer = insert_customer(db, "顧客", true).await;
    orders::ActiveModel {
        customer_id: Set(customer.id),
        title: Set(title.to_string()),
        is_active: Set(true),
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

async fn item_names(db: &DatabaseConnection, order_id: i64) -> Vec<String> {
    order_items::Entity::find()
        .filter(order_items::Column::OrderId.eq(order_id))
        .order_by_asc(order_items::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.name)
        .collect()
}

async fn pair_count(db: &DatabaseConnection) -> usize {
    order_tag_links::Entity::find().all(db).await.unwrap().len()
}

fn named_item(name: &str) -> order_items::ActiveModel {
    order_items::ActiveModel {
        name: Set(name.to_string()),
        seq: Set(1),
        ..Default::default()
    }
}

fn assert_managed<T: std::fmt::Debug>(res: Result<T, RepoError>, column: &str) {
    assert!(
        matches!(&res, Err(RepoError::ManagedColumn(c)) if c == column),
        "expected ManagedColumn({column}), got {res:?}"
    );
}

#[tokio::test]
async fn a_hook_cannot_move_a_new_child_to_another_parent() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let other = insert_order(&db, "別の注文").await;
    let ctx = context(
        &db,
        identity(ALL),
        moving(
            other.id,
            MovingPairs {
                order: None,
                tag: None,
            },
        ),
    );

    let res = ctx
        .repo::<Orders>()
        .has_many(Orders::ITEMS, order.id)
        .insert(named_item("鉛筆"))
        .await;

    assert_managed(res, "order_id");
    assert!(item_names(&db, order.id).await.is_empty());
    assert!(item_names(&db, other.id).await.is_empty());
}

#[tokio::test]
async fn a_hook_cannot_move_an_existing_child_to_another_parent() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let other = insert_order(&db, "別の注文").await;
    let item = insert_item(&db, order.id, "鉛筆").await;
    let ctx = context(
        &db,
        identity(ALL),
        moving(
            other.id,
            MovingPairs {
                order: None,
                tag: None,
            },
        ),
    );

    let changes = order_items::ActiveModel {
        name: Set("ペン".to_string()),
        ..Default::default()
    };
    let res = ctx
        .repo::<Orders>()
        .has_many(Orders::ITEMS, order.id)
        .update(item.id, changes)
        .await;

    assert_managed(res, "order_id");
    assert_eq!(item_names(&db, order.id).await, ["鉛筆"]);
    assert!(item_names(&db, other.id).await.is_empty());
}

#[tokio::test]
async fn a_hook_cannot_point_a_new_pair_at_another_target() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let tag = insert_tag(&db, "a", true).await;
    let other_tag = insert_tag(&db, "b", true).await;
    let ctx = context(
        &db,
        identity(ALL),
        moving(
            order.id,
            MovingPairs {
                order: None,
                tag: Some(other_tag.id),
            },
        ),
    );

    let res = ctx
        .repo::<Orders>()
        .belongs_to_many(Orders::TAGS, order.id)
        .attach(vec![tag.id])
        .await;

    assert_managed(res, "tag_id");
    assert_eq!(pair_count(&db).await, 0);
}

#[tokio::test]
async fn a_hook_cannot_move_a_new_pair_to_another_parent() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let other = insert_order(&db, "別の注文").await;
    let tag = insert_tag(&db, "a", true).await;
    let ctx = context(
        &db,
        identity(ALL),
        moving(
            order.id,
            MovingPairs {
                order: Some(other.id),
                tag: None,
            },
        ),
    );

    let res = ctx
        .repo::<Orders>()
        .belongs_to_many(Orders::TAGS, order.id)
        .sync(vec![tag.id])
        .await;

    assert_managed(res, "order_id");
    assert_eq!(pair_count(&db).await, 0);
}

/// Takes the tag off every item it saves.
struct UntaggingItems;

#[async_trait]
impl Dome for UntaggingItems {
    type Entity = order_items::Entity;

    fn initialize(t: DomeConfig<'_, order_items::Entity>) -> DomeConfig<'_, order_items::Entity> {
        t.conventions()
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut order_items::ActiveModel,
        _mode: WriteMode,
        _before: Option<&order_items::Model>,
    ) -> Result<(), RepoError> {
        am.tag_id = NotSet;
        Ok(())
    }
}

struct TaggedTags;

impl TaggedTags {
    const ITEMS: HasManyOf<Self, UntaggingItems> =
        HasManyOf::new("items", order_items::Column::TagId);
}

#[async_trait]
impl Dome for TaggedTags {
    type Entity = master_tags::Entity;

    fn initialize(t: DomeConfig<'_, master_tags::Entity>) -> DomeConfig<'_, master_tags::Entity> {
        t.conventions().association(Self::ITEMS)
    }
}

#[tokio::test]
async fn a_hook_cannot_take_a_new_child_away_from_its_parent() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let tag = insert_tag(&db, "a", true).await;
    let mut r = registry();
    r.add(TaggedTags);
    r.add(UntaggingItems);
    let ctx = context(&db, identity(ALL), r);

    let item = order_items::ActiveModel {
        order_id: Set(order.id),
        ..named_item("鉛筆")
    };
    let res = ctx
        .repo::<TaggedTags>()
        .has_many(TaggedTags::ITEMS, tag.id)
        .insert(item)
        .await;

    assert_managed(res, "tag_id");
    assert!(item_names(&db, order.id).await.is_empty());
}

/// Writes one managed column from `before_save`.
struct Stamping {
    column: &'static str,
}

#[async_trait]
impl Dome for Stamping {
    type Entity = customers::Entity;

    fn initialize(t: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        t.conventions()
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut customers::ActiveModel,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        match self.column {
            "created" => am.created = Set(past()),
            "modified" => am.modified = Set(past()),
            "is_active" => am.is_active = Set(false),
            other => panic!("not a managed column: {other}"),
        }
        Ok(())
    }
}

#[tokio::test]
async fn a_hook_cannot_write_a_managed_column() {
    for column in ["created", "modified", "is_active"] {
        let db = db().await;
        let customer = insert_customer(&db, "顧客", true).await;
        let mut r = registry();
        r.add(Stamping { column });
        let ctx = context(&db, identity(ALL), r);
        let repo = ctx.repo::<Stamping>();

        let added = repo
            .insert(customers::ActiveModel {
                name: Set("新規".to_string()),
                ..Default::default()
            })
            .await;
        assert_managed(added, column);

        let updated = repo
            .update(
                customer.id,
                customers::ActiveModel {
                    name: Set("改名".to_string()),
                    ..Default::default()
                },
            )
            .await;
        assert_managed(updated, column);

        let rows = customers::Entity::find().all(&*db).await.unwrap();
        assert_eq!(rows.len(), 1, "{column}");
        assert_eq!(rows[0], customer, "{column}");
    }
}

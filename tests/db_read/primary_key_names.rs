//! Associations join on the primary key of each Entity, whatever its column name, without a
//! `binding_key`.

use crate::common::PlainDome;
use cakedome::association::{BelongsToOf, HasManyOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::Set;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder,
};

use crate::common::registry;
use crate::support::{context, create_table, db, user};

const ALL: &[&str] = &["entity.*"];

mod numbered_orders {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "numbered_orders")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub order_no: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub title: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod numbered_items {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "numbered_items")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub order_no: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod numbered_tags {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "numbered_tags")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub tag_no: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod numbered_order_tags {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "numbered_order_tags")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub order_no: i64,
        pub tag_no: i64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

type Tags = PlainDome<numbered_tags::Entity>;
type OrderTags = PlainDome<numbered_order_tags::Entity>;

struct Orders;

impl Orders {
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", numbered_items::Column::OrderNo);
    const TAGS: ManyToManyOf<Self, OrderTags, Tags> = ManyToManyOf::new(
        "tags",
        numbered_order_tags::Column::OrderNo,
        numbered_order_tags::Column::TagNo,
    );
}

impl Dome for Orders {
    type Entity = numbered_orders::Entity;

    crate::common::can_by_user!();

    fn initialize(
        t: DomeConfig<'_, numbered_orders::Entity>,
    ) -> DomeConfig<'_, numbered_orders::Entity> {
        t.association(Self::ITEMS).association(Self::TAGS)
    }
}

struct Items;

impl Items {
    const ORDER: BelongsToOf<Self, Orders> =
        BelongsToOf::new("order", numbered_items::Column::OrderNo);
}

impl Dome for Items {
    type Entity = numbered_items::Entity;

    crate::common::can_by_user!();

    fn initialize(
        t: DomeConfig<'_, numbered_items::Entity>,
    ) -> DomeConfig<'_, numbered_items::Entity> {
        t.association(Self::ORDER)
    }
}

async fn setup(db: &DatabaseConnection) -> cakedome::Context {
    create_table(db, numbered_orders::Entity).await;
    create_table(db, numbered_items::Entity).await;
    create_table(db, numbered_tags::Entity).await;
    create_table(db, numbered_order_tags::Entity).await;
    for (order_no, title) in [(42, "注文42"), (43, "注文43")] {
        numbered_orders::ActiveModel {
            order_no: Set(order_no),
            title: Set(title.to_string()),
        }
        .insert(db)
        .await
        .unwrap();
    }
    for (tag_no, name) in [(7, "タグ7"), (8, "タグ8")] {
        numbered_tags::ActiveModel {
            tag_no: Set(tag_no),
            name: Set(name.to_string()),
        }
        .insert(db)
        .await
        .unwrap();
    }
    let mut r = registry();
    r.add(Orders);
    r.add(Items);
    r.add(Tags::new());
    r.add(OrderTags::new());
    r.verify();
    context(db, user(ALL), r)
}

fn named(name: &str) -> numbered_items::ActiveModel {
    numbered_items::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    }
}

async fn pairs(db: &DatabaseConnection) -> Vec<(i64, i64)> {
    numbered_order_tags::Entity::find()
        .order_by_asc(numbered_order_tags::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|pair| (pair.order_no, pair.tag_no))
        .collect()
}

#[tokio::test]
async fn has_many_and_belongs_to_join_on_a_primary_key_not_named_id() {
    let db = db().await;
    let ctx = setup(&db).await;
    let orders = ctx.repo::<Orders>();

    let item = orders
        .has_many(Orders::ITEMS, 42)
        .insert(named("鉛筆"))
        .await
        .unwrap();
    assert_eq!(item.order_no, 42);

    let read = orders
        .find()
        .filter(numbered_orders::Column::OrderNo.eq(42))
        .contain(Orders::ITEMS)
        .all()
        .await
        .unwrap();
    let names: Vec<&str> = read[0]
        .related(Orders::ITEMS)
        .unwrap()
        .iter()
        .map(|i| i.name.as_str())
        .collect();
    assert_eq!(names, ["鉛筆"]);

    let items = ctx
        .repo::<Items>()
        .find()
        .contain(Items::ORDER)
        .all()
        .await
        .unwrap();
    assert_eq!(
        items[0].related(Items::ORDER).unwrap().unwrap().title,
        "注文42"
    );

    let other = orders.has_many(Orders::ITEMS, 43);
    let updated = other.update(item.id, named("ペン")).await;
    let deleted = other.delete(item.id).await;
    assert!(matches!(updated, Err(RepoError::NotFound)), "{updated:?}");
    assert!(matches!(deleted, Err(RepoError::NotFound)), "{deleted:?}");
    let stored = numbered_items::Entity::find()
        .filter(numbered_items::Column::OrderNo.eq(42))
        .all(&*db)
        .await
        .unwrap();
    assert_eq!(stored, [item]);
}

#[tokio::test]
async fn many_to_many_joins_on_primary_keys_not_named_id() {
    let db = db().await;
    let ctx = setup(&db).await;
    let orders = ctx.repo::<Orders>();
    let tags = orders.belongs_to_many(Orders::TAGS, 42);

    tags.attach(vec![7, 8]).await.unwrap();
    assert_eq!(pairs(&db).await, [(42, 7), (42, 8)]);

    let read = orders
        .find()
        .filter(numbered_orders::Column::OrderNo.eq(42))
        .contain(Orders::TAGS)
        .all()
        .await
        .unwrap();
    let mut linked: Vec<i64> = read[0]
        .related(Orders::TAGS)
        .unwrap()
        .iter()
        .map(|t| t.tag_no)
        .collect();
    linked.sort();
    assert_eq!(linked, [7, 8]);

    tags.detach(vec![7]).await.unwrap();
    assert_eq!(pairs(&db).await, [(42, 8)]);
}

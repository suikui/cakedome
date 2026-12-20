//! `order_column` takes a column of any type the DB can sort: association reads order by it, then
//! by the primary key. It is an input field of the association schemas like any other column.

use crate::common::Conventions;

use chrono::NaiveDate;

use cakedome::Context;
use cakedome::association::{HasManyOf, ManyToManyOf};
use cakedome::dome::{DefaultDome, Dome, DomeConfig};
use cakedome::policy::ColumnAccess;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection};
use serde_json::{Value, json};

use crate::common::registry;
use crate::entities::{master_tags, orders, setting_order_tags};
use crate::relation_edit::insert_order;
use crate::support::{context, create_table, db, identity};

const ALL: &[&str] = &["entity.*"];

mod deliveries {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "deliveries")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub order_id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        pub position: i64,
        pub delivery_date: Date,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// Declares the Dome `$child` of deliveries ordered by `$column`, and the Dome `$parent` of
/// orders with its hasMany `deliveries`.
macro_rules! ordered_by {
    ($parent:ident, $child:ident, $column:expr) => {
        struct $child;

        impl Dome for $child {
            type Entity = deliveries::Entity;

            fn initialize(
                t: DomeConfig<'_, deliveries::Entity>,
            ) -> DomeConfig<'_, deliveries::Entity> {
                t.order_column($column)
            }
        }

        struct $parent;

        impl $parent {
            const DELIVERIES: HasManyOf<Self, $child> =
                HasManyOf::new("deliveries", deliveries::Column::OrderId);
        }

        impl Dome for $parent {
            type Entity = orders::Entity;

            fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
                t.conventions().association(Self::DELIVERIES)
            }
        }
    };
}

ordered_by!(
    ByPosition,
    DeliveriesByPosition,
    deliveries::Column::Position
);
ordered_by!(ByName, DeliveriesByName, deliveries::Column::Name);
ordered_by!(ByDate, DeliveriesByDate, deliveries::Column::DeliveryDate);

fn date(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 3, day).unwrap()
}

/// Four deliveries of one order; the first and the third are equal in every ordered column.
async fn insert_deliveries(db: &DatabaseConnection) -> (i64, Vec<i64>) {
    create_table(db, deliveries::Entity).await;
    let order = insert_order(db, "注文").await;
    let mut ids = Vec::new();
    for (name, position, day) in [("b", 2, 2), ("a", 1, 3), ("b", 2, 2), ("c", 0, 1)] {
        let row = deliveries::ActiveModel {
            order_id: Set(order.id),
            name: Set(name.to_string()),
            position: Set(position),
            delivery_date: Set(date(day)),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
        ids.push(row.id);
    }
    (order.id, ids)
}

#[tokio::test]
async fn an_order_column_of_any_sortable_type_orders_the_association_then_the_key() {
    let db = db().await;
    let (order, ids) = insert_deliveries(&db).await;
    let [r1, r2, r3, r4] = ids[..] else {
        unreachable!()
    };

    let mut r = registry();
    r.add(ByPosition);
    r.add(DeliveriesByPosition);
    r.verify();
    let ctx = context(&db, identity(ALL), r);
    let rows = ctx
        .repo::<ByPosition>()
        .find()
        .filter(orders::Column::Id.eq(order))
        .contain(ByPosition::DELIVERIES)
        .all()
        .await
        .unwrap();
    let by_position: Vec<i64> = rows[0]
        .related(ByPosition::DELIVERIES)
        .unwrap()
        .iter()
        .map(|d| d.id)
        .collect();

    let mut r = registry();
    r.add(ByName);
    r.add(DeliveriesByName);
    r.verify();
    let ctx = context(&db, identity(ALL), r);
    let rows = ctx
        .repo::<ByName>()
        .find()
        .filter(orders::Column::Id.eq(order))
        .contain(ByName::DELIVERIES)
        .all()
        .await
        .unwrap();
    let by_name: Vec<i64> = rows[0]
        .related(ByName::DELIVERIES)
        .unwrap()
        .iter()
        .map(|d| d.id)
        .collect();

    let mut r = registry();
    r.add(ByDate);
    r.add(DeliveriesByDate);
    r.verify();
    let ctx = context(&db, identity(ALL), r);
    let rows = ctx
        .repo::<ByDate>()
        .find()
        .filter(orders::Column::Id.eq(order))
        .contain(ByDate::DELIVERIES)
        .all()
        .await
        .unwrap();
    let by_date: Vec<i64> = rows[0]
        .related(ByDate::DELIVERIES)
        .unwrap()
        .iter()
        .map(|d| d.id)
        .collect();

    assert_eq!(by_position, [r4, r2, r1, r3]);
    assert_eq!(by_name, [r2, r1, r3, r4]);
    assert_eq!(by_date, [r4, r1, r3, r2]);
}

#[tokio::test]
async fn the_order_column_is_an_input_field_of_the_has_many_schema() {
    let db = db().await;
    create_table(&db, deliveries::Entity).await;
    let mut r = registry();
    r.add(ByDate);
    r.add(DeliveriesByDate);
    r.verify();
    let ctx = context(&db, identity(ALL), r);

    let schema = ctx
        .repo::<ByDate>()
        .schema()
        .contain(ByDate::DELIVERIES)
        .build()
        .await
        .unwrap();

    let relation = &serde_json::to_value(&schema).unwrap()["relations"][0];
    assert_eq!(relation["orderBy"], "delivery_date");
    let fields = &relation["schema"]["fields"];
    let names: Vec<&str> = fields
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["id", "name", "position", "delivery_date"]);
    assert_eq!(
        fields[3],
        json!({"name": "delivery_date", "type": "date", "label": "delivery_date",
               "required": true, "nullable": false, "readOnly": false})
    );
}

type Tags = DefaultDome<master_tags::Entity>;

/// Join rows whose order column `seq` is read-only, or hidden with `hide`.
struct Links {
    hide: bool,
}

#[async_trait]
impl Dome for Links {
    type Entity = setting_order_tags::Entity;

    fn initialize(
        t: DomeConfig<'_, setting_order_tags::Entity>,
    ) -> DomeConfig<'_, setting_order_tags::Entity> {
        t.conventions()
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<setting_order_tags::Entity>, RepoError> {
        let seq = setting_order_tags::Column::Seq;
        Ok(if self.hide {
            ColumnAccess::all().hide(seq)
        } else {
            ColumnAccess::all().read_only(seq)
        })
    }
}

struct TaggedOrders;

impl TaggedOrders {
    const TAGS: ManyToManyOf<Self, Links, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

impl Dome for TaggedOrders {
    type Entity = orders::Entity;

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions().association(Self::TAGS)
    }
}

async fn join_fields(db: &DatabaseConnection, hide: bool) -> Value {
    let mut r = registry();
    r.add(TaggedOrders);
    r.add(Links { hide });
    r.add(Tags::new()).conventions();
    r.verify();
    let ctx = context(db, identity(ALL), r);
    let schema = ctx
        .repo::<TaggedOrders>()
        .schema()
        .contain(TaggedOrders::TAGS)
        .build()
        .await
        .unwrap();
    serde_json::to_value(&schema).unwrap()["relations"][0]["joinSchema"]["fields"].clone()
}

#[tokio::test]
async fn the_join_schema_follows_the_column_access_of_the_order_column() {
    let db = db().await;

    let read_only = join_fields(&db, false).await;
    let hidden = join_fields(&db, true).await;

    assert_eq!(
        read_only,
        json!([
            {"name": "id", "type": "big_integer", "label": "id",
             "required": false, "nullable": false, "readOnly": true},
            {"name": "seq", "type": "integer", "label": "seq",
             "required": false, "nullable": false, "readOnly": true},
            {"name": "note", "type": "string", "label": "note",
             "required": false, "nullable": true, "readOnly": false, "maxLength": 50},
        ])
    );
    let names: Vec<&str> = hidden
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["id", "note"]);
}

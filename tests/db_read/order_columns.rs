//! `order_column` takes a column of any type the DB can sort: association reads order by it, then
//! by the primary key. It is an input field of the association schemas like any other column.

use crate::common::Conventions;

use chrono::NaiveDate;

use cakedome::association::HasManyOf;
use cakedome::dome::{Dome, DomeConfig};
use sea_orm::ActiveValue::Set;
use sea_orm::{ActiveModelTrait, ColumnTrait, ColumnType, DatabaseConnection};

use crate::common::registry;
use crate::entities::orders;
use crate::schema_view::{Field, field};
use crate::support::{context, create_table, db, insert_order_of_new_customer, user};

const ALL: &[&str] = &["entity.*"];

mod deliveries {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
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

            crate::common::can_by_user!();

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

            crate::common::can_by_user!();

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
    let order = insert_order_of_new_customer(db, "注文").await;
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
    let ctx = context(&db, user(ALL), r);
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
    let ctx = context(&db, user(ALL), r);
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
    let ctx = context(&db, user(ALL), r);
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
async fn the_order_column_is_an_input_field() {
    let db = db().await;
    create_table(&db, deliveries::Entity).await;
    let mut r = registry();
    r.add(ByDate);
    r.add(DeliveriesByDate);
    r.verify();
    let ctx = context(&db, user(ALL), r);

    let schema = ctx.repo::<DeliveriesByDate>().schema().await.unwrap();

    assert_eq!(
        field(&schema.fields, "delivery_date"),
        Field::new("delivery_date", ColumnType::Date)
    );
}

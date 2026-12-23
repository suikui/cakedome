//! The order a hasMany's children are read in, and what `Association::read_order` says about it:
//! the columns the association orders by, empty for the default order of the target.

use crate::common::Conventions;
use crate::common::PlainDome;
use cakedome::Context;
use cakedome::association::{Association, FinderFuture, HasManyOf, LoadQuery, SortOrder};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::repo::Containable;
use sea_orm::ActiveValue::Set;
use sea_orm::{ActiveModelTrait, ColumnTrait};

use crate::common::registry;
use crate::entities::{order_items, orders};
use crate::support::{context, db, insert_customer, past, user};

type Items = PlainDome<order_items::Entity>;

macro_rules! orders_with_items_sorted_by {
    ($name:ident, $sort:expr $(, finder: $finder:expr)?) => {
        struct $name;

        impl $name {
            const ITEMS: HasManyOf<Self, Items> =
                HasManyOf::new("items", order_items::Column::OrderId)
                    .sort($sort)
                    $(.finder($finder))?;
        }

        impl Dome for $name {
            type Entity = orders::Entity;

            crate::common::can_by_user!();

            fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
                e.conventions().association(Self::ITEMS)
            }
        }
    };
}

orders_with_items_sorted_by!(Unsorted, &[]);
orders_with_items_sorted_by!(BySeq, &[(order_items::Column::Seq, SortOrder::Asc)]);
orders_with_items_sorted_by!(BySeqDesc, &[(order_items::Column::Seq, SortOrder::Desc)]);
orders_with_items_sorted_by!(ByName, &[(order_items::Column::Name, SortOrder::Asc)]);
orders_with_items_sorted_by!(ByNameFinder, &[], finder: by_name);
orders_with_items_sorted_by!(FilteringFinder, &[], finder: without_blocked);

fn by_name(_ctx: &Context, q: LoadQuery<Items>) -> FinderFuture<'_, Items> {
    Box::pin(async move { Ok(q.order_by_asc(order_items::Column::Name)) })
}

fn without_blocked(_ctx: &Context, q: LoadQuery<Items>) -> FinderFuture<'_, Items> {
    Box::pin(async move { Ok(q.filter(order_items::Column::Name.ne("blocked"))) })
}

/// Stores an order with items Z (seq 1) and A (seq 2), reads them back with `items`, and checks
/// the first column of `read_order`.
async fn check<D: Dome<Entity = orders::Entity>, A: Containable<D> + Association>(
    dome: D,
    items: A,
    order_by: Option<&str>,
    names_read: [&str; 2],
) {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let mut r = registry();
    r.add(dome);
    r.add(Items::new()).conventions();
    r.verify();
    let ctx = context(&db, user(&["*"]), r);
    let handle = ctx.repo::<D>();
    let saved = orders::ActiveModel {
        customer_id: Set(customer.id),
        title: Set("注文".to_string()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(&*db)
    .await
    .unwrap();
    for (seq, name) in [(1, "Z"), (2, "A")] {
        order_items::ActiveModel {
            order_id: Set(saved.id),
            name: Set(name.to_string()),
            seq: Set(seq),
            is_active: Set(true),
            created: Set(past()),
            modified: Set(past()),
            ..Default::default()
        }
        .insert(&*db)
        .await
        .unwrap();
    }

    let rows = handle
        .find()
        .filter(orders::Column::Id.eq(saved.id))
        .contain(items.clone())
        .all()
        .await
        .unwrap();
    let json = handle.to_json(&rows).await.unwrap();
    let read: Vec<&str> = json[0]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap())
        .collect();
    assert_eq!(read, names_read);

    let order = items.read_order(&ctx).await.unwrap();
    assert_eq!(order.first().map(|(column, _)| *column), order_by);
}

#[tokio::test]
async fn without_a_sort_children_are_read_by_the_order_column() {
    check(Unsorted, Unsorted::ITEMS, None, ["Z", "A"]).await;
}

#[tokio::test]
async fn a_sort_by_the_order_column_ascending_reads_by_it() {
    check(BySeq, BySeq::ITEMS, Some("seq"), ["Z", "A"]).await;
}

#[tokio::test]
async fn a_descending_sort_by_the_order_column_reads_in_reverse() {
    check(BySeqDesc, BySeqDesc::ITEMS, Some("seq"), ["A", "Z"]).await;
}

#[tokio::test]
async fn a_sort_by_another_column_names_that_column() {
    check(ByName, ByName::ITEMS, Some("name"), ["A", "Z"]).await;
}

#[tokio::test]
async fn an_order_set_by_the_finder_comes_first() {
    check(ByNameFinder, ByNameFinder::ITEMS, Some("name"), ["A", "Z"]).await;
}

#[tokio::test]
async fn a_finder_that_only_filters_keeps_the_saved_order() {
    check(FilteringFinder, FilteringFinder::ITEMS, None, ["Z", "A"]).await;
}

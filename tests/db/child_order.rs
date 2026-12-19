//! The order a hasMany's children are read in, and what the schema says about it: `orderBy` is the
//! first column children are read by.

use crate::common::Conventions;
use cakedome::Context;
use cakedome::association::{Association, FinderFuture, HasManyOf, LoadQuery, SortOrder};
use cakedome::policy::{EntityPolicy, TablePolicy};
use cakedome::registry::RepoConfig;
use cakedome::repo::{Containable, DefaultRepo, GuardedRepo, Repo};
use cakedome::schema::RelationSchema;
use sea_orm::ActiveValue::Set;
use sea_orm::{ActiveModelTrait, ColumnTrait};

use crate::common::registry;
use crate::entities::{order_items, orders};
use crate::support::{context, db, identity, insert_customer, past};

type Items = DefaultRepo<order_items::Entity>;

macro_rules! orders_with_items_sorted_by {
    ($name:ident, $sort:expr $(, finder: $finder:expr)?) => {
        struct $name;

        impl $name {
            const ITEMS: HasManyOf<Self, Items> =
                HasManyOf::new("items", order_items::Column::OrderId)
                    .sort($sort)
                    $(.finder($finder))?;
        }

        impl Repo for $name {
            type Entity = orders::Entity;

            fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
                e.conventions().association(Self::ITEMS)
            }
        }

        impl TablePolicy for $name {}
        impl EntityPolicy for $name {}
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
/// the `orderBy` of `items` in the schema.
async fn check<R: GuardedRepo<Entity = orders::Entity>, A: Containable<R> + Association>(
    repo: R,
    items: A,
    order_by: &str,
    names_read: [&str; 2],
) {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let mut r = registry();
    r.add(repo);
    r.add(Items::new()).conventions();
    r.verify();
    let ctx = context(&db, identity(&["*"]), r);
    let handle = ctx.repo::<R>();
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

    let schema = handle.schema().contain(items).build().await.unwrap();
    let [
        RelationSchema::HasMany {
            order_by: schema_order_by,
            ..
        },
    ] = schema.relations.as_slice()
    else {
        panic!("{:?}", schema.relations);
    };
    assert_eq!(schema_order_by, order_by);
}

#[tokio::test]
async fn without_a_sort_children_are_read_by_the_order_column() {
    check(Unsorted, Unsorted::ITEMS, "seq", ["Z", "A"]).await;
}

#[tokio::test]
async fn a_sort_by_the_order_column_ascending_reads_by_it() {
    check(BySeq, BySeq::ITEMS, "seq", ["Z", "A"]).await;
}

#[tokio::test]
async fn a_descending_sort_by_the_order_column_reads_in_reverse() {
    check(BySeqDesc, BySeqDesc::ITEMS, "seq", ["A", "Z"]).await;
}

#[tokio::test]
async fn a_sort_by_another_column_names_that_column() {
    check(ByName, ByName::ITEMS, "name", ["A", "Z"]).await;
}

#[tokio::test]
async fn an_order_set_by_the_finder_comes_first() {
    check(ByNameFinder, ByNameFinder::ITEMS, "name", ["A", "Z"]).await;
}

#[tokio::test]
async fn a_finder_that_only_filters_keeps_the_saved_order() {
    check(FilteringFinder, FilteringFinder::ITEMS, "seq", ["Z", "A"]).await;
}

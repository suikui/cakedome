//! A soft-delete table whose active column does not exist, registered without `verify`: reads and
//! deletes stop with an error instead of reading every row or deleting rows physically.

use cakedome::association::HasManyOf;
use cakedome::meta::TableSpec;
use cakedome::policy::{EntityPolicy, TablePolicy};
use cakedome::registry::{Registry, RepoConfig};
use cakedome::repo::{DefaultRepo, Repo, RepoError};
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, Set};

use crate::common::registry;
use crate::entities::{order_items, orders};
use crate::support::{context, db, identity, insert_customer, past};

const ALL: &[&str] = &["entity.orders.*", "entity.order_items.*"];

type Items = DefaultRepo<order_items::Entity>;

/// Deletes its items in one statement, without their hooks.
struct OrdersRepo;

impl OrdersRepo {
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId)
        .dependent(true)
        .cascade_callbacks(false);
}

impl Repo for OrdersRepo {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.association(Self::ITEMS)
    }
}

impl TablePolicy for OrdersRepo {}
impl EntityPolicy for OrdersRepo {}

/// `order_items` keeps soft delete but names a column it does not have; `verify` is not called.
fn misconfigured() -> Registry {
    let mut r = registry();
    r.add(Items::new()).table_spec(|s| TableSpec {
        active_column: Some("missing"),
        ..s
    });
    r.add(OrdersRepo);
    r
}

/// An order with one active and one soft-deleted item.
async fn insert_rows(db: &DatabaseConnection) -> (orders::Model, Vec<order_items::Model>) {
    let c = insert_customer(db, "c", true).await;
    let order = orders::ActiveModel {
        customer_id: Set(c.id),
        title: Set("o".to_string()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    let mut items = Vec::new();
    for (name, active) in [("kept", true), ("gone", false)] {
        let item = order_items::ActiveModel {
            order_id: Set(order.id),
            name: Set(name.to_string()),
            is_active: Set(active),
            created: Set(past()),
            modified: Set(past()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
        items.push(item);
    }
    (order, items)
}

async fn stored_items(db: &DatabaseConnection) -> Vec<(String, bool)> {
    let mut rows: Vec<(String, bool)> = order_items::Entity::find()
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|i| (i.name, i.is_active))
        .collect();
    rows.sort();
    rows
}

fn unchanged() -> Vec<(String, bool)> {
    vec![("gone".to_string(), false), ("kept".to_string(), true)]
}

#[tokio::test]
async fn reads_stop_instead_of_returning_soft_deleted_rows() {
    let db = db().await;
    let (_, items) = insert_rows(&db).await;
    let ctx = context(&db, identity(ALL), misconfigured());
    let repo = || ctx.repo::<Items>();

    let all = repo().find().all().await;
    let count = repo().find().count().await;
    let gone = repo().get(items[1].id).await;

    assert!(matches!(all, Err(RepoError::Db(_))), "{all:?}");
    assert!(matches!(count, Err(RepoError::Db(_))), "{count:?}");
    assert!(matches!(gone, Err(RepoError::Db(_))), "{gone:?}");
}

#[tokio::test]
async fn a_delete_stops_and_keeps_the_row() {
    let db = db().await;
    let (_, items) = insert_rows(&db).await;
    let ctx = context(&db, identity(ALL), misconfigured());

    let deleted = ctx.repo::<Items>().delete(items[0].id).await;

    assert!(matches!(deleted, Err(RepoError::Db(_))), "{deleted:?}");
    assert_eq!(stored_items(&db).await, unchanged());
}

#[tokio::test]
async fn a_bulk_dependent_delete_stops_and_rolls_the_parent_back() {
    let db = db().await;
    let (order, _) = insert_rows(&db).await;
    let ctx = context(&db, identity(ALL), misconfigured());

    let deleted = ctx.repo::<OrdersRepo>().delete(order.id).await;

    let stored = orders::Entity::find_by_id(order.id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(deleted, Err(RepoError::Db(_))), "{deleted:?}");
    assert!(stored.is_active);
    assert_eq!(stored_items(&db).await, unchanged());
}

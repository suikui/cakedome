//! Spec columns that do not exist, registered without `verify`: a soft-delete table whose active
//! column is missing stops reads and deletes instead of reading every row or deleting rows
//! physically, and a unique or warning group naming a missing column (or empty) stops saves instead
//! of skipping the check.

use cakedome::association::HasManyOf;
use cakedome::meta::TableSpec;
use cakedome::policy::{EntityPolicy, TablePolicy};
use cakedome::registry::{Registry, RepoConfig};
use cakedome::repo::{DefaultRepo, Repo, RepoError};
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, Set, Unchanged};

use crate::common::registry;
use crate::entities::{master_tags, order_items, orders};
use crate::support::{context, db, identity, insert_customer, insert_tag, past};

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

type Tags = DefaultRepo<master_tags::Entity>;

fn tags_with(spec: impl FnOnce(TableSpec) -> TableSpec) -> Registry {
    let mut r = registry();
    r.add(Tags::new()).table_spec(spec);
    r
}

fn new_tag(code: &str) -> master_tags::ActiveModel {
    master_tags::ActiveModel {
        code: Set(code.to_string()),
        name: Set("n".to_string()),
        ..Default::default()
    }
}

fn is_db_error_naming(result: &Result<master_tags::Model, RepoError>, text: &str) -> bool {
    matches!(result, Err(RepoError::Db(e)) if e.to_string().contains(text))
}

async fn stored_tags(db: &DatabaseConnection) -> Vec<master_tags::Model> {
    master_tags::Entity::find().all(db).await.unwrap()
}

#[tokio::test]
async fn an_add_stops_when_a_unique_group_names_a_missing_column() {
    let db = db().await;
    let r = tags_with(|s| TableSpec {
        uniques: vec![vec!["code"], vec!["name", "missing"]],
        ..s
    });
    let ctx = context(&db, identity(&["entity.master_tags.*"]), r);

    let saved = ctx.repo::<Tags>().save(new_tag("a")).await;

    assert!(
        is_db_error_naming(&saved, "master_tags: unique column missing does not exist"),
        "{saved:?}"
    );
    assert_eq!(stored_tags(&db).await, vec![]);
}

#[tokio::test]
async fn an_update_stops_even_if_it_does_not_touch_the_misnamed_group() {
    let db = db().await;
    let tag = insert_tag(&db, "a", true).await;
    let r = tags_with(|s| TableSpec {
        uniques: vec![vec!["missing"]],
        ..s
    });
    let ctx = context(&db, identity(&["entity.master_tags.*"]), r);

    let saved = ctx
        .repo::<Tags>()
        .save(master_tags::ActiveModel {
            id: Unchanged(tag.id),
            name: Set("renamed".to_string()),
            ..Default::default()
        })
        .await;

    assert!(is_db_error_naming(&saved, "missing"), "{saved:?}");
    assert_eq!(stored_tags(&db).await, vec![tag]);
}

#[tokio::test]
async fn an_unchecked_save_stops_too() {
    let db = db().await;
    let r = tags_with(|s| TableSpec {
        uniques: vec![vec!["missing"]],
        ..s
    });
    let ctx = context(&db, identity(&[]), r);

    let saved = ctx.repo::<Tags>().unchecked().save(new_tag("a")).await;

    assert!(is_db_error_naming(&saved, "missing"), "{saved:?}");
    assert_eq!(stored_tags(&db).await, vec![]);
}

#[tokio::test]
async fn a_save_stops_when_a_warning_group_names_a_missing_column() {
    let db = db().await;
    let r = tags_with(|s| TableSpec {
        warn_duplicates: vec![vec!["name", "missing"]],
        ..s
    });
    let ctx = context(&db, identity(&["entity.master_tags.*"]), r);

    let saved = ctx.repo::<Tags>().save(new_tag("a")).await;

    assert!(
        is_db_error_naming(
            &saved,
            "master_tags: warn_duplicates column missing does not exist"
        ),
        "{saved:?}"
    );
    assert_eq!(stored_tags(&db).await, vec![]);
}

#[tokio::test]
async fn an_empty_group_is_an_error_instead_of_a_panic() {
    let db = db().await;
    let ctx = context(
        &db,
        identity(&["entity.master_tags.*"]),
        tags_with(|s| TableSpec {
            uniques: vec![vec![]],
            ..s
        }),
    );
    let warned = context(
        &db,
        identity(&["entity.master_tags.*"]),
        tags_with(|s| TableSpec {
            warn_duplicates: vec![vec![]],
            ..s
        }),
    );

    let unique = ctx.repo::<Tags>().save(new_tag("a")).await;
    let warning = warned.repo::<Tags>().save(new_tag("b")).await;

    assert!(
        is_db_error_naming(&unique, "master_tags: empty unique group"),
        "{unique:?}"
    );
    assert!(
        is_db_error_naming(&warning, "master_tags: empty warn_duplicates group"),
        "{warning:?}"
    );
    assert_eq!(stored_tags(&db).await, vec![]);
}

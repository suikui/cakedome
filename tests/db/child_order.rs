//! The order a hasMany's children are read in, and what the schema says about it: `orderBy` is the
//! first column children are read by, and `reorderable` only when reading gives back the order the
//! rows were saved in.

use cakedome::Context;
use cakedome::association::{Association, FinderFuture, HasManyOf, LoadQuery, SortOrder};
use cakedome::patch::Patching;
use cakedome::policy::{EntityPolicy, TablePolicy};
use cakedome::registry::{RepoConfig, SaveStrategy};
use cakedome::repo::{Containable, DefaultRepo, GuardedRepo, Repo, RepoError};
use cakedome::schema::RelationSchema;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::{Expr, ExprTrait};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde_json::json;

use crate::common::registry;
use crate::entities::{order_items, orders};
use crate::support::{context, db, identity, insert_customer};

type Items = DefaultRepo<order_items::Entity>;

macro_rules! orders_with_items_sorted_by {
    ($name:ident, $sort:expr $(, finder: $finder:expr)?) => {
        struct $name;

        impl $name {
            const ITEMS: HasManyOf<Self, Items> =
                HasManyOf::new("items", order_items::Column::OrderId)
                    .save(SaveStrategy::Replace)
                    .sort($sort)
                    $(.finder($finder))?;
        }

        impl Repo for $name {
            type Entity = orders::Entity;

            fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
                e.association(Self::ITEMS)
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

/// Saves an order with items Z and A in that order, reads them back with `items`, and checks the
/// schema of `items` against the order read.
async fn check<R: GuardedRepo<Entity = orders::Entity>, A: Containable<R> + Association>(
    repo: R,
    items: A,
    order_by: &str,
    reorderable: bool,
    names_read: [&str; 2],
) {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let mut r = registry();
    r.add(repo);
    r.add(Items::new());
    r.verify();
    let ctx = context(&db, identity(&["*"]), r);
    let handle = ctx.repo::<R>();

    let patch = handle
        .patch(
            None,
            &json!({"data": {"customer_id": customer.id, "title": "注文",
                             "items": [{"name": "Z"}, {"name": "A"}]}}),
        )
        .await
        .unwrap();
    let saved = handle.save_patch(patch).await.unwrap();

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
            reorderable: schema_reorderable,
            schema: child,
            ..
        },
    ] = schema.relations.as_slice()
    else {
        panic!("{:?}", schema.relations);
    };
    assert_eq!(
        (schema_order_by.as_str(), *schema_reorderable),
        (order_by, reorderable)
    );
    // `Replace` numbers `seq` in the order sent, so it is never entered.
    assert!(child.fields.iter().all(|f| f.name != "seq"));
}

#[tokio::test]
async fn without_a_sort_the_saved_order_is_read_back_and_reorderable() {
    check(Unsorted, Unsorted::ITEMS, "seq", true, ["Z", "A"]).await;
}

#[tokio::test]
async fn a_sort_by_the_order_column_ascending_is_reorderable() {
    check(BySeq, BySeq::ITEMS, "seq", true, ["Z", "A"]).await;
}

#[tokio::test]
async fn a_descending_sort_by_the_order_column_is_not_reorderable() {
    check(BySeqDesc, BySeqDesc::ITEMS, "seq", false, ["A", "Z"]).await;
}

#[tokio::test]
async fn a_sort_by_another_column_is_not_reorderable_and_names_that_column() {
    check(ByName, ByName::ITEMS, "name", false, ["A", "Z"]).await;
}

#[tokio::test]
async fn an_order_set_by_the_finder_comes_first_and_is_not_reorderable() {
    check(ByNameFinder, ByNameFinder::ITEMS, "name", false, ["A", "Z"]).await;
}

#[tokio::test]
async fn a_finder_that_only_filters_keeps_the_saved_order() {
    check(
        FilteringFinder,
        FilteringFinder::ITEMS,
        "seq",
        true,
        ["Z", "A"],
    )
    .await;
}

/// Closes the gap that a removed item leaves in `seq`.
struct Renumbered;

#[async_trait]
impl Repo for Renumbered {
    type Entity = order_items::Entity;

    async fn after_delete(
        &self,
        ctx: &Context,
        model: &order_items::Model,
    ) -> Result<(), RepoError> {
        order_items::Entity::update_many()
            .col_expr(
                order_items::Column::Seq,
                Expr::col(order_items::Column::Seq).sub(1),
            )
            .filter(order_items::Column::OrderId.eq(model.order_id))
            .filter(order_items::Column::Seq.gt(model.seq))
            .exec(&ctx.conn())
            .await?;
        Ok(())
    }
}

impl TablePolicy for Renumbered {}
impl EntityPolicy for Renumbered {}

struct RenumberedOrders;

impl RenumberedOrders {
    const ITEMS: HasManyOf<Self, Renumbered> =
        HasManyOf::new("items", order_items::Column::OrderId).save(SaveStrategy::Replace);
}

impl Repo for RenumberedOrders {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.association(Self::ITEMS)
    }
}

impl TablePolicy for RenumberedOrders {}
impl EntityPolicy for RenumberedOrders {}

#[tokio::test]
async fn children_renumbered_by_a_removal_hook_still_follow_the_order_sent() {
    let db = db().await;
    let customer = insert_customer(&db, "c", true).await;
    let mut r = registry();
    r.add(RenumberedOrders);
    r.add(Renumbered);
    r.verify();
    let ctx = context(&db, identity(&["*"]), r);
    let repo = ctx.repo::<RenumberedOrders>();
    let save = async |id: Option<i64>, body: serde_json::Value| {
        let modified = match id {
            Some(id) => json!(repo.get(id).await.unwrap().modified),
            None => json!(null),
        };
        let body = json!({"data": body, "modified": modified});
        let patch = repo.patch(id, &body).await.unwrap();
        repo.save_patch(patch).await.unwrap().id
    };
    let items = async |id: i64| -> Vec<(i64, String, i32)> {
        let order = repo.get(id).await.unwrap();
        let items = repo.load(&[order], RenumberedOrders::ITEMS).await.unwrap();
        items[&id]
            .iter()
            .map(|i| (i.id, i.name.clone(), i.seq))
            .collect()
    };
    let id = save(
        None,
        json!({"customer_id": customer.id, "title": "t",
               "items": [{"name": "a"}, {"name": "b"}, {"name": "c"}]}),
    )
    .await;
    let before = items(id).await;

    save(
        Some(id),
        json!({"items": [{"name": "new"}, {"id": before[1].0}, {"id": before[2].0}]}),
    )
    .await;

    let after: Vec<(String, i32)> = items(id)
        .await
        .into_iter()
        .map(|(_, name, seq)| (name, seq))
        .collect();
    let expected = [("new", 1), ("b", 2), ("c", 3)];
    assert_eq!(after, expected.map(|(name, seq)| (name.to_string(), seq)));
}

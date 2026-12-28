//! Physical deletes regardless of the table lifecycle (`Repo::purge`).

use crate::common::Conventions;
use crate::common::PlainDome;
use cakedome::Context;
use cakedome::association::HasManyOf;
use cakedome::dome::{Dome, DomeConfig};
use cakedome::policy::Action;
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, PaginatorTrait,
    QueryFilter, Set,
};

use crate::common::registry;
use crate::entities::{customers, order_items, orders};
use crate::support::{
    Log, context, db, insert_customer, insert_order, item_row, raw_customer, system_context, user,
};

type Customers = PlainDome<customers::Entity>;
type Items = PlainDome<order_items::Entity>;

struct OrdersDome;

impl OrdersDome {
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
}

/// Refuses to delete an order while it has an item, soft-deleted ones included.
#[async_trait]
impl Dome for OrdersDome {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::ITEMS)
    }

    async fn before_delete(&self, ctx: &Context, order: &orders::Model) -> Result<(), RepoError> {
        let items = order_items::Entity::find()
            .filter(order_items::Column::OrderId.eq(order.id))
            .count(&ctx.conn())
            .await?;
        if items > 0 {
            return Err(RepoError::Restricted);
        }
        Ok(())
    }
}

/// Sees only names starting with `a`, and logs the delete hooks.
struct ScopedCustomers {
    log: Log,
}

#[async_trait]
impl Dome for ScopedCustomers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    async fn before_delete(
        &self,
        _ctx: &Context,
        model: &customers::Model,
    ) -> Result<(), RepoError> {
        self.log.push(format!("before_delete {}", model.name));
        Ok(())
    }

    async fn after_delete(
        &self,
        _ctx: &Context,
        model: &customers::Model,
    ) -> Result<(), RepoError> {
        self.log.push(format!("after_delete {}", model.name));
        Ok(())
    }

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all().add(customers::Column::Name.starts_with("a")))
    }
}

fn scoped_registry(log: &Log) -> Registry {
    let mut r = registry();
    r.add(ScopedCustomers { log: log.clone() }).conventions();
    r
}

async fn insert_item(db: &DatabaseConnection, order_id: i64, active: bool) -> order_items::Model {
    order_items::ActiveModel {
        is_active: Set(active),
        ..item_row(order_id, "i", 1)
    }
    .insert(db)
    .await
    .unwrap()
}

#[tokio::test]
async fn purge_removes_soft_deleted_and_active_rows() {
    let db = db().await;
    let a = insert_customer(&db, "a", true).await;
    let b = insert_customer(&db, "b", true).await;
    let mut r = registry();
    r.add(Customers::new()).conventions();
    let ctx = context(&db, user(&["entity.customers.*"]), r);
    let repo = ctx.repo::<Customers>();
    repo.delete(a.id).await.unwrap();
    assert!(
        raw_customer(&db, a.id).await.is_some(),
        "delete only deactivates"
    );

    repo.purge(a.id).await.unwrap();
    repo.purge(b.id).await.unwrap();

    assert_eq!(raw_customer(&db, a.id).await, None);
    assert_eq!(raw_customer(&db, b.id).await, None);
}

#[tokio::test]
async fn purge_needs_delete_permission_applies_row_access_and_runs_delete_hooks() {
    let db = db().await;
    let inside = insert_customer(&db, "a_in", true).await;
    let outside = insert_customer(&db, "b_out", true).await;
    let log = Log::default();
    let viewer = context(&db, user(&["entity.customers.view"]), scoped_registry(&log));
    let deleter = context(&db, user(&["entity.customers.*"]), scoped_registry(&log));

    let forbidden = viewer.repo::<ScopedCustomers>().purge(inside.id).await;
    let hidden = deleter.repo::<ScopedCustomers>().purge(outside.id).await;
    deleter
        .repo::<ScopedCustomers>()
        .purge(inside.id)
        .await
        .unwrap();

    assert!(
        matches!(forbidden, Err(RepoError::Forbidden)),
        "{forbidden:?}"
    );
    assert!(matches!(hidden, Err(RepoError::NotFound)), "{hidden:?}");
    assert_eq!(log.take(), ["before_delete a_in", "after_delete a_in"]);
    assert_eq!(raw_customer(&db, inside.id).await, None);
    assert!(raw_customer(&db, outside.id).await.is_some());
}

#[tokio::test]
async fn the_system_purges_with_the_default_permissions_but_only_within_row_access() {
    let db = db().await;
    let inside = insert_customer(&db, "a_in", true).await;
    let outside = insert_customer(&db, "b_out", true).await;
    let log = Log::default();
    let ctx = system_context(&db, scoped_registry(&log));

    let hidden = ctx.repo::<ScopedCustomers>().purge(outside.id).await;
    ctx.repo::<ScopedCustomers>()
        .purge(inside.id)
        .await
        .unwrap();

    assert!(matches!(hidden, Err(RepoError::NotFound)), "{hidden:?}");
    assert_eq!(log.take(), ["before_delete a_in", "after_delete a_in"]);
    assert_eq!(raw_customer(&db, inside.id).await, None);
    assert!(raw_customer(&db, outside.id).await.is_some());
}

#[tokio::test]
async fn before_delete_can_refuse_a_delete_and_a_purge_while_children_are_left() {
    let db = db().await;
    let c = insert_customer(&db, "c", true).await;
    let order = insert_order(&db, c.id, "o").await;
    insert_item(&db, order.id, false).await;
    let mut r = registry();
    r.add(Items::new()).conventions();
    r.add(OrdersDome);
    r.verify();
    // The caller can neither view nor delete the items.
    let ctx = context(&db, user(&["entity.orders.*"]), r);
    let orders = ctx.repo::<OrdersDome>();

    for res in [orders.delete(order.id).await, orders.purge(order.id).await] {
        assert!(matches!(res, Err(RepoError::Restricted)), "{res:?}");
    }

    let items = order_items::Entity::find().filter(order_items::Column::OrderId.eq(order.id));
    assert_eq!(items.count(&*db).await.unwrap(), 1);
    let left = orders::Entity::find_by_id(order.id)
        .one(&*db)
        .await
        .unwrap();
    assert!(left.is_some_and(|o| o.is_active));

    order_items::Entity::delete_many().exec(&*db).await.unwrap();
    orders.purge(order.id).await.unwrap();
    assert!(orders::Entity::find().all(&*db).await.unwrap().is_empty());
}

/// The association operations take no parent that is soft-deleted, so its children go through their
/// own Repo.
#[tokio::test]
async fn the_children_of_a_soft_deleted_parent_are_purged_through_their_own_repo() {
    let db = db().await;
    let c = insert_customer(&db, "c", true).await;
    let order = insert_order(&db, c.id, "o").await;
    let mut r = registry();
    r.add(Items::new()).conventions();
    r.add(OrdersDome);
    r.verify();
    let ctx = system_context(&db, r);
    ctx.repo::<OrdersDome>().delete(order.id).await.unwrap();
    insert_item(&db, order.id, true).await;
    insert_item(&db, order.id, false).await;

    let tx = ctx.begin().await.unwrap();
    let orders = tx.repo::<OrdersDome>();
    let items = tx.repo::<Items>();
    let children = items
        .find()
        .with_deleted()
        .filter(order_items::Column::OrderId.eq(order.id))
        .all()
        .await
        .unwrap();
    assert_eq!(children.len(), 2);
    for item in &children {
        items.purge(item.id).await.unwrap();
    }
    orders.purge(order.id).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(order_items::Entity::find().count(&*db).await.unwrap(), 0);
    assert_eq!(orders::Entity::find().count(&*db).await.unwrap(), 0);
}

#[tokio::test]
async fn an_association_operation_takes_no_soft_deleted_parent() {
    let db = db().await;
    let c = insert_customer(&db, "c", true).await;
    let order = insert_order(&db, c.id, "o").await;
    insert_item(&db, order.id, true).await;
    let mut r = registry();
    r.add(Items::new()).conventions();
    r.add(OrdersDome);
    r.verify();
    let ctx = system_context(&db, r);
    orders::Entity::update_many()
        .col_expr(orders::Column::IsActive, false.into())
        .exec(&*db)
        .await
        .unwrap();

    let orders = ctx.repo::<OrdersDome>();
    let result = orders
        .has_many(OrdersDome::ITEMS, order.id)
        .delete_all()
        .await;

    assert!(matches!(result, Err(RepoError::NotFound)), "{result:?}");
}

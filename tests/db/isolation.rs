//! `Context::begin_with`: the isolation level decides whether an aggregate sees a row another
//! connection committed after the parents were read. MySQL and PostgreSQL only.

use crate::common::Conventions;
use std::sync::{Arc, Mutex};

use cakedome::Context;
use cakedome::association::HasManyOf;
use cakedome::policy::{EntityPolicy, TablePolicy};
use cakedome::registry::{Registry, RepoConfig};
use cakedome::repo::{FindOptions, FindQuery, Repo, RepoError};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, IsolationLevel,
    QueryFilter, Set,
};

use crate::common::registry;
use crate::entities::{order_items, orders};
use crate::support::{Log, context, db, identity, insert_customer, past};

/// The item to mark "done" from another connection, and that connection.
type Interrupt = Arc<Mutex<Option<(DatabaseConnection, i64)>>>;

/// Before the first read of the items (the aggregate), marks one item "done" on another
/// connection and commits. Logs the number of rows it updated.
struct ItemsRepo {
    interrupt: Interrupt,
    log: Log,
}

#[async_trait]
impl Repo for ItemsRepo {
    type Entity = order_items::Entity;

    async fn before_find(
        &self,
        _ctx: &Context,
        _query: &mut FindQuery<order_items::Entity>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        let pending = self.interrupt.lock().unwrap().take();
        if let Some((other, id)) = pending {
            let done = order_items::Entity::update_many()
                .col_expr(order_items::Column::Name, Expr::value("done"))
                .filter(order_items::Column::Id.eq(id))
                .exec(&other)
                .await?;
            self.log.push(format!("updated:{}", done.rows_affected));
        }
        Ok(())
    }
}

impl TablePolicy for ItemsRepo {}
impl EntityPolicy for ItemsRepo {}

fn not_done() -> Condition {
    Condition::all().add(order_items::Column::Name.ne("done"))
}

struct OrdersRepo;

impl OrdersRepo {
    const PENDING: HasManyOf<Self, ItemsRepo> =
        HasManyOf::new("pending", order_items::Column::OrderId).filter(not_done);
}

impl Repo for OrdersRepo {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.conventions().association(Self::PENDING)
    }
}

impl TablePolicy for OrdersRepo {}
impl EntityPolicy for OrdersRepo {}

async fn read_with(level: IsolationLevel) -> (u64, bool, Vec<String>) {
    let db = db().await;
    let c = insert_customer(&db, "c", true).await;
    let order = orders::ActiveModel {
        customer_id: Set(c.id),
        title: Set("o".to_string()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(&*db)
    .await
    .unwrap();
    let item = order_items::ActiveModel {
        order_id: Set(order.id),
        name: Set("pending".to_string()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(&*db)
    .await
    .unwrap();
    let interrupt: Interrupt = Arc::new(Mutex::new(Some((db.clone(), item.id))));
    let log = Log::default();
    let mut r: Registry = registry();
    r.add(ItemsRepo {
        interrupt,
        log: log.clone(),
    })
    .conventions();
    r.add(OrdersRepo);
    r.verify();
    let ctx = context(
        &db,
        identity(&["entity.orders.*", "entity.order_items.*"]),
        r,
    );

    let tx = ctx.begin_with(level).await.unwrap();
    let rows = tx
        .repo::<OrdersRepo>()
        .find()
        .filter(orders::Column::Id.eq(order.id))
        .with_count(OrdersRepo::PENDING)
        .with_exists(OrdersRepo::PENDING)
        .all()
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(
        rows.len(),
        1,
        "{level:?}: the parent is read before the update"
    );
    (
        rows[0].count(OrdersRepo::PENDING).unwrap(),
        rows[0].exists(OrdersRepo::PENDING).unwrap(),
        log.take(),
    )
}

#[tokio::test]
async fn read_committed_sees_a_commit_made_between_the_parents_and_the_aggregate() {
    assert_eq!(
        read_with(IsolationLevel::ReadCommitted).await,
        (0, false, vec!["updated:1".to_string()])
    );
}

#[tokio::test]
async fn repeatable_read_keeps_the_snapshot_of_the_parents() {
    assert_eq!(
        read_with(IsolationLevel::RepeatableRead).await,
        (1, true, vec!["updated:1".to_string()])
    );
}

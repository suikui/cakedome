//! `Context::begin_with`: the isolation level decides whether an aggregate sees a row another
//! connection committed after the parents were read (MySQL and PostgreSQL only).

use crate::common::Conventions;
use std::sync::{Arc, Mutex};

use cakedome::Context;
use cakedome::association::HasManyOf;
use cakedome::dome::{Dome, DomeConfig};
use cakedome::registry::Registry;
use cakedome::repo::{FindOptions, FindQuery, RepoError};
use chrono::NaiveDate;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait,
    IsolationLevel, QueryFilter, Statement, Value,
};

use crate::backend::runs_on;
use crate::common::registry;
use crate::entities::{order_items, orders};
use crate::support::{Log, context, db, insert_customer, insert_item, insert_order, user};

/// The item to mark "done" from another connection, and that connection.
type Interrupt = Arc<Mutex<Option<(DatabaseConnection, i64)>>>;

/// Before the first read of the items (the aggregate), marks one item "done" on another
/// connection and commits. Logs the number of rows it updated.
struct ItemsDome {
    interrupt: Interrupt,
    log: Log,
}

#[async_trait]
impl Dome for ItemsDome {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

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

fn not_done() -> Condition {
    Condition::all().add(order_items::Column::Name.ne("done"))
}

struct OrdersDome;

impl OrdersDome {
    const PENDING: HasManyOf<Self, ItemsDome> =
        HasManyOf::new("pending", order_items::Column::OrderId).filter(not_done);
}

impl Dome for OrdersDome {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::PENDING)
    }
}

async fn read_with(level: IsolationLevel) -> (u64, bool, Vec<String>) {
    let db = db().await;
    let c = insert_customer(&db, "c", true).await;
    let order = insert_order(&db, c.id, "o").await;
    let item = insert_item(&db, order.id, "pending", 0).await;
    let interrupt: Interrupt = Arc::new(Mutex::new(Some((db.clone(), item.id))));
    let log = Log::default();
    let mut r: Registry = registry();
    r.add(ItemsDome {
        interrupt,
        log: log.clone(),
    })
    .conventions();
    r.add(OrdersDome);
    r.verify();
    let ctx = context(&db, user(&["entity.orders.*", "entity.order_items.*"]), r);

    let tx = ctx.begin_with(level).await.unwrap();
    let rows = tx
        .repo::<OrdersDome>()
        .find()
        .filter(orders::Column::Id.eq(order.id))
        .with_count(OrdersDome::PENDING)
        .with_exists(OrdersDome::PENDING)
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
        rows[0].count(OrdersDome::PENDING).unwrap(),
        rows[0].exists(OrdersDome::PENDING).unwrap(),
        log.take(),
    )
}

#[tokio::test]
async fn read_committed_sees_a_commit_made_between_the_parents_and_the_aggregate() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    assert_eq!(
        read_with(IsolationLevel::ReadCommitted).await,
        (0, false, vec!["updated:1".to_string()])
    );
}

#[tokio::test]
async fn repeatable_read_keeps_the_snapshot_of_the_parents() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    assert_eq!(
        read_with(IsolationLevel::RepeatableRead).await,
        (1, true, vec!["updated:1".to_string()])
    );
}

/// Asking a disconnected pool for its database would panic.
#[tokio::test]
async fn begin_with_on_a_disconnected_pool_is_an_error() {
    let ctx = context(&DatabaseConnection::default(), user(&[]), registry());

    assert!(ctx.begin_with(IsolationLevel::ReadCommitted).await.is_err());
}

#[tokio::test]
async fn a_statement_on_a_disconnected_pool_is_an_error() {
    let ctx = context(&DatabaseConnection::default(), user(&[]), registry());
    let conn = ctx.conn();
    let year = NaiveDate::from_ymd_opt(-1, 1, 1).unwrap();
    let values = [Vec::new(), vec![Value::from(year)]];

    for values in values {
        let stmt = Statement::from_sql_and_values(DbBackend::MySql, "SELECT ?", values);
        assert!(conn.execute_raw(stmt.clone()).await.is_err());
        assert!(conn.query_one_raw(stmt.clone()).await.is_err());
        assert!(conn.query_all_raw(stmt).await.is_err());
    }
}

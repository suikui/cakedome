//! Observers (`Registry::observe`): the rows passed, call order, errors, and the
//! saves and deletes that come through associations.

use crate::common::Conventions;
use crate::common::PlainDome;
use std::sync::{Arc, Mutex};

use cakedome::Context;
use cakedome::association::HasManyOf;
use cakedome::key::RowId;
use cakedome::marshal::WriteMode;
use cakedome::observer::{Change, ChangeKind, ChangeObserver};

use cakedome::dome::Dome;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};
use serde_json::{Map, Value, json};

use crate::common::registry;
use crate::entities::{customers, order_items, orders};
use crate::support::{
    Log, context, db, in_transaction, insert_customer, insert_item, insert_order, new_customer,
    system_context, user,
};

type Customers = PlainDome<customers::Entity>;
type Orders = PlainDome<orders::Entity>;
type Items = PlainDome<order_items::Entity>;

const ITEMS: HasManyOf<Orders, Items> = HasManyOf::new("items", order_items::Column::OrderId);

#[derive(Clone, Debug)]
struct Seen {
    dome: String,
    id: RowId,
    kind: &'static str,
    before: Option<Map<String, Value>>,
    after: Option<Map<String, Value>>,
}

/// Records every change; returns `Err` when the changed row (the row before, for a delete) has the
/// name `fail_on`.
struct Recorder {
    name: &'static str,
    log: Log,
    seen: Arc<Mutex<Vec<Seen>>>,
    fail_on: Option<&'static str>,
    skipped_dome: Option<&'static str>,
}

impl Recorder {
    fn new(name: &'static str, log: &Log) -> Self {
        Self {
            name,
            log: log.clone(),
            seen: Arc::default(),
            fail_on: None,
            skipped_dome: None,
        }
    }
}

#[async_trait]
impl ChangeObserver for Recorder {
    fn name(&self) -> &'static str {
        self.name
    }

    async fn on_change(&self, _ctx: &Context, change: &Change<'_>) -> Result<(), RepoError> {
        if self.skipped_dome == Some(change.dome) {
            return Ok(());
        }
        self.log.push(format!(
            "{}:{}:{}:{}",
            self.name,
            change.dome,
            change.kind.as_str(),
            change.id
        ));
        self.seen.lock().unwrap().push(Seen {
            dome: change.dome.to_string(),
            id: change.id.clone(),
            kind: change.kind.as_str(),
            before: change.before.cloned(),
            after: change.after.cloned(),
        });
        let row = change.after.or(change.before);
        if let (Some(fail), Some(row)) = (self.fail_on, row)
            && row.get("name") == Some(&json!(fail))
        {
            return Err(RepoError::Forbidden);
        }
        Ok(())
    }
}

/// A customers Dome that logs its own hooks, to see they run before the observers.
struct Hooked {
    log: Log,
}

#[async_trait]
impl Dome for Hooked {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    async fn after_save(
        &self,
        _ctx: &Context,
        model: &customers::Model,
        mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        let mode = match mode {
            WriteMode::Add => "add",
            WriteMode::Edit => "edit",
        };
        self.log.push(format!("repo:customers:{mode}:{}", model.id));
        Ok(())
    }

    async fn after_delete(
        &self,
        _ctx: &Context,
        model: &customers::Model,
    ) -> Result<(), RepoError> {
        self.log.push(format!("repo:customers:delete:{}", model.id));
        Ok(())
    }
}

const CUSTOMERS: &[&str] = &["entity.customers.*"];
const ORDERS_ALL: &[&str] = &[
    "entity.orders.*",
    "entity.order_items.*",
    "entity.customers.*",
];

#[test]
fn change_kind_names() {
    assert_eq!(ChangeKind::Add.as_str(), "add");
    assert_eq!(ChangeKind::Edit.as_str(), "edit");
    assert_eq!(ChangeKind::Delete.as_str(), "delete");
    assert_eq!(ChangeKind::Restore.as_str(), "restore");
}

#[tokio::test]
async fn add_edit_delete_pass_the_rows_before_and_after() {
    let db = db().await;
    let log = Log::default();
    let recorder = Recorder::new("a", &log);
    let seen = recorder.seen.clone();
    let mut r = registry();
    r.add(Customers::new())
        .conventions()
        .hidden(customers::Column::Email);
    r.observe(recorder);
    r.verify();
    let ctx = context(&db, user(CUSTOMERS), r);

    let mut am = new_customer("ob_rows");
    am.email = Set(Some("ob@example.com".to_string()));
    let added = ctx.repo::<Customers>().insert(am).await.unwrap();
    ctx.repo::<Customers>()
        .update(
            added.id,
            customers::ActiveModel {
                id: Unchanged(added.id),
                name: Set("変更".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    ctx.repo::<Customers>()
        .update(added.id, new_customer("更新"))
        .await
        .unwrap();
    ctx.repo::<Customers>().delete(added.id).await.unwrap();

    let seen = seen.lock().unwrap().clone();
    let kinds: Vec<_> = seen
        .iter()
        .map(|s| (s.dome.as_str(), s.id.clone(), s.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            ("customers", RowId::Int(added.id), "add"),
            ("customers", RowId::Int(added.id), "edit"),
            ("customers", RowId::Int(added.id), "edit"),
            ("customers", RowId::Int(added.id), "delete"),
        ]
    );

    let (add, edit, update, delete) = (&seen[0], &seen[1], &seen[2], &seen[3]);
    assert!(add.before.is_none());
    let after = add.after.as_ref().unwrap();
    assert_eq!(after["id"], json!(added.id));
    assert_eq!(after["name"], json!("ob_rows"));
    assert!(!after.contains_key("email"), "hidden column: {after:?}");
    assert_eq!(after["is_active"], json!(true));

    assert_eq!(edit.before.as_ref().unwrap()["name"], json!("ob_rows"));
    assert_eq!(edit.after.as_ref().unwrap()["name"], json!("変更"));
    assert_eq!(update.before.as_ref().unwrap()["name"], json!("変更"));
    assert_eq!(update.after.as_ref().unwrap()["name"], json!("更新"));

    assert_eq!(delete.before.as_ref().unwrap()["name"], json!("更新"));
    assert_eq!(delete.before.as_ref().unwrap()["is_active"], json!(true));
    assert!(delete.after.is_none(), "a soft delete has no after row");
}

#[tokio::test]
async fn observers_run_after_the_dome_hook_in_registration_order() {
    let db = db().await;
    let log = Log::default();
    let mut r = registry();
    r.add(Hooked { log: log.clone() }).conventions();
    r.observe(Recorder::new("a", &log));
    r.observe(Recorder::new("b", &log));
    r.verify();
    let ctx = context(&db, user(CUSTOMERS), r);

    let added = ctx
        .repo::<Hooked>()
        .insert(new_customer("ob_order"))
        .await
        .unwrap();
    ctx.repo::<Hooked>().delete(added.id).await.unwrap();

    let id = added.id;
    assert_eq!(
        log.take(),
        [
            format!("repo:customers:add:{id}"),
            format!("a:customers:add:{id}"),
            format!("b:customers:add:{id}"),
            format!("repo:customers:delete:{id}"),
            format!("a:customers:delete:{id}"),
            format!("b:customers:delete:{id}"),
        ]
    );
}

#[tokio::test]
async fn observer_error_rolls_back_the_save_and_skips_later_observers() {
    let db = db().await;
    let log = Log::default();
    let mut failing = Recorder::new("a", &log);
    failing.fail_on = Some("ob_fail");
    let mut r = registry();
    r.add(Customers::new()).conventions();
    r.observe(failing);
    r.observe(Recorder::new("b", &log));
    r.verify();
    let ctx = context(&db, user(CUSTOMERS), r);

    let tx = ctx.begin().await.unwrap();
    let err = tx
        .repo::<Customers>()
        .insert(new_customer("ob_fail"))
        .await
        .unwrap_err();
    assert!(matches!(err, RepoError::Forbidden), "{err:?}");
    tx.rollback().await.unwrap();

    let rows = customers::Entity::find()
        .filter(customers::Column::Name.eq("ob_fail"))
        .all(&*db)
        .await
        .unwrap();
    assert!(rows.is_empty(), "{rows:?}");
    let entries = log.take();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert!(entries[0].starts_with("a:customers:add:"), "{entries:?}");
}

#[tokio::test]
async fn an_observer_error_is_undone_with_the_transaction_and_stays_without_one() {
    let db = db().await;
    let log = Log::default();
    let mut failing = Recorder::new("a", &log);
    failing.fail_on = Some("ob_fail");
    let mut r = registry();
    r.add(Customers::new()).conventions();
    r.observe(failing);
    r.verify();
    let ctx = context(&db, user(CUSTOMERS), r);
    let existing = insert_customer(&db, "ob_fail", true).await;
    let save = async |ctx: &Context| {
        let repo = ctx.repo::<Customers>();
        repo.insert(new_customer("ob_fail")).await.map(drop)
    };
    let delete = async |ctx: &Context| ctx.repo::<Customers>().delete(existing.id).await;
    let rows = async || {
        let rows = customers::Entity::find().filter(customers::Column::Name.eq("ob_fail"));
        rows.all(&*db).await.unwrap()
    };

    let saved = in_transaction(&ctx, save).await;
    let deleted = in_transaction(&ctx, delete).await;
    for result in [saved, deleted] {
        assert!(matches!(result, Err(RepoError::Forbidden)), "{result:?}");
    }
    assert_eq!(rows().await, std::slice::from_ref(&existing));

    for result in [save(&ctx).await, delete(&ctx).await] {
        assert!(matches!(result, Err(RepoError::Forbidden)), "{result:?}");
    }
    let active: Vec<bool> = rows().await.iter().map(|row| row.is_active).collect();
    assert_eq!(active.len(), 2);
    assert_eq!(active.iter().filter(|active| **active).count(), 1);
}

#[tokio::test]
async fn unchanged_update_is_not_observed() {
    let db = db().await;
    let log = Log::default();
    let mut r = registry();
    r.add(Customers::new()).conventions();
    r.observe(Recorder::new("a", &log));
    r.verify();
    let ctx = context(&db, user(CUSTOMERS), r);

    let added = ctx
        .repo::<Customers>()
        .insert(new_customer("ob_same"))
        .await
        .unwrap();
    log.take();
    ctx.repo::<Customers>()
        .update(
            added.id,
            customers::ActiveModel {
                id: Unchanged(added.id),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(log.take(), Vec::<String>::new());
}

#[tokio::test]
async fn a_system_save_is_observed() {
    let db = db().await;
    let log = Log::default();
    let mut r = registry();
    r.add(Customers::new()).conventions();
    r.observe(Recorder::new("a", &log));
    r.verify();
    let ctx = system_context(&db, r);

    let added = ctx
        .repo::<Customers>()
        .insert(new_customer("ob_system"))
        .await
        .unwrap();

    assert_eq!(log.take(), [format!("a:customers:add:{}", added.id)]);
}

#[tokio::test]
async fn an_observer_can_leave_out_a_dome_by_its_name() {
    let db = db().await;
    let log = Log::default();
    let mut r = registry();
    r.add(Customers::new()).conventions();
    r.add(Orders::new()).conventions();
    r.observe(Recorder {
        skipped_dome: Some("customers"),
        ..Recorder::new("a", &log)
    });
    r.observe(Recorder::new("b", &log));
    r.verify();
    let ctx = context(&db, user(&["*"]), r);

    let customer = ctx
        .repo::<Customers>()
        .insert(new_customer("ob_skip"))
        .await
        .unwrap();
    let order = ctx
        .repo::<Orders>()
        .insert(orders::ActiveModel {
            customer_id: Set(customer.id),
            title: Set("order".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();

    assert_eq!(
        log.take(),
        [
            format!("b:customers:add:{}", customer.id),
            format!("a:orders:add:{}", order.id),
            format!("b:orders:add:{}", order.id),
        ]
    );
}

#[test]
#[should_panic(expected = "an observer is registered twice: a")]
fn observing_the_same_name_twice_panics() {
    let log = Log::default();
    let mut r = registry();
    r.observe(Recorder::new("a", &log));
    r.observe(Recorder::new("a", &log));
}

async fn order_with_items(db: &DatabaseConnection) -> (orders::Model, Vec<i64>) {
    let c = insert_customer(db, "ob_顧客", true).await;
    let o = insert_order(db, c.id, "注文").await;
    let mut ids = Vec::new();
    for name in ["明細1", "明細2"] {
        let item = insert_item(db, o.id, name, 0).await;
        ids.push(item.id);
    }
    (o, ids)
}

fn orders_context(db: &DatabaseConnection, log: &Log) -> Context {
    let mut r = registry();
    r.add(Customers::new()).conventions();
    r.add(Items::new()).conventions();
    r.add(Orders::new()).conventions().association(ITEMS);
    r.observe(Recorder::new("t", log));
    r.verify();
    context(db, user(ORDERS_ALL), r)
}

#[tokio::test]
async fn children_changed_by_association_operations_are_observed() {
    let db = db().await;
    let log = Log::default();
    let ctx = orders_context(&db, &log);
    let (o, items) = order_with_items(&db).await;

    let tx = ctx.begin().await.unwrap();
    let rows = tx.repo::<Orders>().has_many(ITEMS, o.id);
    rows.delete(items[1]).await.unwrap();
    rows.update(
        items[0],
        order_items::ActiveModel {
            name: Set("変更".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    rows.insert(order_items::ActiveModel {
        name: Set("追加".to_string()),
        ..Default::default()
    })
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let entries = log.take();
    let mut kinds: Vec<&str> = entries
        .iter()
        .map(|e| e.rsplit_once(':').unwrap().0)
        .collect();
    kinds.sort();
    assert_eq!(
        kinds,
        [
            "t:order_items:add",
            "t:order_items:delete",
            "t:order_items:edit"
        ],
        "{entries:?}"
    );
    assert!(entries.contains(&format!("t:order_items:edit:{}", items[0])));
    assert!(entries.contains(&format!("t:order_items:delete:{}", items[1])));
}

#[tokio::test]
async fn children_deleted_before_the_parent_are_observed_first() {
    let db = db().await;
    let log = Log::default();
    let ctx = orders_context(&db, &log);
    let (o, items) = order_with_items(&db).await;

    let tx = ctx.begin().await.unwrap();
    let orders = tx.repo::<Orders>();
    orders.has_many(ITEMS, o.id).delete_all().await.unwrap();
    orders.delete(o.id).await.unwrap();
    tx.commit().await.unwrap();

    let entries = log.take();
    assert_eq!(entries.len(), 3, "{entries:?}");
    let mut children = entries[..2].to_vec();
    children.sort();
    let mut expected = vec![
        format!("t:order_items:delete:{}", items[0]),
        format!("t:order_items:delete:{}", items[1]),
    ];
    expected.sort();
    assert_eq!(children, expected);
    assert_eq!(entries[2], format!("t:orders:delete:{}", o.id));
}

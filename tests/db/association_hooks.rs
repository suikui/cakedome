//! Which save hooks run when a row is saved alone, and when its associations are changed with
//! the explicit association operations.

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, ManyToManyOf};
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::observer::{Change, ChangeObserver};
use cakedome::patch::{PatchError, Patching};
use cakedome::policy::{EntityPolicy, TablePolicy};
use cakedome::registry::{Registry, RepoConfig};
use cakedome::repo::{Child, DefaultRepo, Repo, RepoError};
use cakedome::validate::{ValidationInput, Warning};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use sea_orm::ActiveValue::{NotSet, Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder,
};
use serde_json::json;

use crate::common::registry;
use crate::entities::{customers, master_tags, order_items, orders, setting_order_tags};
use crate::relation_edit::OrderTags;
use crate::support::{Log, context, db, identity, insert_customer, insert_tag, past};

type Tags = DefaultRepo<master_tags::Entity>;
type Stamps = Arc<Mutex<Vec<DateTime<Utc>>>>;

const ALL: &[&str] = &[
    "entity.customers.*",
    "entity.orders.*",
    "entity.order_items.*",
    "entity.setting_order_tags.*",
    "entity.master_tags.*",
];

struct Customers {
    log: Log,
}

impl Customers {
    const ORDERS: HasManyOf<Self, Orders> = HasManyOf::new("orders", orders::Column::CustomerId);
}

#[async_trait]
impl Repo for Customers {
    type Entity = customers::Entity;

    fn initialize(e: RepoConfig<'_, customers::Entity>) -> RepoConfig<'_, customers::Entity> {
        e.association(Self::ORDERS)
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        _am: &mut customers::ActiveModel,
        mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log.push(format!("customers:before_save:{mode:?}"));
        Ok(())
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        _model: &customers::Model,
        mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log.push(format!("customers:after_save:{mode:?}"));
        Ok(())
    }

    async fn after_save_commit(
        &self,
        _ctx: &Context,
        _model: &customers::Model,
        _mode: WriteMode,
    ) -> Result<(), RepoError> {
        self.log.push("customers:commit");
        Ok(())
    }
}

impl TablePolicy for Customers {}
impl EntityPolicy for Customers {}

/// Logs its hooks; `after_save` also logs the names of the order's active items it can read.
struct Orders {
    log: Log,
    stamps: Stamps,
    setup: Setup,
}

impl Orders {
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, OrderTags, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

#[async_trait]
impl Repo for Orders {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.association(Self::CUSTOMER)
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }

    async fn before_rules(
        &self,
        _ctx: &Context,
        am: &mut orders::ActiveModel,
        _mode: WriteMode,
        _before: Option<&orders::Model>,
    ) -> Result<(), RepoError> {
        if let Some(id) = self.setup.customer_in_rules {
            am.customer_id = Set(id);
        }
        Ok(())
    }

    async fn warnings(
        &self,
        _ctx: &Context,
        input: &ValidationInput<'_, orders::Entity>,
    ) -> Result<Vec<Warning>, RepoError> {
        if let (Some(before), Set(id)) = (input.before, &input.after.customer_id)
            && before.customer_id != *id
        {
            return Ok(vec![Warning::new(
                "customer_id",
                "confirm",
                "Confirm the new customer",
            )]);
        }
        Ok(Vec::new())
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut orders::ActiveModel,
        mode: WriteMode,
        _before: Option<&orders::Model>,
    ) -> Result<(), RepoError> {
        self.log.push(format!("orders:before_save:{mode:?}"));
        if self.setup.unset_title {
            am.title = NotSet;
        } else if let Some(title) = self.setup.retitle {
            am.title = Set(title.to_string());
        }
        Ok(())
    }

    async fn after_save(
        &self,
        ctx: &Context,
        model: &orders::Model,
        mode: WriteMode,
        _before: Option<&orders::Model>,
    ) -> Result<(), RepoError> {
        let names: Vec<String> = order_items::Entity::find()
            .filter(order_items::Column::OrderId.eq(model.id))
            .filter(order_items::Column::IsActive.eq(true))
            .order_by_asc(order_items::Column::Name)
            .all(&ctx.conn())
            .await?
            .into_iter()
            .map(|i| i.name)
            .collect();
        self.log
            .push(format!("orders:after_save:{mode:?}:{}", names.join(",")));
        self.stamps.lock().unwrap().push(model.modified);
        if self.setup.fail_after_save {
            return Err(RepoError::Forbidden);
        }
        Ok(())
    }

    async fn after_save_commit(
        &self,
        _ctx: &Context,
        _model: &orders::Model,
        _mode: WriteMode,
    ) -> Result<(), RepoError> {
        self.log.push("orders:commit");
        Ok(())
    }
}

impl TablePolicy for Orders {}
impl EntityPolicy for Orders {}

/// Logs its hooks with the item name; refuses the name "bad".
struct Items {
    log: Log,
}

#[async_trait]
impl Repo for Items {
    type Entity = order_items::Entity;

    fn validate(&self, input: &ValidationInput<'_, order_items::Entity>, errors: &mut FieldErrors) {
        if matches!(&input.after.name, Set(name) if name == "bad") {
            errors.add("name", "invalid", "不正");
        }
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut order_items::ActiveModel,
        mode: WriteMode,
        before: Option<&order_items::Model>,
    ) -> Result<(), RepoError> {
        let name = match (&am.name, before) {
            (Set(name), _) => name.clone(),
            (_, Some(b)) => b.name.clone(),
            _ => String::new(),
        };
        self.log.push(format!("items:before_save:{mode:?}:{name}"));
        Ok(())
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        model: &order_items::Model,
        mode: WriteMode,
        _before: Option<&order_items::Model>,
    ) -> Result<(), RepoError> {
        self.log
            .push(format!("items:after_save:{mode:?}:{}", model.name));
        Ok(())
    }

    async fn after_save_commit(
        &self,
        _ctx: &Context,
        model: &order_items::Model,
        _mode: WriteMode,
    ) -> Result<(), RepoError> {
        self.log.push(format!("items:commit:{}", model.name));
        Ok(())
    }
}

impl TablePolicy for Items {}
impl EntityPolicy for Items {}

struct Observed {
    log: Log,
}

#[async_trait]
impl ChangeObserver for Observed {
    fn name(&self) -> &'static str {
        "observed"
    }

    async fn on_change(&self, _ctx: &Context, change: &Change<'_>) -> Result<(), RepoError> {
        self.log
            .push(format!("observe:{}:{}", change.table, change.kind.as_str()));
        Ok(())
    }
}

#[derive(Default)]
struct Setup {
    customer_in_rules: Option<i64>,
    unset_title: bool,
    retitle: Option<&'static str>,
    fail_after_save: bool,
}

/// The context, the hook log and the `modified` each order `after_save` received.
fn hooked_context(db: &DatabaseConnection, setup: Setup) -> (Context, Log, Stamps) {
    let log = Log::default();
    let stamps = Stamps::default();
    let mut r: Registry = registry();
    r.add(Tags::new());
    r.add(OrderTags);
    r.add(Items { log: log.clone() });
    r.add(Customers { log: log.clone() });
    r.add(Orders {
        log: log.clone(),
        stamps: stamps.clone(),
        setup,
    });
    r.observe(Observed { log: log.clone() });
    r.verify();
    (context(db, identity(ALL), r), log, stamps)
}

/// Records the SQL of every statement run from now on, by contexts made after this call.
fn record_sql(db: &mut DatabaseConnection) -> Log {
    let sql = Log::default();
    let seen = sql.clone();
    db.set_metric_callback(move |info| seen.push(info.statement.sql.clone()));
    sql
}

fn updates_of(sql: &[String], table: &str) -> usize {
    sql.iter()
        .filter(|q| q.starts_with("UPDATE") && q.contains(table))
        .count()
}

async fn insert_order(db: &DatabaseConnection, customer_id: i64, title: &str) -> orders::Model {
    orders::ActiveModel {
        customer_id: Set(customer_id),
        title: Set(title.to_string()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn insert_item(
    db: &DatabaseConnection,
    order_id: i64,
    name: &str,
    seq: i32,
) -> order_items::Model {
    order_items::ActiveModel {
        order_id: Set(order_id),
        name: Set(name.to_string()),
        seq: Set(seq),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn raw_order(db: &DatabaseConnection, id: i64) -> orders::Model {
    orders::Entity::find_by_id(id)
        .one(db)
        .await
        .unwrap()
        .unwrap()
}

async fn item_names(db: &DatabaseConnection, order_id: i64) -> Vec<String> {
    order_items::Entity::find()
        .filter(order_items::Column::OrderId.eq(order_id))
        .filter(order_items::Column::IsActive.eq(true))
        .order_by_asc(order_items::Column::Name)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.name)
        .collect()
}

fn order_id_only(id: i64) -> orders::ActiveModel {
    orders::ActiveModel {
        id: Unchanged(id),
        ..Default::default()
    }
}

fn renamed_item(id: i64, name: &str) -> order_items::ActiveModel {
    order_items::ActiveModel {
        id: Unchanged(id),
        name: Set(name.to_string()),
        ..Default::default()
    }
}

fn new_item(name: &str) -> order_items::ActiveModel {
    order_items::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    }
}

/// A customer with one order "o" and its items `names`, numbered as `Replace` numbers them.
async fn order_with_items(
    db: &DatabaseConnection,
    names: &[&str],
) -> (customers::Model, orders::Model, Vec<order_items::Model>) {
    let c = insert_customer(db, "c", true).await;
    let o = insert_order(db, c.id, "o").await;
    let mut items = Vec::new();
    for (seq, name) in (1..).zip(names) {
        items.push(insert_item(db, o.id, name, seq).await);
    }
    (c, o, items)
}

#[tokio::test]
async fn unchanged_patch_ignores_values_added_by_rules_without_associations() {
    let mut db = db().await;
    let (c, o, _) = order_with_items(&db, &[]).await;
    let other = insert_customer(&db, "other", true).await;
    let sql = record_sql(&mut db);
    let (ctx, log, _) = hooked_context(
        &db,
        Setup {
            customer_in_rules: Some(other.id),
            ..Setup::default()
        },
    );
    let repo = ctx.repo::<Orders>();
    let body = json!({
        "data": {"title": o.title, "customer_id": c.id},
        "modified": o.modified.to_rfc3339(),
    });
    let patch = repo.patch(Some(o.id), &body).await.unwrap();
    let saved = repo.save_patch(patch).await.unwrap();
    assert_eq!(saved, o);
    assert_eq!(raw_order(&db, o.id).await, o);
    assert_eq!(updates_of(&sql.take(), "orders"), 0);
    assert!(log.take().is_empty());
}

#[tokio::test]
async fn unchanged_patch_checks_the_lock_before_comparing_values() {
    let db = db().await;
    let (_, o, _) = order_with_items(&db, &[]).await;
    let (ctx, log, _) = hooked_context(&db, Setup::default());
    let repo = ctx.repo::<Orders>();
    let body = json!({
        "data": {"title": o.title},
        "modified": (o.modified - chrono::Duration::seconds(1)).to_rfc3339(),
    });
    let patch = repo.patch(Some(o.id), &body).await.unwrap();
    let result = repo.save_patch(patch).await;
    assert!(
        matches!(result, Err(PatchError::Conflict { .. })),
        "{result:?}"
    );
    assert!(log.take().is_empty());
}

#[tokio::test]
async fn unchanged_patch_columns_are_omitted_from_a_partial_update() {
    let mut db = db().await;
    let (c, o, _) = order_with_items(&db, &[]).await;
    let sql = record_sql(&mut db);
    let (ctx, log, _) = hooked_context(&db, Setup::default());
    let repo = ctx.repo::<Orders>();
    let body = json!({
        "data": {"title": "changed", "customer_id": c.id},
        "modified": o.modified.to_rfc3339(),
    });
    let patch = repo.patch(Some(o.id), &body).await.unwrap();
    let saved = repo.save_patch(patch).await.unwrap();
    let statements = sql.take();
    assert_eq!(updates_of(&statements, "orders"), 1);
    let update = statements.iter().find(|q| q.starts_with("UPDATE")).unwrap();
    let assignments = update.split(" WHERE ").next().unwrap();
    assert!(assignments.contains("title"), "{update}");
    assert!(!assignments.contains("customer_id"), "{update}");
    assert_eq!(saved.title, "changed");
    assert!(saved.modified > o.modified);
    assert!(log.take().contains(&"observe:orders:edit".to_string()));
}

#[tokio::test]
async fn saving_only_the_order_keeps_its_items_and_runs_no_item_hooks() {
    let db = db().await;
    let (_, o, _) = order_with_items(&db, &["a", "b"]).await;
    let (ctx, log, _) = hooked_context(&db, Setup::default());
    let repo = ctx.repo::<Orders>();

    repo.save(orders::ActiveModel {
        title: Set("saved".to_string()),
        ..order_id_only(o.id)
    })
    .await
    .unwrap();
    repo.update(
        o.id,
        orders::ActiveModel {
            title: Set("updated".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let saved = raw_order(&db, o.id).await;
    let body = json!({
        "data": {"title": "patched"},
        "modified": saved.modified.to_rfc3339(),
    });
    let patch = repo.patch(Some(o.id), &body).await.unwrap();
    repo.save_patch(patch).await.unwrap();

    let entries = log.take();
    assert!(
        entries.iter().all(|e| !e.starts_with("items:")),
        "{entries:?}"
    );
    assert_eq!(
        entries
            .iter()
            .filter(|e| e.starts_with("orders:after_save:Edit:a,b"))
            .count(),
        3,
        "{entries:?}"
    );
    assert_eq!(item_names(&db, o.id).await, ["a", "b"]);
    assert_eq!(raw_order(&db, o.id).await.title, "patched");
}

#[tokio::test]
async fn association_operations_run_no_order_save_hooks_and_touch_it() {
    let db = db().await;
    let (_, o, items) = order_with_items(&db, &["a", "b"]).await;
    let tag = insert_tag(&db, "t1", true).await;
    let (ctx, log, stamps) = hooked_context(&db, Setup::default());
    let repo = ctx.repo::<Orders>();

    repo.belongs_to_many(Orders::TAGS, o.id)
        .attach(vec![tag.id])
        .await
        .unwrap();
    repo.belongs_to_many(Orders::TAGS, o.id)
        .sync(vec![])
        .await
        .unwrap();
    let mut edit = repo.edit_relations(o.id, None).await.unwrap();
    let mut item_rows = edit.has_many(Orders::ITEMS);
    item_rows.delete(items[1].id).await.unwrap();
    item_rows
        .append(vec![
            Child::Update(items[0].id, renamed_item(items[0].id, "a2")),
            Child::Insert(new_item("c")),
        ])
        .await
        .unwrap();
    edit.finish().await.unwrap();

    let entries = log.take();
    assert!(
        entries.iter().all(|e| !e.starts_with("orders:")),
        "{entries:?}"
    );
    assert!(entries.contains(&"items:after_save:Add:c".to_string()));
    assert!(entries.contains(&"items:after_save:Edit:a2".to_string()));
    assert!(stamps.lock().unwrap().is_empty());
    assert_eq!(item_names(&db, o.id).await, ["a2", "c"]);
    assert!(raw_order(&db, o.id).await.modified > past());
}

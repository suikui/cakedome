//! When and in what order a row's save hooks run when it is saved with its associations.

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, ManyToManyOf};
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::observer::{Change, ChangeObserver};
use cakedome::patch::{PatchError, Patching};
use cakedome::policy::{EntityPolicy, TablePolicy};
use cakedome::registry::{Registry, RepoConfig, SaveStrategy};
use cakedome::repo::{DefaultRepo, Nested, Repo, RepoError};
use cakedome::validate::{ValidationInput, Warning};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, SecondsFormat, Utc};
use sea_orm::ActiveValue::{NotSet, Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, IntoActiveModel, QueryFilter,
    QueryOrder,
};
use serde_json::json;

use crate::common::registry;
use crate::entities::{customers, master_tags, order_items, orders, setting_order_tags};
use crate::support::{Log, context, db, identity, insert_customer, insert_tag, past, raw_customer};

type Tags = DefaultRepo<master_tags::Entity>;
type OrderTags = DefaultRepo<setting_order_tags::Entity>;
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
    const ORDERS: HasManyOf<Self, Orders> =
        HasManyOf::new("orders", orders::Column::CustomerId).save(SaveStrategy::Replace);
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
        BelongsToOf::new("customer", orders::Column::CustomerId).save();
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId)
        .save(SaveStrategy::Replace)
        .dependent(true);
    const TAGS: ManyToManyOf<Self, OrderTags, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    )
    .save(SaveStrategy::Replace);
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
    r.add(OrderTags::new());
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
async fn editing_the_order_and_an_item_runs_the_order_after_save_after_the_items() {
    let mut db = db().await;
    let (_, o, items) = order_with_items(&db, &["a", "b"]).await;
    let sql = record_sql(&mut db);
    let (ctx, log, stamps) = hooked_context(&db, Setup::default());

    let saved = ctx
        .repo::<Orders>()
        .save_with(orders::ActiveModel {
            id: Unchanged(o.id),
            title: Set("o2".to_string()),
            ..Default::default()
        })
        .replace(
            Orders::ITEMS,
            vec![
                renamed_item(items[0].id, "a2"),
                order_items::ActiveModel {
                    id: Unchanged(items[1].id),
                    ..Default::default()
                },
            ],
        )
        .save()
        .await
        .unwrap();

    let sql = sql.take();
    let stored = raw_order(&db, o.id).await;
    assert_eq!(
        log.take(),
        [
            "orders:before_save:Edit",
            "items:before_save:Edit:a2",
            "items:after_save:Edit:a2",
            "observe:order_items:edit",
            "orders:after_save:Edit:a2,b",
            "observe:orders:edit",
            "items:commit:a2",
            "orders:commit",
        ]
    );
    assert_eq!(updates_of(&sql, "orders"), 1, "{sql:#?}");
    assert_eq!(stored.title, "o2");
    assert_eq!(saved.modified, stored.modified);
    assert_eq!(*stamps.lock().unwrap(), [stored.modified]);
}

#[tokio::test]
async fn changing_only_an_item_runs_the_order_hooks_once_and_touches_it() {
    let mut db = db().await;
    let (_, o, items) = order_with_items(&db, &["a"]).await;
    let sql = record_sql(&mut db);
    let (ctx, log, stamps) = hooked_context(&db, Setup::default());

    let saved = ctx
        .repo::<Orders>()
        .save_with(order_id_only(o.id))
        .replace(Orders::ITEMS, vec![renamed_item(items[0].id, "a2")])
        .if_unmodified(o.modified)
        .save()
        .await
        .unwrap();

    let sql = sql.take();
    let stored = raw_order(&db, o.id).await;
    assert_eq!(
        log.take(),
        [
            "orders:before_save:Edit",
            "items:before_save:Edit:a2",
            "items:after_save:Edit:a2",
            "observe:order_items:edit",
            "orders:after_save:Edit:a2",
            "items:commit:a2",
            "orders:commit",
        ],
        "touching the order is not an observed change"
    );
    assert_eq!(updates_of(&sql, "orders"), 1, "{sql:#?}");
    assert!(stored.modified > past());
    assert_eq!(saved.modified, stored.modified);
    assert_eq!(*stamps.lock().unwrap(), [stored.modified]);
}

#[tokio::test]
async fn resending_the_same_items_runs_the_order_hooks_without_writing() {
    let mut db = db().await;
    let (_, o, items) = order_with_items(&db, &["a"]).await;
    let sql = record_sql(&mut db);
    let (ctx, log, stamps) = hooked_context(&db, Setup::default());

    let saved = ctx
        .repo::<Orders>()
        .save_with(order_id_only(o.id))
        .replace(Orders::ITEMS, vec![renamed_item(items[0].id, "a")])
        .save()
        .await
        .unwrap();

    let sql = sql.take();
    assert_eq!(
        log.take(),
        [
            "orders:before_save:Edit",
            "orders:after_save:Edit:a",
            "orders:commit",
        ]
    );
    assert_eq!(updates_of(&sql, ""), 0, "{sql:#?}");
    assert_eq!(saved.modified, past());
    assert_eq!(*stamps.lock().unwrap(), [past()]);
}

#[tokio::test]
async fn unsetting_an_unchanged_column_does_not_write_the_order() {
    let mut db = db().await;
    let (_, o, items) = order_with_items(&db, &["a"]).await;
    let sql = record_sql(&mut db);
    let (ctx, log, _) = hooked_context(
        &db,
        Setup {
            unset_title: true,
            ..Setup::default()
        },
    );

    let saved = ctx
        .repo::<Orders>()
        .save_with(o.clone().into_active_model())
        .replace(Orders::ITEMS, vec![renamed_item(items[0].id, "a")])
        .save()
        .await
        .unwrap();

    let statements = sql.take();
    assert_eq!(updates_of(&statements, "orders"), 0, "{statements:#?}");
    assert_eq!(saved, o);
    assert_eq!(raw_order(&db, o.id).await, o);
    assert_eq!(
        log.take(),
        [
            "orders:before_save:Edit",
            "orders:after_save:Edit:a",
            "orders:commit"
        ]
    );
}

#[tokio::test]
async fn an_order_before_rules_value_is_written_when_only_items_change() {
    let mut db = db().await;
    let (_, o, items) = order_with_items(&db, &["a"]).await;
    let other = insert_customer(&db, "other", true).await;
    let sql = record_sql(&mut db);
    let (ctx, log, stamps) = hooked_context(
        &db,
        Setup {
            customer_in_rules: Some(other.id),
            ..Setup::default()
        },
    );

    let saved = ctx
        .repo::<Orders>()
        .save_with(order_id_only(o.id))
        .replace(Orders::ITEMS, vec![renamed_item(items[0].id, "a2")])
        .save()
        .await
        .unwrap();

    let statements = sql.take();
    let stored = raw_order(&db, o.id).await;
    let entries = log.take();
    assert!(
        entries.contains(&"observe:orders:edit".to_string()),
        "{entries:?}"
    );
    assert_eq!(updates_of(&statements, "orders"), 1, "{statements:#?}");
    assert_eq!(stored.customer_id, other.id);
    assert!(stored.modified > past());
    assert_eq!(saved, stored);
    assert_eq!(*stamps.lock().unwrap(), [stored.modified]);
}

#[tokio::test]
async fn hook_values_equal_to_the_current_row_are_not_written() {
    let mut db = db().await;
    let (c, o, items) = order_with_items(&db, &["a"]).await;
    let sql = record_sql(&mut db);
    let (ctx, log, stamps) = hooked_context(
        &db,
        Setup {
            customer_in_rules: Some(c.id),
            retitle: Some("o"),
            ..Setup::default()
        },
    );

    let saved = ctx
        .repo::<Orders>()
        .save_with(order_id_only(o.id))
        .replace(Orders::ITEMS, vec![renamed_item(items[0].id, "a2")])
        .save()
        .await
        .unwrap();

    let statements = sql.take();
    let stored = raw_order(&db, o.id).await;
    let entries = log.take();
    assert!(
        entries.iter().all(|e| !e.starts_with("observe:orders")),
        "only touched: {entries:?}"
    );
    assert_eq!(updates_of(&statements, "orders"), 1, "{statements:#?}");
    assert_eq!((stored.customer_id, stored.title.as_str()), (c.id, "o"));
    assert!(stored.modified > past());
    assert_eq!(saved.modified, stored.modified);
    assert_eq!(*stamps.lock().unwrap(), [stored.modified]);
}

#[tokio::test]
async fn an_empty_list_of_items_counts_as_an_association() {
    let db = db().await;
    let (_, o, _) = order_with_items(&db, &["a"]).await;
    let (ctx, log, _) = hooked_context(&db, Setup::default());

    ctx.repo::<Orders>()
        .save_with(order_id_only(o.id))
        .replace(Orders::ITEMS, vec![])
        .save()
        .await
        .unwrap();

    assert_eq!(
        log.take(),
        [
            "orders:before_save:Edit",
            "observe:order_items:delete",
            "orders:after_save:Edit:",
            "orders:commit",
        ]
    );
    assert!(item_names(&db, o.id).await.is_empty());
    assert!(raw_order(&db, o.id).await.modified > past());
}

#[tokio::test]
async fn saving_the_order_without_columns_or_associations_runs_no_hooks() {
    let mut db = db().await;
    let (_, o, _) = order_with_items(&db, &["a"]).await;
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
    repo.save_with(order_id_only(o.id)).save().await.unwrap();
    repo.save(order_id_only(o.id)).await.unwrap();

    let sql = sql.take();
    assert_eq!(log.take(), Vec::<String>::new());
    assert_eq!(updates_of(&sql, ""), 0, "{sql:#?}");
    assert_eq!(raw_order(&db, o.id).await, o);
}

#[tokio::test]
async fn link_unlink_and_replace_run_no_order_hooks() {
    let db = db().await;
    let (_, o, items) = order_with_items(&db, &["a", "b"]).await;
    let tag = insert_tag(&db, "t1", true).await;
    let (ctx, log, stamps) = hooked_context(&db, Setup::default());
    let repo = ctx.repo::<Orders>();

    repo.link(Orders::TAGS, &o, vec![tag.id]).await.unwrap();
    repo.replace_links(Orders::TAGS, &o, vec![]).await.unwrap();
    repo.link(Orders::ITEMS, &o, vec![new_item("c")])
        .await
        .unwrap();
    repo.unlink(Orders::ITEMS, &o, vec![items[1].id])
        .await
        .unwrap();
    repo.replace(Orders::ITEMS, &o, vec![renamed_item(items[0].id, "a2")])
        .await
        .unwrap();

    let entries = log.take();
    assert!(
        entries.iter().all(|e| !e.starts_with("orders:")),
        "{entries:?}"
    );
    assert!(entries.contains(&"items:after_save:Add:c".to_string()));
    assert!(entries.contains(&"items:after_save:Edit:a2".to_string()));
    assert!(stamps.lock().unwrap().is_empty());
    assert_eq!(item_names(&db, o.id).await, ["a2"]);
    assert!(raw_order(&db, o.id).await.modified > past());
}

#[tokio::test]
async fn an_order_before_save_that_sets_a_column_writes_it_instead_of_touching() {
    let mut db = db().await;
    let (_, o, items) = order_with_items(&db, &["a"]).await;
    let sql = record_sql(&mut db);
    let (ctx, log, stamps) = hooked_context(
        &db,
        Setup {
            retitle: Some("by hook"),
            ..Setup::default()
        },
    );

    let saved = ctx
        .repo::<Orders>()
        .save_with(order_id_only(o.id))
        .replace(Orders::ITEMS, vec![renamed_item(items[0].id, "a2")])
        .save()
        .await
        .unwrap();

    let sql = sql.take();
    let stored = raw_order(&db, o.id).await;
    assert_eq!(
        log.take(),
        [
            "orders:before_save:Edit",
            "items:before_save:Edit:a2",
            "items:after_save:Edit:a2",
            "observe:order_items:edit",
            "orders:after_save:Edit:a2",
            "observe:orders:edit",
            "items:commit:a2",
            "orders:commit",
        ]
    );
    assert_eq!(updates_of(&sql, "orders"), 1, "{sql:#?}");
    assert_eq!(stored.title, "by hook");
    assert!(stored.modified > past());
    assert_eq!(saved, stored);
    assert_eq!(*stamps.lock().unwrap(), [stored.modified]);
}

#[tokio::test]
async fn an_item_error_skips_the_order_after_save_and_writes_nothing() {
    let db = db().await;
    let (_, o, items) = order_with_items(&db, &["a"]).await;
    let (ctx, log, stamps) = hooked_context(&db, Setup::default());

    let res = ctx
        .repo::<Orders>()
        .save_with(orders::ActiveModel {
            id: Unchanged(o.id),
            title: Set("o2".to_string()),
            ..Default::default()
        })
        .replace(
            Orders::ITEMS,
            vec![renamed_item(items[0].id, "a2"), new_item("bad")],
        )
        .save()
        .await;

    assert!(matches!(res, Err(RepoError::Validation(_))), "{res:?}");
    let entries = log.take();
    assert_eq!(
        entries.first().map(String::as_str),
        Some("orders:before_save:Edit")
    );
    assert!(
        entries
            .iter()
            .all(|e| !e.starts_with("orders:after_save") && !e.contains("commit")),
        "{entries:?}"
    );
    assert!(stamps.lock().unwrap().is_empty());
    let stored = raw_order(&db, o.id).await;
    assert_eq!((stored.title.as_str(), stored.modified), ("o", past()));
    assert_eq!(item_names(&db, o.id).await, ["a"]);
}

#[tokio::test]
async fn an_order_after_save_error_rolls_back_the_items() {
    let db = db().await;
    let (_, o, items) = order_with_items(&db, &["a"]).await;
    let (ctx, log, _) = hooked_context(
        &db,
        Setup {
            fail_after_save: true,
            ..Setup::default()
        },
    );

    let res = ctx
        .repo::<Orders>()
        .save_with(order_id_only(o.id))
        .replace(
            Orders::ITEMS,
            vec![renamed_item(items[0].id, "a2"), new_item("c")],
        )
        .save()
        .await;

    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    let entries = log.take();
    assert!(
        entries.contains(&"orders:after_save:Edit:a2,c".to_string()),
        "{entries:?}"
    );
    assert!(entries.iter().all(|e| !e.contains("commit")), "{entries:?}");
    assert_eq!(raw_order(&db, o.id).await.modified, past());
    assert_eq!(item_names(&db, o.id).await, ["a"]);
}

#[tokio::test]
async fn adding_an_order_with_items_runs_the_order_after_save_last() {
    let db = db().await;
    let c = insert_customer(&db, "c", true).await;
    let (ctx, log, _) = hooked_context(&db, Setup::default());

    let saved = ctx
        .repo::<Orders>()
        .save_with(orders::ActiveModel {
            customer_id: Set(c.id),
            title: Set("new".to_string()),
            ..Default::default()
        })
        .replace(Orders::ITEMS, vec![new_item("a")])
        .save()
        .await
        .unwrap();

    assert_eq!(
        log.take(),
        [
            "orders:before_save:Add",
            "items:before_save:Add:a",
            "items:after_save:Add:a",
            "observe:order_items:add",
            "orders:after_save:Add:a",
            "observe:orders:add",
            "items:commit:a",
            "orders:commit",
        ]
    );
    assert_eq!(item_names(&db, saved.id).await, ["a"]);
}

#[tokio::test]
async fn nested_rows_run_their_after_save_after_their_children() {
    let db = db().await;
    let (c, o, items) = order_with_items(&db, &["a"]).await;
    let (ctx, log, _) = hooked_context(&db, Setup::default());

    ctx.repo::<Customers>()
        .save_with(customers::ActiveModel {
            id: Unchanged(c.id),
            name: Set("c2".to_string()),
            ..Default::default()
        })
        .replace_nested(
            Customers::ORDERS,
            vec![
                Nested::new(order_id_only(o.id))
                    .replace(Orders::ITEMS, vec![renamed_item(items[0].id, "a2")]),
            ],
        )
        .save()
        .await
        .unwrap();

    assert_eq!(
        log.take(),
        [
            "customers:before_save:Edit",
            "orders:before_save:Edit",
            "items:before_save:Edit:a2",
            "items:after_save:Edit:a2",
            "observe:order_items:edit",
            "orders:after_save:Edit:a2",
            "customers:after_save:Edit",
            "observe:customers:edit",
            "items:commit:a2",
            "orders:commit",
            "customers:commit",
        ]
    );
    assert!(raw_order(&db, o.id).await.modified > past());
}

#[tokio::test]
async fn a_child_written_only_by_its_before_save_advances_the_parent() {
    let db = db().await;
    let (c, o, items) = order_with_items(&db, &["a"]).await;
    let (ctx, log, _) = hooked_context(
        &db,
        Setup {
            retitle: Some("by hook"),
            ..Setup::default()
        },
    );

    ctx.repo::<Customers>()
        .save_with(customers::ActiveModel {
            id: Unchanged(c.id),
            ..Default::default()
        })
        .replace_nested(
            Customers::ORDERS,
            vec![
                Nested::new(order_id_only(o.id))
                    .replace(Orders::ITEMS, vec![renamed_item(items[0].id, "a")]),
            ],
        )
        .save()
        .await
        .unwrap();

    assert_eq!(
        log.take(),
        [
            "customers:before_save:Edit",
            "orders:before_save:Edit",
            "orders:after_save:Edit:a",
            "observe:orders:edit",
            "customers:after_save:Edit",
            "orders:commit",
            "customers:commit",
        ]
    );
    assert_eq!(raw_order(&db, o.id).await.title, "by hook");
    assert!(raw_customer(&db, c.id).await.unwrap().modified > past());
}

#[tokio::test]
async fn a_customer_saved_through_the_order_is_saved_before_the_order_hooks() {
    let db = db().await;
    let (c, o, _) = order_with_items(&db, &["a"]).await;
    let (ctx, log, _) = hooked_context(&db, Setup::default());

    ctx.repo::<Orders>()
        .save_with(order_id_only(o.id))
        .belongs_to(
            Orders::CUSTOMER,
            customers::ActiveModel {
                id: Unchanged(c.id),
                name: Set("c2".to_string()),
                ..Default::default()
            },
        )
        .save()
        .await
        .unwrap();

    assert_eq!(
        log.take(),
        [
            "customers:before_save:Edit",
            "customers:after_save:Edit",
            "observe:customers:edit",
            "orders:before_save:Edit",
            "orders:after_save:Edit:a",
            "observe:orders:edit",
            "customers:commit",
            "orders:commit",
        ]
    );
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
async fn unchanged_patch_writes_neither_the_order_nor_its_belongs_to_target() {
    let mut db = db().await;
    let (c, o, _) = order_with_items(&db, &[]).await;
    let sql = record_sql(&mut db);
    let (ctx, log, _) = hooked_context(&db, Setup::default());
    let repo = ctx.repo::<Orders>();
    let body = json!({
        "data": {"customer": {"id": c.id, "name": c.name, "email": null}},
        "modified": o.modified.to_rfc3339(),
    });
    let patch = repo.patch(Some(o.id), &body).await.unwrap();
    let saved = repo.save_patch(patch).await.unwrap();
    let statements = sql.take();
    assert_eq!(updates_of(&statements, "customers"), 0);
    assert_eq!(updates_of(&statements, "orders"), 0);
    assert_eq!(saved, o);
    assert_eq!(raw_customer(&db, c.id).await, Some(c));
    assert_eq!(
        log.take(),
        [
            "orders:before_save:Edit",
            "orders:after_save:Edit:",
            "orders:commit"
        ]
    );
}

#[tokio::test]
async fn unchanged_patch_columns_and_a_changed_item_only_touch_the_order() {
    let db = db().await;
    let (_, o, items) = order_with_items(&db, &["a"]).await;
    let (ctx, log, _) = hooked_context(&db, Setup::default());
    let repo = ctx.repo::<Orders>();
    let body = json!({
        "data": {"title": o.title, "items": [{"id": items[0].id, "name": "a2"}]},
        "modified": o.modified.to_rfc3339(),
    });
    let patch = repo.patch(Some(o.id), &body).await.unwrap();
    let saved = repo.save_patch(patch).await.unwrap();
    assert_eq!(item_names(&db, o.id).await, ["a2"]);
    assert!(saved.modified > o.modified);
    let entries = log.take();
    assert!(entries.contains(&"orders:after_save:Edit:a2".to_string()));
    assert!(!entries.contains(&"observe:orders:edit".to_string()));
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
async fn explicit_sets_of_the_same_value_still_write_in_save_and_save_with() {
    let mut db = db().await;
    let (_, o, _) = order_with_items(&db, &[]).await;
    let sql = record_sql(&mut db);
    let (ctx, log, _) = hooked_context(&db, Setup::default());
    let repo = ctx.repo::<Orders>();
    let am = orders::ActiveModel {
        title: Set(o.title.clone()),
        ..order_id_only(o.id)
    };
    repo.save(am.clone()).await.unwrap();
    repo.save_with(am).save().await.unwrap();
    assert_eq!(updates_of(&sql.take(), "orders"), 2);
    assert_eq!(
        log.take()
            .iter()
            .filter(|e| *e == "observe:orders:edit")
            .count(),
        2
    );
}

#[tokio::test]
async fn an_items_only_patch_checks_order_warnings_before_running_save_hooks() {
    let db = db().await;
    let (_, o, items) = order_with_items(&db, &["a"]).await;
    let other = insert_customer(&db, "other", true).await;
    let (ctx, log, _) = hooked_context(
        &db,
        Setup {
            customer_in_rules: Some(other.id),
            retitle: Some("by hook"),
            ..Setup::default()
        },
    );
    let repo = ctx.repo::<Orders>();
    let mut body = json!({
        "data": {"items": [{"id": items[0].id, "name": "a2"}]},
        "modified": o.modified.to_rfc3339_opts(SecondsFormat::Micros, true),
    });
    let patch = repo.patch(Some(o.id), &body).await.unwrap();
    let result = repo.save_patch(patch).await;
    assert!(
        matches!(&result, Err(PatchError::Warnings(w)) if w.len() == 1 && w[0].key == "customer_id.confirm"),
        "{result:?}"
    );
    assert!(log.take().is_empty());
    assert_eq!(raw_order(&db, o.id).await, o);
    assert_eq!(item_names(&db, o.id).await, ["a"]);

    body["acceptWarnings"] = json!(["customer_id.confirm"]);
    let patch = repo.patch(Some(o.id), &body).await.unwrap();
    let saved = repo.save_patch(patch).await.unwrap();
    assert_eq!(saved.customer_id, other.id);
    assert_eq!(saved.title, "by hook");
    assert_eq!(raw_order(&db, o.id).await, saved);
    assert_eq!(item_names(&db, o.id).await, ["a2"]);
}

#[tokio::test]
async fn save_patch_with_only_items_runs_the_order_hooks_like_save_with() {
    let db = db().await;
    let (_, o, items) = order_with_items(&db, &["a"]).await;
    let (ctx, log, stamps) = hooked_context(&db, Setup::default());
    let repo = ctx.repo::<Orders>();
    let body = json!({
        "data": {"items": [{"id": items[0].id, "name": "a2"}]},
        "modified": o.modified.to_rfc3339_opts(SecondsFormat::Micros, true),
    });

    let patch = repo.patch(Some(o.id), &body).await.unwrap();
    let saved = repo.save_patch(patch).await.unwrap();

    let stored = raw_order(&db, o.id).await;
    assert_eq!(
        log.take(),
        [
            "orders:before_save:Edit",
            "items:before_save:Edit:a2",
            "items:after_save:Edit:a2",
            "observe:order_items:edit",
            "orders:after_save:Edit:a2",
            "items:commit:a2",
            "orders:commit",
        ]
    );
    assert!(stored.modified > past());
    assert_eq!(saved.modified, stored.modified);
    assert_eq!(*stamps.lock().unwrap(), [stored.modified]);
}

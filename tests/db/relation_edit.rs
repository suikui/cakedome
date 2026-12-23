//! Explicit association operations on one parent: hasMany `insert` and `update` and many-to-many
//! `attach`, each in its own transaction or together in the caller's.

use crate::common::Conventions;
use crate::common::PlainDome;
use std::time::Duration;

use cakedome::Context;
use cakedome::association::{HasManyOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::observer::{Change, ChangeObserver};
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use cakedome::validate::ValidationInput;
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder,
};
use tokio::time::timeout;

use crate::common::registry;
use crate::entities::{
    customer_notes, customers, master_tags, order_items, orders, setting_order_tags,
};
use crate::support::{Log, context, db, insert_customer, insert_tag, past, user};

type Notes = PlainDome<customer_notes::Entity>;

/// Logs its save hooks; `before_save` refuses to edit an order titled "locked".
struct Orders {
    log: Log,
}

fn not_a() -> Condition {
    Condition::all().add(order_items::Column::Name.ne("a"))
}

impl Orders {
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, OrderTags, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
    const PENDING: HasManyOf<Self, Items> =
        HasManyOf::new("pending", order_items::Column::OrderId).filter(not_a);
}

#[async_trait]
impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::ITEMS)
            .association(Self::TAGS)
            .association(Self::PENDING)
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        _am: &mut orders::ActiveModel,
        _mode: WriteMode,
        before: Option<&orders::Model>,
    ) -> Result<(), RepoError> {
        if before.is_some_and(|order| order.title == "locked") {
            return Err(RepoError::Forbidden);
        }
        self.log.push("order:before_save");
        Ok(())
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        _model: &orders::Model,
        _mode: WriteMode,
        _before: Option<&orders::Model>,
    ) -> Result<(), RepoError> {
        self.log.push("order:after_save");
        Ok(())
    }
}

/// `validate` refuses the name "ng". `before_save` reads the parent order through the hook's
/// Context and logs it.
struct Items {
    log: Log,
}

#[async_trait]
impl Dome for Items {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

    fn validate(&self, input: &ValidationInput<'_, order_items::Entity>, errors: &mut FieldErrors) {
        if matches!(&input.after.name, Set(name) if name == "ng") {
            errors.add("name", "ng", "使えない名前");
        }
    }

    async fn before_save(
        &self,
        ctx: &Context,
        am: &mut order_items::ActiveModel,
        mode: WriteMode,
        before: Option<&order_items::Model>,
    ) -> Result<(), RepoError> {
        let order_id = match (&am.order_id, before) {
            (Set(id), _) => *id,
            (_, Some(b)) => b.order_id,
            _ => return Ok(()),
        };
        let order = ctx.repo::<Orders>().get(order_id).await?;
        let name = match &am.name {
            Set(n) => n.clone(),
            _ => before.map(|b| b.name.clone()).unwrap_or_default(),
        };
        let mode = match mode {
            WriteMode::Add => "add",
            WriteMode::Edit => "edit",
        };
        self.log.push(format!("item:{mode}:{name}:{}", order.title));
        Ok(())
    }
}

/// Gives a new pair the position 0 unless one is sent, as an application default.
pub(crate) struct OrderTags;

#[async_trait]
impl Dome for OrderTags {
    type Entity = setting_order_tags::Entity;

    crate::common::can_by_user!();

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut setting_order_tags::ActiveModel,
        mode: WriteMode,
        _before: Option<&setting_order_tags::Model>,
    ) -> Result<(), RepoError> {
        if mode == WriteMode::Add && matches!(am.seq, NotSet) {
            am.seq = Set(0);
        }
        Ok(())
    }
}

struct Tags;

impl Tags {
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::TagId);
}

impl Dome for Tags {
    type Entity = master_tags::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, master_tags::Entity>) -> DomeConfig<'_, master_tags::Entity> {
        e.conventions().association(Self::ITEMS)
    }
}

/// Notes bound to `customers.account_no`.
struct Customers;

impl Customers {
    const NOTES: HasManyOf<Self, Notes, i64> =
        HasManyOf::new("notes", customer_notes::Column::CustomerId)
            .binding_key(customers::Column::AccountNo);
}

impl Dome for Customers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.conventions().association(Self::NOTES)
    }
}

/// Records `table:kind` of each change.
pub(crate) struct Changes(pub(crate) Log);

#[async_trait]
impl ChangeObserver for Changes {
    fn name(&self) -> &'static str {
        "changes"
    }

    async fn on_change(&self, _ctx: &Context, change: &Change<'_>) -> Result<(), RepoError> {
        self.0
            .push(format!("{}:{}", change.table, change.kind.as_str()));
        Ok(())
    }
}

const ALL: &[&str] = &[
    "entity.orders.*",
    "entity.order_items.*",
    "entity.setting_order_tags.*",
    "entity.master_tags.*",
    "entity.customers.*",
    "entity.customer_notes.*",
];

struct Logs {
    hooks: Log,
    changes: Log,
}

fn edit_registry() -> (Registry, Logs) {
    let hooks = Log::default();
    let changes = Log::default();
    let mut r = registry();
    r.add(Orders { log: hooks.clone() });
    r.add(Items { log: hooks.clone() }).conventions();
    r.add(OrderTags).conventions();
    r.add(Tags);
    r.add(Customers);
    r.add(Notes::new()).conventions();
    r.observe(Changes(changes.clone()));
    r.verify();
    (r, Logs { hooks, changes })
}

fn edit_context(db: &DatabaseConnection, patterns: &[&str]) -> (Context, Logs) {
    let (r, logs) = edit_registry();
    (context(db, user(patterns), r), logs)
}

pub(crate) async fn insert_order(db: &DatabaseConnection, title: &str) -> orders::Model {
    let customer = insert_customer(db, "顧客", true).await;
    orders::ActiveModel {
        customer_id: Set(customer.id),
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

pub(crate) async fn insert_item(
    db: &DatabaseConnection,
    order_id: i64,
    name: &str,
    active: bool,
) -> order_items::Model {
    order_items::ActiveModel {
        order_id: Set(order_id),
        name: Set(name.to_string()),
        seq: Set(1),
        is_active: Set(active),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

pub(crate) async fn insert_pair(
    db: &DatabaseConnection,
    order_id: i64,
    tag_id: i64,
    note: &str,
) -> setting_order_tags::Model {
    setting_order_tags::ActiveModel {
        order_id: Set(order_id),
        tag_id: Set(tag_id),
        seq: Set(7),
        note: Set(Some(note.to_string())),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

pub(crate) fn item(name: &str) -> order_items::ActiveModel {
    order_items::ActiveModel {
        name: Set(name.to_string()),
        seq: Set(1),
        ..Default::default()
    }
}

pub(crate) fn rename(name: &str) -> order_items::ActiveModel {
    order_items::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    }
}

pub(crate) async fn raw_order(db: &DatabaseConnection, id: i64) -> orders::Model {
    orders::Entity::find_by_id(id)
        .one(db)
        .await
        .unwrap()
        .unwrap()
}

pub(crate) async fn items_of(db: &DatabaseConnection, order_id: i64) -> Vec<order_items::Model> {
    order_items::Entity::find()
        .filter(order_items::Column::OrderId.eq(order_id))
        .order_by_asc(order_items::Column::Id)
        .all(db)
        .await
        .unwrap()
}

pub(crate) async fn pairs_of(
    db: &DatabaseConnection,
    order_id: i64,
) -> Vec<(i64, i32, Option<String>)> {
    setting_order_tags::Entity::find()
        .filter(setting_order_tags::Column::OrderId.eq(order_id))
        .order_by_asc(setting_order_tags::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|p| (p.tag_id, p.seq, p.note))
        .collect()
}

/// Records the SQL of every statement run from now on, by contexts made after this call.
pub(crate) fn record_sql(db: &mut DatabaseConnection) -> Log {
    let sql = Log::default();
    let seen = sql.clone();
    db.set_metric_callback(move |info| seen.push(info.statement.sql.clone()));
    sql
}

pub(crate) fn writes(sql: &[String]) -> Vec<&String> {
    sql.iter()
        .filter(|q| {
            ["INSERT", "UPDATE", "DELETE"]
                .iter()
                .any(|v| q.starts_with(v))
        })
        .collect()
}

fn count(sql: &[String], verb: &str, table: &str) -> usize {
    let quoted = [format!("\"{table}\""), format!("`{table}`")];
    sql.iter()
        .filter(|q| q.starts_with(verb) && quoted.iter().any(|t| q.contains(t.as_str())))
        .count()
}

pub(crate) fn codes(
    result: Result<impl std::fmt::Debug, RepoError>,
) -> Vec<(String, &'static str)> {
    match result {
        Err(RepoError::Validation(errors)) => {
            let mut codes: Vec<(String, &'static str)> = errors
                .0
                .iter()
                .flat_map(|(key, list)| list.iter().map(move |e| (key.clone(), e.code)))
                .collect();
            codes.sort();
            codes
        }
        other => panic!("expected Validation: {other:?}"),
    }
}

/// The `(index, field, code)` of each error of an input.
pub(crate) type InputErrors = Vec<(usize, Option<String>, &'static str)>;

/// The association and the errors of an `IndexedValidation`, sorted.
pub(crate) fn indexed(
    result: Result<impl std::fmt::Debug, RepoError>,
) -> (&'static str, InputErrors) {
    match result {
        Err(RepoError::IndexedValidation {
            association,
            errors,
        }) => {
            let mut codes: InputErrors = errors
                .into_iter()
                .map(|e| (e.index, e.field, e.error.code))
                .collect();
            codes.sort();
            (association, codes)
        }
        other => panic!("expected IndexedValidation: {other:?}"),
    }
}

// ---- several operations in one transaction ----

#[tokio::test]
async fn a_transaction_adds_children_and_links_without_writing_the_parent() {
    let mut db = db().await;
    let order = insert_order(&db, "注文").await;
    let (t1, t2) = (
        insert_tag(&db, "t1", true).await,
        insert_tag(&db, "t2", true).await,
    );
    let sql = record_sql(&mut db);
    let (ctx, logs) = edit_context(&db, ALL);

    let tx = ctx.begin().await.unwrap();
    let orders = tx.repo::<Orders>();
    let items = orders.has_many(Orders::ITEMS, order.id);
    let a = items.insert(item("a")).await.unwrap();
    let b = items.insert(item("b")).await.unwrap();
    orders
        .belongs_to_many(Orders::TAGS, order.id)
        .attach(vec![t2.id, t1.id])
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(items_of(&db, order.id).await, [a, b]);
    let pairs = pairs_of(&db, order.id).await;
    assert_eq!(
        pairs.iter().map(|p| p.0).collect::<Vec<_>>(),
        [t2.id, t1.id]
    );
    assert_eq!(raw_order(&db, order.id).await, order);
    let sql = sql.take();
    assert_eq!(count(&sql, "UPDATE", "orders"), 0, "{sql:#?}");
    assert_eq!(logs.hooks.take(), ["item:add:a:注文", "item:add:b:注文"]);
    assert_eq!(
        logs.changes.take(),
        [
            "order_items:add",
            "order_items:add",
            "setting_order_tags:add",
            "setting_order_tags:add",
        ]
    );
}

#[tokio::test]
async fn operations_without_changes_write_nothing() {
    let mut db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let t1 = insert_tag(&db, "t1", true).await;
    insert_pair(&db, order.id, t1.id, "memo").await;
    let sql = record_sql(&mut db);
    let (ctx, logs) = edit_context(&db, ALL);
    let orders = ctx.repo::<Orders>();

    let same = orders
        .has_many(Orders::ITEMS, order.id)
        .update(a.id, rename("a"))
        .await
        .unwrap();
    let tags = orders.belongs_to_many(Orders::TAGS, order.id);
    tags.attach(vec![t1.id]).await.unwrap();
    tags.attach(Vec::new()).await.unwrap();

    assert_eq!(same, a);
    let sql = sql.take();
    assert!(writes(&sql).is_empty(), "{sql:#?}");
    assert!(logs.hooks.take().is_empty());
    assert!(logs.changes.take().is_empty());
    assert_eq!(raw_order(&db, order.id).await, order);
    assert_eq!(
        pairs_of(&db, order.id).await,
        [(t1.id, 7, Some("memo".into()))]
    );
}

#[tokio::test]
async fn a_transaction_updates_the_parent_only_when_asked() {
    let mut db = db().await;
    let order = insert_order(&db, "注文").await;
    let sql = record_sql(&mut db);
    let (ctx, logs) = edit_context(&db, ALL);

    let tx = ctx.begin().await.unwrap();
    let orders = tx.repo::<Orders>();
    orders
        .has_many(Orders::ITEMS, order.id)
        .insert(item("a"))
        .await
        .unwrap();
    let updated = orders
        .update(
            order.id,
            orders::ActiveModel {
                title: Set("変更".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(updated.title, "変更");
    assert_eq!(raw_order(&db, order.id).await, updated);
    let sql = sql.take();
    assert_eq!(count(&sql, "UPDATE", "orders"), 1, "{sql:#?}");
    assert_eq!(
        logs.hooks.take(),
        ["item:add:a:注文", "order:before_save", "order:after_save"]
    );
    assert_eq!(logs.changes.take(), ["order_items:add", "orders:edit"]);
}

// ---- the parent's checks ----

#[tokio::test]
async fn a_missing_or_deleted_parent_is_not_found() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let (ctx, _) = edit_context(&db, ALL);
    ctx.repo::<Orders>().delete(order.id).await.unwrap();

    for id in [order.id, order.id + 100] {
        let res = ctx
            .repo::<Orders>()
            .has_many(Orders::ITEMS, id)
            .insert(item("a"))
            .await;
        assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    }
    assert!(items_of(&db, order.id).await.is_empty());
}

#[tokio::test]
async fn children_are_checked_through_their_own_dome() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let no_item_add: Vec<&str> = ALL
        .iter()
        .copied()
        .filter(|p| *p != "entity.order_items.*")
        .chain(["entity.order_items.view", "entity.order_items.edit"])
        .collect();
    let (ctx, logs) = edit_context(&db, &no_item_add);

    let added = ctx
        .repo::<Orders>()
        .has_many(Orders::ITEMS, order.id)
        .insert(item("a"))
        .await;
    assert!(matches!(added, Err(RepoError::Forbidden)), "{added:?}");

    assert!(items_of(&db, order.id).await.is_empty());
    assert_eq!(raw_order(&db, order.id).await, order);
    assert!(logs.changes.take().is_empty());
}

// ---- which children an operation can update ----

#[tokio::test]
async fn update_and_delete_take_only_a_current_child() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let other = insert_order(&db, "別の注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let gone = insert_item(&db, order.id, "gone", false).await;
    let elsewhere = insert_item(&db, other.id, "elsewhere", true).await;
    let (ctx, logs) = edit_context(&db, ALL);
    let items = ctx.repo::<Orders>().has_many(Orders::ITEMS, order.id);

    for id in [elsewhere.id, gone.id, elsewhere.id + 100] {
        let res = items.update(id, rename("x")).await;
        assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
        let res = items.delete(id).await;
        assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    }

    assert_eq!(items_of(&db, order.id).await, [a, gone]);
    assert_eq!(items_of(&db, other.id).await, [elsewhere]);
    assert_eq!(raw_order(&db, order.id).await, order);
    assert!(logs.changes.take().is_empty());
}

#[tokio::test]
async fn the_foreign_key_is_set_by_the_association_only() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let other = insert_order(&db, "別の注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let (ctx, _) = edit_context(&db, ALL);
    let items = ctx.repo::<Orders>().has_many(Orders::ITEMS, order.id);
    let moved = |id| order_items::ActiveModel {
        order_id: Set(id),
        ..item("moved")
    };

    for res in [
        items.insert(moved(other.id)).await,
        items.insert(moved(order.id)).await,
        items.update(a.id, moved(other.id)).await,
    ] {
        assert!(
            matches!(&res, Err(RepoError::ManagedColumn(c)) if c == "order_id"),
            "{res:?}"
        );
    }
    let inserted = items.insert(item("new")).await.unwrap();
    assert_eq!(inserted.order_id, order.id);
    assert!(items_of(&db, other.id).await.is_empty());
    assert_eq!(items_of(&db, order.id).await, [a, inserted]);
}

#[tokio::test]
async fn an_update_cannot_name_another_key_in_its_changes() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let b = insert_item(&db, order.id, "b", true).await;
    let (ctx, _) = edit_context(&db, ALL);
    let items = ctx.repo::<Orders>().has_many(Orders::ITEMS, order.id);
    let keyed = |id, name| order_items::ActiveModel {
        id: Set(id),
        ..rename(name)
    };

    let res = items.update(a.id, keyed(b.id, "x")).await;
    assert!(
        matches!(&res, Err(RepoError::ManagedColumn(c)) if c == "id"),
        "{res:?}"
    );
    let updated = items.update(a.id, keyed(a.id, "a2")).await.unwrap();

    assert_eq!(updated.id, a.id);
    let names: Vec<String> = items_of(&db, order.id)
        .await
        .into_iter()
        .map(|i| i.name)
        .collect();
    assert_eq!(names, ["a2", "b"]);
}

#[tokio::test]
async fn an_insert_with_a_taken_key_never_updates_that_row() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let (ctx, _) = edit_context(&db, ALL);
    let taken = order_items::ActiveModel {
        id: Set(a.id),
        ..item("taken")
    };

    let res = ctx
        .repo::<Orders>()
        .has_many(Orders::ITEMS, order.id)
        .insert(taken)
        .await;

    assert!(res.is_err(), "{res:?}");
    assert_eq!(items_of(&db, order.id).await, [a]);
}

#[tokio::test]
async fn a_binding_key_links_children_and_a_null_one_is_an_error() {
    let db = db().await;
    let mut with_no: customers::ActiveModel = insert_customer(&db, "番号あり", true).await.into();
    with_no.account_no = Set(Some(42));
    let with_no = with_no.update(&*db).await.unwrap();
    let without = insert_customer(&db, "番号なし", true).await;
    let (ctx, _) = edit_context(&db, ALL);
    let customers_repo = ctx.repo::<Customers>();
    let note = || customer_notes::ActiveModel {
        body: Set("メモ".to_string()),
        ..Default::default()
    };

    let added = customers_repo
        .has_many(Customers::NOTES, with_no.id)
        .insert(note())
        .await
        .unwrap();
    let stored = customer_notes::Entity::find_by_id(added.id)
        .one(&*db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.customer_id, Some(42));

    let res = customers_repo
        .has_many(Customers::NOTES, without.id)
        .insert(note())
        .await;
    assert_eq!(codes(res), [("notes".to_string(), "invalid")]);
    assert_eq!(
        customer_notes::Entity::find()
            .all(&*db)
            .await
            .unwrap()
            .len(),
        1
    );
}

// ---- many-to-many ----

#[tokio::test]
async fn attach_adds_only_the_missing_pairs() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let (t1, t2) = (
        insert_tag(&db, "t1", true).await,
        insert_tag(&db, "t2", true).await,
    );
    insert_pair(&db, order.id, t1.id, "memo").await;
    let (ctx, logs) = edit_context(&db, ALL);

    ctx.repo::<Orders>()
        .belongs_to_many(Orders::TAGS, order.id)
        .attach(vec![t2.id, t1.id])
        .await
        .unwrap();

    assert_eq!(
        pairs_of(&db, order.id).await,
        [(t1.id, 7, Some("memo".into())), (t2.id, 0, None)],
        "the kept pair is unchanged and the new one takes the join table's default order"
    );
    assert_eq!(logs.changes.take(), ["setting_order_tags:add"]);
    assert_eq!(raw_order(&db, order.id).await, order);
}

#[tokio::test]
async fn attach_checks_new_targets_and_repeated_ids() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let t1 = insert_tag(&db, "t1", true).await;
    let off = insert_tag(&db, "off", false).await;
    let (ctx, _) = edit_context(&db, ALL);
    let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);

    assert_eq!(
        indexed(tags.attach(vec![t1.id, off.id, off.id + 100]).await),
        (
            "tags",
            vec![(1, None, "invalid_ref"), (2, None, "invalid_ref")]
        )
    );
    assert_eq!(
        indexed(tags.attach(vec![t1.id, t1.id]).await),
        ("tags", vec![(1, None, "duplicate")])
    );
    assert!(pairs_of(&db, order.id).await.is_empty());
    assert_eq!(raw_order(&db, order.id).await, order);
}

// ---- a new parent ----

fn new_order(customer_id: i64) -> orders::ActiveModel {
    orders::ActiveModel {
        customer_id: Set(customer_id),
        title: Set("新しい注文".to_string()),
        ..Default::default()
    }
}

const ADD_ONLY: &[&str] = &[
    "entity.orders.view",
    "entity.orders.add",
    "entity.order_items.*",
    "entity.setting_order_tags.*",
    "entity.master_tags.*",
    "entity.customers.*",
];

#[tokio::test]
async fn a_new_parent_takes_its_first_rows_without_edit() {
    let mut db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let t1 = insert_tag(&db, "t1", true).await;
    let sql = record_sql(&mut db);
    let (ctx, logs) = edit_context(&db, ADD_ONLY);

    let tx = ctx.begin().await.unwrap();
    let orders = tx.repo::<Orders>();
    let saved = orders.insert(new_order(customer.id)).await.unwrap();
    let items = orders.has_many(Orders::ITEMS, saved.id);
    items.insert(item("a")).await.unwrap();
    items.insert(item("b")).await.unwrap();
    orders
        .belongs_to_many(Orders::TAGS, saved.id)
        .attach(vec![t1.id])
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(raw_order(&db, saved.id).await, saved);
    assert_eq!(items_of(&db, saved.id).await.len(), 2);
    assert_eq!(pairs_of(&db, saved.id).await.len(), 1);
    let sql = sql.take();
    assert_eq!(count(&sql, "INSERT", "orders"), 1, "{sql:#?}");
    assert_eq!(count(&sql, "UPDATE", "orders"), 0, "{sql:#?}");
    assert_eq!(
        logs.hooks.take(),
        [
            "order:before_save",
            "order:after_save",
            "item:add:a:新しい注文",
            "item:add:b:新しい注文",
        ]
    );
}

// ---- failures, savepoints and hooks ----

#[tokio::test]
async fn an_error_in_a_transaction_rolls_back_every_operation() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let t1 = insert_tag(&db, "t1", true).await;
    let (ctx, _) = edit_context(&db, ALL);

    let res: Result<(), RepoError> = async {
        let tx = ctx.begin().await?;
        let orders = tx.repo::<Orders>();
        orders
            .belongs_to_many(Orders::TAGS, order.id)
            .attach(vec![t1.id])
            .await?;
        let items = orders.has_many(Orders::ITEMS, order.id);
        items.insert(item("ok")).await?;
        items.insert(item("ng")).await?;
        tx.commit().await?;
        Ok(())
    }
    .await;
    assert_eq!(codes(res), [("name".to_string(), "ng")]);

    assert!(items_of(&db, order.id).await.is_empty());
    assert!(pairs_of(&db, order.id).await.is_empty());
    assert_eq!(raw_order(&db, order.id).await, order);
}

#[tokio::test]
async fn a_failed_operation_fails_the_transaction_it_is_in() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let (ctx, _) = edit_context(&db, ALL);

    let tx = ctx.begin().await.unwrap();
    let items = tx.repo::<Orders>().has_many(Orders::ITEMS, order.id);
    items.insert(item("a")).await.unwrap();
    let res = items.insert(item("ng")).await;
    assert_eq!(codes(res), [("name".to_string(), "ng")]);
    assert!(items.insert(item("later")).await.is_err());
    assert!(tx.commit().await.is_err());

    assert!(items_of(&db, order.id).await.is_empty());
}

#[tokio::test]
async fn an_outer_rollback_undoes_an_operation() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let (ctx, _) = edit_context(&db, ALL);

    let tx = ctx.begin().await.unwrap();
    tx.repo::<Orders>()
        .has_many(Orders::ITEMS, order.id)
        .insert(item("a"))
        .await
        .unwrap();
    tx.rollback().await.unwrap();

    assert!(items_of(&db, order.id).await.is_empty());
    assert_eq!(raw_order(&db, order.id).await, order);
}

#[tokio::test]
async fn hooks_read_without_waiting_for_the_operation() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let (ctx, logs) = edit_context(&db, ALL);

    let run = async {
        let tx = ctx.begin().await.unwrap();
        // Items' before_save reads the order through the hook's Context.
        tx.repo::<Orders>()
            .has_many(Orders::ITEMS, order.id)
            .insert(item("a"))
            .await
            .unwrap();
        let read = tx.repo::<Orders>().get(order.id).await.unwrap();
        assert_eq!(read.title, "注文");
        tx.commit().await.unwrap();
    };
    timeout(Duration::from_secs(5), run)
        .await
        .expect("an operation waited for its own transaction");
    assert_eq!(logs.hooks.take(), ["item:add:a:注文"]);
}

// ---- single operations and declarations ----

#[tokio::test]
async fn a_single_operation_runs_in_its_own_transaction() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let t1 = insert_tag(&db, "t1", true).await;
    let (ctx, _) = edit_context(&db, ALL);
    let orders = ctx.repo::<Orders>();
    let items = orders.has_many(Orders::ITEMS, order.id);

    let first = items.insert(item("a")).await.unwrap();
    assert_eq!(items_of(&db, order.id).await, std::slice::from_ref(&first));
    let updated = items.update(first.id, rename("a2")).await.unwrap();
    assert_eq!(updated.id, first.id);
    let failed = items.insert(item("ng")).await;
    assert_eq!(codes(failed), [("name".to_string(), "ng")]);
    orders
        .belongs_to_many(Orders::TAGS, order.id)
        .attach(vec![t1.id])
        .await
        .unwrap();

    let names: Vec<String> = items_of(&db, order.id)
        .await
        .into_iter()
        .map(|i| i.name)
        .collect();
    assert_eq!(names, ["a2"]);
    assert_eq!(pairs_of(&db, order.id).await.len(), 1);
    assert_eq!(raw_order(&db, order.id).await, order);
}

#[tokio::test]
async fn a_read_only_or_unregistered_association_cannot_be_written() {
    const UNREGISTERED: HasManyOf<Orders, Items> =
        HasManyOf::new("unregistered", order_items::Column::OrderId);
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let (ctx, _) = edit_context(&db, ALL);
    let orders = ctx.repo::<Orders>();

    for res in [
        orders
            .has_many(Orders::PENDING, order.id)
            .insert(item("b"))
            .await,
        orders
            .has_many(UNREGISTERED, order.id)
            .insert(item("b"))
            .await,
    ] {
        assert!(matches!(res, Err(RepoError::Db(_))), "{res:?}");
    }
    assert!(items_of(&db, order.id).await.is_empty());
    assert_eq!(raw_order(&db, order.id).await, order);
}

//! Explicit association operations on one parent: `edit_relations`, `insert_relations`, the
//! single-operation handles, hasMany `insert` / `append` and many-to-many `attach`.

use std::time::Duration;

use cakedome::Context;
use cakedome::association::{HasManyOf, ManyToManyOf};
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::observer::{Change, ChangeObserver};
use cakedome::policy::{EntityPolicy, TablePolicy};
use cakedome::registry::{Registry, RepoConfig};
use cakedome::repo::{Child, DefaultRepo, Repo, RepoError};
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
use crate::support::{Log, context, db, identity, insert_customer, insert_tag, past};

type Notes = DefaultRepo<customer_notes::Entity>;

/// Logs its save hooks; `can_edit` refuses an order titled "locked".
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
impl Repo for Orders {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.association(Self::ITEMS)
            .association(Self::TAGS)
            .association(Self::PENDING)
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        _am: &mut orders::ActiveModel,
        _mode: WriteMode,
        _before: Option<&orders::Model>,
    ) -> Result<(), RepoError> {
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

impl TablePolicy for Orders {}

#[async_trait]
impl EntityPolicy for Orders {
    async fn can_edit(
        &self,
        _ctx: &Context,
        before: &orders::Model,
        _after: &orders::ActiveModel,
    ) -> Result<bool, RepoError> {
        Ok(before.title != "locked")
    }
}

/// `validate` refuses the name "ng". `before_save` reads the parent order through the hook's
/// Context and logs it; the commit hook logs too.
struct Items {
    log: Log,
}

#[async_trait]
impl Repo for Items {
    type Entity = order_items::Entity;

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

    async fn after_save_commit(
        &self,
        _ctx: &Context,
        model: &order_items::Model,
        _mode: WriteMode,
    ) -> Result<(), RepoError> {
        self.log.push(format!("item:commit:{}", model.name));
        Ok(())
    }
}

impl TablePolicy for Items {}
impl EntityPolicy for Items {}

/// Gives a new pair the position 0 unless one is sent, as an application default.
pub(crate) struct OrderTags;

#[async_trait]
impl Repo for OrderTags {
    type Entity = setting_order_tags::Entity;

    async fn before_rules(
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

impl TablePolicy for OrderTags {}
impl EntityPolicy for OrderTags {}

struct Tags;

impl Tags {
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::TagId);
}

impl Repo for Tags {
    type Entity = master_tags::Entity;

    fn initialize(e: RepoConfig<'_, master_tags::Entity>) -> RepoConfig<'_, master_tags::Entity> {
        e.association(Self::ITEMS)
    }
}

impl TablePolicy for Tags {}
impl EntityPolicy for Tags {}

/// Notes bound to `customers.account_no`.
struct Customers;

impl Customers {
    const NOTES: HasManyOf<Self, Notes, i64> =
        HasManyOf::new("notes", customer_notes::Column::CustomerId)
            .binding_key(customers::Column::AccountNo);
}

impl Repo for Customers {
    type Entity = customers::Entity;

    fn initialize(e: RepoConfig<'_, customers::Entity>) -> RepoConfig<'_, customers::Entity> {
        e.association(Self::NOTES)
    }
}

impl TablePolicy for Customers {}
impl EntityPolicy for Customers {}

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
    r.add(Items { log: hooks.clone() });
    r.add(OrderTags);
    r.add(Tags);
    r.add(Customers);
    r.add(Notes::new());
    r.observe(Changes(changes.clone()));
    r.verify();
    (r, Logs { hooks, changes })
}

fn edit_context(db: &DatabaseConnection, patterns: &[&str]) -> (Context, Logs) {
    let (r, logs) = edit_registry();
    (context(db, identity(patterns), r), logs)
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

pub(crate) fn is_finish_error<T: std::fmt::Debug>(result: &Result<T, RepoError>) -> bool {
    matches!(result, Err(RepoError::Db(_)))
}

// ---- adding and touching ----

#[tokio::test]
async fn an_edit_adds_children_and_links_then_touches_the_parent_once() {
    let mut db = db().await;
    let order = insert_order(&db, "注文").await;
    let (t1, t2) = (
        insert_tag(&db, "t1", true).await,
        insert_tag(&db, "t2", true).await,
    );
    let sql = record_sql(&mut db);
    let (ctx, logs) = edit_context(&db, ALL);

    let mut edit = ctx
        .repo::<Orders>()
        .edit_relations(order.id, Some(order.modified))
        .await
        .unwrap();
    let ids = edit
        .has_many(Orders::ITEMS)
        .append(vec![Child::Insert(item("a")), Child::Insert(item("b"))])
        .await
        .unwrap();
    edit.belongs_to_many(Orders::TAGS)
        .attach(vec![t2.id, t1.id])
        .await
        .unwrap();
    let saved = edit.finish().await.unwrap();

    let items = items_of(&db, order.id).await;
    assert_eq!(ids, items.iter().map(|i| i.id).collect::<Vec<_>>());
    assert_eq!(
        items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
        ["a", "b"]
    );
    let pairs = pairs_of(&db, order.id).await;
    assert_eq!(
        pairs.iter().map(|p| p.0).collect::<Vec<_>>(),
        [t2.id, t1.id]
    );
    assert!(saved.modified > order.modified);
    assert_eq!(raw_order(&db, order.id).await, saved);
    assert_eq!(saved.title, "注文");
    let sql = sql.take();
    assert_eq!(count(&sql, "UPDATE", "orders"), 1, "{sql:#?}");
    assert_eq!(
        logs.hooks.take(),
        [
            "item:add:a:注文",
            "item:add:b:注文",
            "item:commit:a",
            "item:commit:b",
        ]
    );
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
async fn an_edit_without_changes_writes_nothing() {
    let mut db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let t1 = insert_tag(&db, "t1", true).await;
    insert_pair(&db, order.id, t1.id, "memo").await;
    let sql = record_sql(&mut db);
    let (ctx, logs) = edit_context(&db, ALL);

    let mut edit = ctx
        .repo::<Orders>()
        .edit_relations(order.id, Some(order.modified))
        .await
        .unwrap();
    let ids = edit
        .has_many(Orders::ITEMS)
        .append(vec![Child::Update(a.id, rename("a"))])
        .await
        .unwrap();
    edit.has_many(Orders::ITEMS)
        .append(Vec::new())
        .await
        .unwrap();
    edit.belongs_to_many(Orders::TAGS)
        .attach(vec![t1.id])
        .await
        .unwrap();
    edit.belongs_to_many(Orders::TAGS)
        .attach(Vec::new())
        .await
        .unwrap();
    let saved = edit.finish().await.unwrap();

    assert_eq!(ids, [a.id]);
    assert_eq!(saved, order);
    let sql = sql.take();
    assert!(writes(&sql).is_empty(), "{sql:#?}");
    assert!(logs.hooks.take().is_empty());
    assert!(logs.changes.take().is_empty());
    assert_eq!(
        pairs_of(&db, order.id).await,
        [(t1.id, 7, Some("memo".into()))]
    );
}

#[tokio::test]
async fn updating_the_parent_in_the_edit_replaces_the_touch() {
    let mut db = db().await;
    let order = insert_order(&db, "注文").await;
    let sql = record_sql(&mut db);
    let (ctx, logs) = edit_context(&db, ALL);

    let mut edit = ctx
        .repo::<Orders>()
        .edit_relations(order.id, Some(order.modified))
        .await
        .unwrap();
    edit.has_many(Orders::ITEMS)
        .append(vec![Child::Insert(item("a"))])
        .await
        .unwrap();
    let updated = edit
        .update(orders::ActiveModel {
            title: Set("変更".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(edit.parent(), &updated);
    let saved = edit.finish().await.unwrap();

    assert_eq!(saved, updated);
    assert_eq!(saved.title, "変更");
    assert_eq!(raw_order(&db, order.id).await, saved);
    let sql = sql.take();
    assert_eq!(count(&sql, "UPDATE", "orders"), 1, "{sql:#?}");
    assert_eq!(
        logs.hooks.take(),
        [
            "item:add:a:注文",
            "order:before_save",
            "order:after_save",
            "item:commit:a",
        ]
    );
    assert_eq!(logs.changes.take(), ["order_items:add", "orders:edit"]);
}

#[tokio::test]
async fn a_stale_modified_is_a_conflict_even_without_changes() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let (ctx, logs) = edit_context(&db, ALL);
    let stale = past() - chrono::Duration::seconds(1);
    let orders = ctx.repo::<Orders>();

    assert!(matches!(
        orders.edit_relations(order.id, Some(stale)).await,
        Err(RepoError::Conflict)
    ));
    let single = orders
        .has_many(Orders::ITEMS, order.id)
        .if_unmodified(stale)
        .append(vec![Child::Insert(item("a"))])
        .await;
    assert!(matches!(single, Err(RepoError::Conflict)), "{single:?}");
    let attached = orders
        .belongs_to_many(Orders::TAGS, order.id)
        .if_unmodified(stale)
        .attach(Vec::new())
        .await;
    assert!(matches!(attached, Err(RepoError::Conflict)), "{attached:?}");

    assert_eq!(raw_order(&db, order.id).await, order);
    assert!(items_of(&db, order.id).await.is_empty());
    assert!(logs.hooks.take().is_empty());
}

#[tokio::test]
async fn optimistic_locking_needs_a_modified_column_and_no_column_means_no_touch() {
    let mut db = db().await;
    let tag = insert_tag(&db, "t1", true).await;
    let order = insert_order(&db, "注文").await;
    let sql = record_sql(&mut db);
    let (ctx, _logs) = edit_context(&db, ALL);
    let tags = ctx.repo::<Tags>();

    let locked = tags.edit_relations(tag.id, Some(past())).await;
    assert!(matches!(locked, Err(RepoError::Db(_))), "{locked:?}");
    assert!(writes(&sql.take()).is_empty());

    let mut edit = tags.edit_relations(tag.id, None).await.unwrap();
    let mut am = item("a");
    am.order_id = Set(order.id);
    edit.has_many(Tags::ITEMS)
        .append(vec![Child::Insert(am)])
        .await
        .unwrap();
    assert_eq!(edit.finish().await.unwrap(), tag);
    let sql = sql.take();
    assert_eq!(count(&sql, "UPDATE", "master_tags"), 0, "{sql:#?}");
    assert_eq!(items_of(&db, order.id).await[0].tag_id, Some(tag.id));
}

// ---- the parent's checks ----

#[tokio::test]
async fn editing_needs_edit_on_the_parent_and_its_can_edit() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let locked = insert_order(&db, "locked").await;
    let view_only: Vec<&str> = ALL
        .iter()
        .copied()
        .filter(|p| *p != "entity.orders.*")
        .chain(["entity.orders.view"])
        .collect();
    let (ctx, _) = edit_context(&db, &view_only);
    assert!(matches!(
        ctx.repo::<Orders>().edit_relations(order.id, None).await,
        Err(RepoError::Forbidden)
    ));
    let single = ctx
        .repo::<Orders>()
        .has_many(Orders::ITEMS, order.id)
        .append(vec![Child::Insert(item("a"))])
        .await;
    assert!(matches!(single, Err(RepoError::Forbidden)), "{single:?}");

    let (ctx, _) = edit_context(&db, ALL);
    assert!(matches!(
        ctx.repo::<Orders>().edit_relations(locked.id, None).await,
        Err(RepoError::Forbidden)
    ));
    assert!(items_of(&db, order.id).await.is_empty());
    assert!(items_of(&db, locked.id).await.is_empty());
}

#[tokio::test]
async fn a_missing_or_deleted_parent_is_not_found() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let (ctx, _) = edit_context(&db, ALL);
    ctx.repo::<Orders>().delete(order.id).await.unwrap();

    for id in [order.id, order.id + 100] {
        assert!(matches!(
            ctx.repo::<Orders>().edit_relations(id, None).await,
            Err(RepoError::NotFound)
        ));
    }
}

#[tokio::test]
async fn children_are_checked_through_their_own_repo() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let no_item_add: Vec<&str> = ALL
        .iter()
        .copied()
        .filter(|p| *p != "entity.order_items.*")
        .chain(["entity.order_items.view", "entity.order_items.edit"])
        .collect();
    let (ctx, logs) = edit_context(&db, &no_item_add);

    let mut edit = ctx
        .repo::<Orders>()
        .edit_relations(order.id, None)
        .await
        .unwrap();
    let added = edit
        .has_many(Orders::ITEMS)
        .append(vec![Child::Insert(item("a"))])
        .await;
    assert!(matches!(added, Err(RepoError::Forbidden)), "{added:?}");
    assert!(is_finish_error(&edit.finish().await));

    assert!(items_of(&db, order.id).await.is_empty());
    assert_eq!(raw_order(&db, order.id).await, order);
    assert!(logs.changes.take().is_empty());
}

// ---- which children an edit can update ----

#[tokio::test]
async fn append_updates_only_current_children_and_rejects_repeated_ids() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let other = insert_order(&db, "別の注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let gone = insert_item(&db, order.id, "gone", false).await;
    let elsewhere = insert_item(&db, other.id, "elsewhere", true).await;
    let (ctx, logs) = edit_context(&db, ALL);
    let items = ctx.repo::<Orders>().has_many(Orders::ITEMS, order.id);

    for id in [elsewhere.id, gone.id, elsewhere.id + 100] {
        let res = items
            .append(vec![
                Child::Insert(item("new")),
                Child::Update(id, rename("x")),
            ])
            .await;
        assert_eq!(codes(res), [("items.1.id".to_string(), "not_found")]);
    }
    let repeated = items
        .append(vec![
            Child::Update(a.id, rename("x")),
            Child::Update(a.id, rename("y")),
        ])
        .await;
    assert_eq!(codes(repeated), [("items.1.id".to_string(), "duplicate")]);

    assert_eq!(items_of(&db, order.id).await, [a, gone]);
    assert_eq!(items_of(&db, other.id).await, [elsewhere]);
    assert_eq!(raw_order(&db, order.id).await, order);
    assert!(logs.changes.take().is_empty());
}

#[tokio::test]
async fn append_returns_the_keys_in_input_order() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let b = insert_item(&db, order.id, "b", true).await;
    let (ctx, logs) = edit_context(&db, ALL);

    let ids = ctx
        .repo::<Orders>()
        .has_many(Orders::ITEMS, order.id)
        .append(vec![
            Child::Update(b.id, rename("b2")),
            Child::Insert(item("c")),
            Child::Update(a.id, Default::default()),
        ])
        .await
        .unwrap();

    let items = items_of(&db, order.id).await;
    assert_eq!(ids, [b.id, items[2].id, a.id]);
    assert_eq!(
        items
            .iter()
            .map(|i| (i.name.as_str(), i.seq))
            .collect::<Vec<_>>(),
        [("a", 1), ("b2", 1), ("c", 1)],
        "append keeps the order column as given"
    );
    assert_eq!(items[0], a, "an unchanged child is not written");
    assert_eq!(logs.changes.take(), ["order_items:edit", "order_items:add"]);
    assert!(raw_order(&db, order.id).await.modified > order.modified);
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

    for row in [
        Child::Insert(moved(other.id)),
        Child::Insert(moved(order.id)),
        Child::Update(a.id, moved(other.id)),
    ] {
        let res = items.append(vec![row]).await;
        assert!(
            matches!(&res, Err(RepoError::ManagedColumn(c)) if c == "order_id"),
            "{res:?}"
        );
    }
    let inserted = items.insert(item("new")).await.unwrap();
    assert_eq!(inserted.order_id, order.id);
    assert!(matches!(
        items.insert(moved(other.id)).await,
        Err(RepoError::ManagedColumn(c)) if c == "order_id"
    ));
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

    let res = items
        .append(vec![Child::Update(a.id, keyed(b.id, "x"))])
        .await;
    assert!(
        matches!(&res, Err(RepoError::ManagedColumn(c)) if c == "id"),
        "{res:?}"
    );
    let ids = items
        .append(vec![Child::Update(a.id, keyed(a.id, "a2"))])
        .await
        .unwrap();

    assert_eq!(ids, [a.id]);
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
        .append(vec![Child::Insert(taken)])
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

    let ids = customers_repo
        .has_many(Customers::NOTES, with_no.id)
        .append(vec![Child::Insert(note())])
        .await
        .unwrap();
    let stored = customer_notes::Entity::find_by_id(ids[0])
        .one(&*db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.customer_id, Some(42));

    let res = customers_repo
        .has_many(Customers::NOTES, without.id)
        .append(vec![Child::Insert(note())])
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
    assert!(raw_order(&db, order.id).await.modified > order.modified);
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
        codes(tags.attach(vec![t1.id, off.id, off.id + 100]).await),
        [
            ("tags.1".to_string(), "invalid_ref"),
            ("tags.2".to_string(), "invalid_ref"),
        ]
    );
    assert_eq!(
        codes(tags.attach(vec![t1.id, t1.id]).await),
        [("tags.1".to_string(), "duplicate")]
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
async fn insert_relations_adds_the_parent_and_its_first_rows_without_edit() {
    let mut db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let t1 = insert_tag(&db, "t1", true).await;
    let sql = record_sql(&mut db);
    let (ctx, logs) = edit_context(&db, ADD_ONLY);

    let mut edit = ctx
        .repo::<Orders>()
        .insert_relations(new_order(customer.id))
        .await
        .unwrap();
    let id = edit.parent().id;
    edit.has_many(Orders::ITEMS)
        .insert(item("a"))
        .await
        .unwrap();
    edit.has_many(Orders::ITEMS)
        .append(vec![Child::Insert(item("b"))])
        .await
        .unwrap();
    edit.belongs_to_many(Orders::TAGS)
        .attach(vec![t1.id])
        .await
        .unwrap();
    let saved = edit.finish().await.unwrap();

    assert_eq!(saved.id, id);
    assert_eq!(raw_order(&db, id).await, saved);
    assert_eq!(items_of(&db, id).await.len(), 2);
    assert_eq!(pairs_of(&db, id).await.len(), 1);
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
            "item:commit:a",
            "item:commit:b",
        ]
    );
}

#[tokio::test]
async fn a_new_parent_cannot_take_update_or_remove_existing_rows() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let other = insert_order(&db, "別の注文").await;
    let elsewhere = insert_item(&db, other.id, "elsewhere", true).await;
    let (ctx, _) = edit_context(&db, ALL);

    let mut edit = ctx
        .repo::<Orders>()
        .insert_relations(new_order(customer.id))
        .await
        .unwrap();
    let res = edit
        .has_many(Orders::ITEMS)
        .append(vec![Child::Update(elsewhere.id, rename("taken"))])
        .await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert!(is_finish_error(&edit.finish().await));

    let titles: Vec<String> = orders::Entity::find()
        .all(&*db)
        .await
        .unwrap()
        .into_iter()
        .map(|o| o.title)
        .collect();
    assert_eq!(titles, ["別の注文"], "the new parent is rolled back too");
    assert_eq!(items_of(&db, other.id).await, [elsewhere]);
}

#[tokio::test]
async fn after_finish_a_new_parent_needs_edit_like_any_other() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let (ctx, _) = edit_context(&db, ADD_ONLY);
    let tx = ctx.begin().await.unwrap();

    let edit = tx
        .repo::<Orders>()
        .insert_relations(new_order(customer.id))
        .await
        .unwrap();
    let saved = edit.finish().await.unwrap();
    assert!(matches!(
        tx.repo::<Orders>().edit_relations(saved.id, None).await,
        Err(RepoError::Forbidden)
    ));
    let single = tx
        .repo::<Orders>()
        .has_many(Orders::ITEMS, saved.id)
        .insert(item("late"))
        .await;
    assert!(matches!(single, Err(RepoError::Forbidden)), "{single:?}");
    tx.commit().await.unwrap();
    assert!(items_of(&db, saved.id).await.is_empty());
}

// ---- failures, savepoints and hooks ----

#[tokio::test]
async fn a_failed_operation_rolls_back_the_whole_edit() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let t1 = insert_tag(&db, "t1", true).await;
    let (ctx, logs) = edit_context(&db, ALL);

    let mut edit = ctx
        .repo::<Orders>()
        .edit_relations(order.id, Some(order.modified))
        .await
        .unwrap();
    let res = edit
        .has_many(Orders::ITEMS)
        .append(vec![Child::Insert(item("ok")), Child::Insert(item("ng"))])
        .await;
    assert_eq!(codes(res), [("items.1.name".to_string(), "ng")]);
    // Later operations may still run, for example to collect their errors.
    edit.belongs_to_many(Orders::TAGS)
        .attach(vec![t1.id])
        .await
        .unwrap();
    assert!(is_finish_error(&edit.finish().await));

    assert!(items_of(&db, order.id).await.is_empty());
    assert!(pairs_of(&db, order.id).await.is_empty());
    assert_eq!(raw_order(&db, order.id).await, order);
    assert!(
        logs.hooks
            .take()
            .iter()
            .all(|h| !h.starts_with("item:commit")),
        "no commit hook runs for a rolled-back edit"
    );
}

#[tokio::test]
async fn dropping_an_edit_rolls_it_back() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let (ctx, logs) = edit_context(&db, ALL);

    let mut edit = ctx
        .repo::<Orders>()
        .edit_relations(order.id, None)
        .await
        .unwrap();
    edit.has_many(Orders::ITEMS)
        .insert(item("a"))
        .await
        .unwrap();
    drop(edit);

    assert!(items_of(&db, order.id).await.is_empty());
    assert_eq!(raw_order(&db, order.id).await, order);
    assert!(
        logs.hooks
            .take()
            .iter()
            .all(|h| !h.starts_with("item:commit"))
    );
}

#[tokio::test]
async fn an_edit_inside_a_transaction_is_a_savepoint() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let (ctx, logs) = edit_context(&db, ALL);

    let tx = ctx.begin().await.unwrap();
    let mut failed = tx
        .repo::<Orders>()
        .edit_relations(order.id, None)
        .await
        .unwrap();
    failed
        .has_many(Orders::ITEMS)
        .insert(item("dropped"))
        .await
        .unwrap();
    let res = failed.has_many(Orders::ITEMS).insert(item("ng")).await;
    assert_eq!(codes(res), [("name".to_string(), "ng")]);
    assert!(is_finish_error(&failed.finish().await));

    let mut kept = tx
        .repo::<Orders>()
        .edit_relations(order.id, None)
        .await
        .unwrap();
    kept.has_many(Orders::ITEMS)
        .insert(item("kept"))
        .await
        .unwrap();
    kept.finish().await.unwrap();
    assert!(
        logs.hooks
            .take()
            .iter()
            .all(|h| !h.starts_with("item:commit")),
        "commit hooks wait for the outermost commit"
    );
    tx.commit().await.unwrap();

    let names: Vec<String> = items_of(&db, order.id)
        .await
        .into_iter()
        .map(|i| i.name)
        .collect();
    assert_eq!(names, ["kept"]);
    assert_eq!(logs.hooks.take(), ["item:commit:kept"]);
}

#[tokio::test]
async fn an_outer_rollback_undoes_a_finished_edit() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let (ctx, logs) = edit_context(&db, ALL);

    let tx = ctx.begin().await.unwrap();
    let mut edit = tx
        .repo::<Orders>()
        .edit_relations(order.id, None)
        .await
        .unwrap();
    edit.has_many(Orders::ITEMS)
        .insert(item("a"))
        .await
        .unwrap();
    edit.finish().await.unwrap();
    tx.rollback().await.unwrap();

    assert!(items_of(&db, order.id).await.is_empty());
    assert_eq!(raw_order(&db, order.id).await, order);
    assert!(
        logs.hooks
            .take()
            .iter()
            .all(|h| !h.starts_with("item:commit"))
    );
}

#[tokio::test]
async fn hooks_and_the_edit_context_read_without_waiting_for_the_edit() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let (ctx, logs) = edit_context(&db, ALL);

    let run = async {
        let mut edit = ctx
            .repo::<Orders>()
            .edit_relations(order.id, None)
            .await
            .unwrap();
        // Items' before_save reads the order through the hook's Context.
        edit.has_many(Orders::ITEMS)
            .insert(item("a"))
            .await
            .unwrap();
        let read = edit.context().repo::<Orders>().get(order.id).await.unwrap();
        assert_eq!(read.title, "注文");
        edit.finish().await.unwrap()
    };
    timeout(Duration::from_secs(5), run)
        .await
        .expect("an operation waited for its own edit");
    assert_eq!(logs.hooks.take(), ["item:add:a:注文", "item:commit:a"]);
}

// ---- single operations and declarations ----

#[tokio::test]
async fn a_single_operation_runs_in_its_own_edit() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let t1 = insert_tag(&db, "t1", true).await;
    let (ctx, logs) = edit_context(&db, ALL);
    let orders = ctx.repo::<Orders>();
    let items = orders.has_many(Orders::ITEMS, order.id);

    let first = items.insert(item("a")).await.unwrap();
    let touched = raw_order(&db, order.id).await;
    assert!(touched.modified > order.modified);
    let ids = orders
        .has_many(Orders::ITEMS, order.id)
        .if_unmodified(touched.modified)
        .append(vec![Child::Update(first.id, rename("a2"))])
        .await
        .unwrap();
    assert_eq!(ids, [first.id]);
    let failed = items
        .append(vec![Child::Insert(item("b")), Child::Insert(item("ng"))])
        .await;
    assert_eq!(codes(failed), [("items.1.name".to_string(), "ng")]);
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
    assert!(raw_order(&db, order.id).await.modified > touched.modified);
    assert!(logs.hooks.take().contains(&"item:commit:a".to_string()));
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
            .append(vec![Child::Insert(item("b"))])
            .await,
        orders
            .has_many(UNREGISTERED, order.id)
            .append(vec![Child::Insert(item("b"))])
            .await,
    ] {
        assert!(matches!(res, Err(RepoError::Db(_))), "{res:?}");
    }
    assert!(items_of(&db, order.id).await.is_empty());
    assert_eq!(raw_order(&db, order.id).await, order);
}

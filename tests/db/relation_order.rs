//! `reorder`: numbering the rows of an association from 1 in the given order, in the order column
//! of the child or join Repo.

use crate::common::Conventions;
use cakedome::Context;
use cakedome::association::{HasManyOf, ManyToManyOf};
use cakedome::marshal::WriteMode;
use cakedome::observer::{Change, ChangeObserver};
use cakedome::policy::{Action, EntityPolicy, TablePolicy};
use cakedome::registry::RepoConfig;
use cakedome::repo::{Child, DefaultRepo, Repo, RepoError};
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbErr,
    EntityTrait, QueryFilter, QueryOrder,
};

use crate::common::registry;
use crate::entities::{
    customer_notes, customers, master_tags, order_items, order_tag_links, orders,
    setting_order_tags,
};
use crate::relation_edit::{codes, insert_order, item, raw_order, rename};
use crate::support::{Log, TestDb, context, db, identity, insert_customer, insert_tag, past};

type Notes = DefaultRepo<customer_notes::Entity>;
type Tags = DefaultRepo<master_tags::Entity>;
type Links = DefaultRepo<order_tag_links::Entity>;

/// Orders: items (soft delete, `seq` order column), tags through join rows with `seq`, and tags
/// through join rows without an order column.
struct Orders;

impl Orders {
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, OrderTags, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
    const LINKS: ManyToManyOf<Self, Links, Tags> = ManyToManyOf::new(
        "links",
        order_tag_links::Column::OrderId,
        order_tag_links::Column::TagId,
    );
}

impl Repo for Orders {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::ITEMS)
            .association(Self::TAGS)
            .association(Self::LINKS)
    }
}

impl TablePolicy for Orders {}
impl EntityPolicy for Orders {}

/// Items: `scope(View)` hides "secret", `scope(Edit)` hides "frozen", `before_save` keeps the
/// position of "stuck" and
/// `after_save` records `name:before seq->seq`.
struct Items {
    log: Log,
}

#[async_trait]
impl Repo for Items {
    type Entity = order_items::Entity;

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut order_items::ActiveModel,
        _mode: WriteMode,
        before: Option<&order_items::Model>,
    ) -> Result<(), RepoError> {
        if before.is_some_and(|b| b.name == "stuck") {
            am.seq = NotSet;
        }
        Ok(())
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        model: &order_items::Model,
        _mode: WriteMode,
        before: Option<&order_items::Model>,
    ) -> Result<(), RepoError> {
        let from = before.map_or("-".to_string(), |b| b.seq.to_string());
        self.log
            .push(format!("{}:{from}->{}", model.name, model.seq));
        Ok(())
    }
}

#[async_trait]
impl TablePolicy for Items {
    async fn scope(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::View => Condition::all().add(order_items::Column::Name.ne("secret")),
            Action::Edit => Condition::all().add(order_items::Column::Name.ne("frozen")),
            _ => Condition::all(),
        })
    }
}

impl EntityPolicy for Items {}

struct OrderTags;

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

/// Customers: notes have no order column.
struct Customers;

impl Customers {
    const NOTES: HasManyOf<Self, Notes> =
        HasManyOf::new("notes", customer_notes::Column::CustomerId);
}

impl Repo for Customers {
    type Entity = customers::Entity;

    fn initialize(e: RepoConfig<'_, customers::Entity>) -> RepoConfig<'_, customers::Entity> {
        e.conventions().association(Self::NOTES)
    }
}

impl TablePolicy for Customers {}
impl EntityPolicy for Customers {}

/// Records `table:kind:seq before->seq after` of each change that carries a `seq`.
struct Seqs(Log);

#[async_trait]
impl ChangeObserver for Seqs {
    fn name(&self) -> &'static str {
        "seqs"
    }

    async fn on_change(&self, _ctx: &Context, change: &Change<'_>) -> Result<(), RepoError> {
        let seq = |row: Option<&serde_json::Map<String, serde_json::Value>>| {
            row.and_then(|r| r.get("seq"))
                .map_or("-".to_string(), |v| v.to_string())
        };
        self.0.push(format!(
            "{}:{}:{}->{}",
            change.table,
            change.kind.as_str(),
            seq(change.before),
            seq(change.after)
        ));
        Ok(())
    }
}

const ALL: &[&str] = &[
    "entity.orders.*",
    "entity.order_items.*",
    "entity.setting_order_tags.*",
    "entity.order_tag_links.*",
    "entity.master_tags.*",
    "entity.customers.*",
    "entity.customer_notes.*",
];

struct Logs {
    hooks: Log,
    changes: Log,
}

fn order_context(db: &DatabaseConnection, patterns: &[&str]) -> (Context, Logs) {
    let hooks = Log::default();
    let changes = Log::default();
    let mut r = registry();
    r.add(Orders);
    r.add(Items { log: hooks.clone() }).conventions();
    r.add(OrderTags).conventions();
    r.add(Links::new()).conventions();
    r.add(Tags::new()).conventions();
    r.add(Customers);
    r.add(Notes::new()).conventions();
    r.observe(Seqs(changes.clone()));
    r.verify();
    (context(db, identity(patterns), r), Logs { hooks, changes })
}

fn without<'a>(patterns: &[&'a str], entity: &str, granted: &[&'a str]) -> Vec<&'a str> {
    let all = format!("entity.{entity}.*");
    patterns
        .iter()
        .copied()
        .filter(|p| *p != all)
        .chain(granted.iter().copied())
        .collect()
}

pub(crate) async fn insert_item(
    db: &DatabaseConnection,
    order_id: i64,
    name: &str,
    seq: i32,
    active: bool,
) -> order_items::Model {
    order_items::ActiveModel {
        order_id: Set(order_id),
        name: Set(name.to_string()),
        seq: Set(seq),
        is_active: Set(active),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

/// `(name, seq)` of the items of the order, by id.
pub(crate) async fn seqs_of(db: &DatabaseConnection, order_id: i64) -> Vec<(String, i32)> {
    order_items::Entity::find()
        .filter(order_items::Column::OrderId.eq(order_id))
        .order_by_asc(order_items::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|i| (i.name, i.seq))
        .collect()
}

async fn insert_pair(
    db: &DatabaseConnection,
    order_id: i64,
    tag_id: i64,
    seq: i32,
) -> setting_order_tags::Model {
    setting_order_tags::ActiveModel {
        order_id: Set(order_id),
        tag_id: Set(tag_id),
        seq: Set(seq),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

/// `(tag_id, seq)` of the join rows of the order, by id.
async fn pair_seqs(db: &DatabaseConnection, order_id: i64) -> Vec<(i64, i32)> {
    setting_order_tags::Entity::find()
        .filter(setting_order_tags::Column::OrderId.eq(order_id))
        .order_by_asc(setting_order_tags::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|p| (p.tag_id, p.seq))
        .collect()
}

fn is_db_error<T: std::fmt::Debug>(result: &Result<T, RepoError>, text: &str) -> bool {
    matches!(result, Err(RepoError::Db(DbErr::Custom(m))) if m.contains(text))
}

pub(crate) fn named(rows: &[(&str, i32)]) -> Vec<(String, i32)> {
    rows.iter().map(|(n, s)| (n.to_string(), *s)).collect()
}

pub(crate) async fn unique_seq_db() -> TestDb {
    let db = db().await;
    db.execute_unprepared("CREATE UNIQUE INDEX uq_order_items_seq ON order_items (order_id, seq)")
        .await
        .unwrap();
    db
}

// ---- hasMany ----

#[tokio::test]
async fn reorder_numbers_the_children_from_one_in_the_given_order() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", 1, true).await;
    let b = insert_item(&db, order.id, "b", 2, true).await;
    let c = insert_item(&db, order.id, "c", 3, true).await;
    let (ctx, logs) = order_context(&db, ALL);
    let items = ctx.repo::<Orders>().has_many(Orders::ITEMS, order.id);

    items.reorder(vec![c.id, a.id, b.id]).await.unwrap();
    assert_eq!(
        seqs_of(&db, order.id).await,
        named(&[("a", 2), ("b", 3), ("c", 1)])
    );
    assert_eq!(
        logs.changes.take(),
        [
            "order_items:edit:3->1",
            "order_items:edit:1->2",
            "order_items:edit:2->3"
        ],
        "changed rows are written in the given order"
    );
    let touched = raw_order(&db, order.id).await;
    assert_ne!(touched.modified, past(), "the parent is touched");

    items.reorder(vec![c.id, b.id, a.id]).await.unwrap();
    assert_eq!(
        logs.changes.take(),
        ["order_items:edit:3->2", "order_items:edit:2->3"],
        "a row that keeps its place is not written"
    );
    logs.hooks.take();

    items.reorder(vec![c.id, b.id, a.id]).await.unwrap();
    assert!(logs.changes.take().is_empty());
    assert!(logs.hooks.take().is_empty());
}

#[tokio::test]
async fn reorder_needs_every_child_exactly_once() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let other = insert_order(&db, "別の注文").await;
    let a = insert_item(&db, order.id, "a", 1, true).await;
    let b = insert_item(&db, order.id, "b", 2, true).await;
    let gone = insert_item(&db, order.id, "gone", 3, false).await;
    let elsewhere = insert_item(&db, other.id, "x", 1, true).await;
    let (ctx, logs) = order_context(&db, ALL);
    let items = ctx.repo::<Orders>().has_many(Orders::ITEMS, order.id);

    assert_eq!(
        codes(items.reorder(vec![b.id, b.id, a.id]).await),
        [("items.1".to_string(), "duplicate")]
    );
    assert_eq!(
        codes(
            items
                .reorder(vec![b.id, elsewhere.id, a.id, gone.id, a.id + 100])
                .await
        ),
        [
            ("items.1".to_string(), "not_found"),
            ("items.3".to_string(), "not_found"),
            ("items.4".to_string(), "not_found"),
        ]
    );
    assert_eq!(
        codes(items.reorder(vec![b.id]).await),
        [("items".to_string(), "incomplete")]
    );
    assert_eq!(
        seqs_of(&db, order.id).await,
        named(&[("a", 1), ("b", 2), ("gone", 3)])
    );
    assert!(logs.changes.take().is_empty());

    items.reorder(vec![b.id, a.id]).await.unwrap();
    assert_eq!(
        seqs_of(&db, order.id).await,
        named(&[("a", 2), ("b", 1), ("gone", 3)]),
        "a soft-deleted child keeps its place"
    );
}

#[tokio::test]
async fn reorder_refuses_a_hidden_child_and_a_missing_order_column() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", 1, true).await;
    insert_item(&db, order.id, "secret", 2, true).await;
    let customer = insert_customer(&db, "顧客", true).await;
    let (ctx, logs) = order_context(&db, ALL);

    let res = ctx
        .repo::<Orders>()
        .has_many(Orders::ITEMS, order.id)
        .reorder(vec![a.id])
        .await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");

    let res = ctx
        .repo::<Customers>()
        .has_many(Customers::NOTES, customer.id)
        .reorder(Vec::new())
        .await;
    assert!(is_db_error(&res, "no order column"), "{res:?}");
    let res = ctx
        .repo::<Orders>()
        .belongs_to_many(Orders::LINKS, order.id)
        .reorder(Vec::new())
        .await;
    assert!(is_db_error(&res, "no order column"), "{res:?}");
    assert!(logs.changes.take().is_empty());
}

#[tokio::test]
async fn reorder_moves_rows_past_a_unique_position_and_reports_each_change_once() {
    let db = unique_seq_db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", 1, true).await;
    let b = insert_item(&db, order.id, "b", 2, true).await;
    let c = insert_item(&db, order.id, "c", 3, true).await;
    insert_item(&db, order.id, "gone", 4, false).await;
    let (ctx, logs) = order_context(&db, ALL);

    ctx.repo::<Orders>()
        .has_many(Orders::ITEMS, order.id)
        .reorder(vec![c.id, a.id, b.id])
        .await
        .unwrap();
    assert_eq!(
        seqs_of(&db, order.id).await,
        named(&[("a", 2), ("b", 3), ("c", 1), ("gone", 4)])
    );
    assert_eq!(logs.hooks.take(), ["c:3->1", "a:1->2", "b:2->3"]);
    assert_eq!(
        logs.changes.take(),
        [
            "order_items:edit:3->1",
            "order_items:edit:1->2",
            "order_items:edit:2->3"
        ]
    );
}

#[tokio::test]
async fn a_hook_that_keeps_the_old_position_fails_the_reorder() {
    let db = unique_seq_db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", 1, true).await;
    let stuck = insert_item(&db, order.id, "stuck", 2, true).await;
    let (ctx, logs) = order_context(&db, ALL);

    let res = ctx
        .repo::<Orders>()
        .has_many(Orders::ITEMS, order.id)
        .reorder(vec![stuck.id, a.id])
        .await;
    assert!(is_db_error(&res, "while being reordered"), "{res:?}");
    assert_eq!(
        seqs_of(&db, order.id).await,
        named(&[("a", 1), ("stuck", 2)])
    );
    assert_eq!(raw_order(&db, order.id).await, order);
    logs.changes.take();
}

#[tokio::test]
async fn reorder_needs_the_edit_scope_of_every_row_it_moves() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "frozen", 1, true).await;
    let b = insert_item(&db, order.id, "b", 2, true).await;
    let c = insert_item(&db, order.id, "c", 3, true).await;
    let (ctx, logs) = order_context(&db, ALL);
    let items = ctx.repo::<Orders>().has_many(Orders::ITEMS, order.id);
    let res = items.update(a.id, rename("x")).await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");

    let res = items.reorder(vec![b.id, a.id, c.id]).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert_eq!(
        seqs_of(&db, order.id).await,
        named(&[("frozen", 1), ("b", 2), ("c", 3)])
    );
    assert!(logs.changes.take().is_empty());

    items.reorder(vec![a.id, c.id, b.id]).await.unwrap();
    assert_eq!(
        seqs_of(&db, order.id).await,
        named(&[("frozen", 1), ("b", 3), ("c", 2)]),
        "a row that keeps its place needs no Edit"
    );
}

#[tokio::test]
async fn reorder_needs_the_child_edit_permission_and_leaves_nothing_on_failure() {
    let db = unique_seq_db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", 1, true).await;
    let b = insert_item(&db, order.id, "b", 2, true).await;
    let no_edit = without(
        ALL,
        "order_items",
        &[
            "entity.order_items.view",
            "entity.order_items.add",
            "entity.order_items.delete",
        ],
    );
    let (ctx, logs) = order_context(&db, &no_edit);

    let res = ctx
        .repo::<Orders>()
        .has_many(Orders::ITEMS, order.id)
        .reorder(vec![b.id, a.id])
        .await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert_eq!(seqs_of(&db, order.id).await, named(&[("a", 1), ("b", 2)]));
    assert_eq!(raw_order(&db, order.id).await, order);
    assert!(logs.changes.take().is_empty());
}

#[tokio::test]
async fn a_new_parent_cannot_reorder() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let (ctx, _) = order_context(&db, ALL);
    let mut edit = ctx
        .repo::<Orders>()
        .insert_relations(orders::ActiveModel {
            customer_id: Set(customer.id),
            title: Set("新しい注文".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let mut items = edit.has_many(Orders::ITEMS);
    let a = items
        .insert(order_items::ActiveModel {
            name: Set("a".to_string()),
            seq: Set(1),
            ..Default::default()
        })
        .await
        .unwrap();
    let res = items.reorder(vec![a.id]).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    let res = edit.belongs_to_many(Orders::TAGS).reorder(Vec::new()).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert!(edit.finish().await.is_err());
    assert!(orders::Entity::find().all(&*db).await.unwrap().is_empty());
}

// ---- belongsToMany ----

#[tokio::test]
async fn reorder_numbers_the_join_rows_by_target() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let other = insert_order(&db, "別の注文").await;
    let t1 = insert_tag(&db, "t1", true).await;
    let t2 = insert_tag(&db, "t2", true).await;
    let t3 = insert_tag(&db, "t3", true).await;
    insert_pair(&db, order.id, t1.id, 1).await;
    insert_pair(&db, order.id, t2.id, 2).await;
    insert_pair(&db, order.id, t3.id, 3).await;
    insert_pair(&db, other.id, t1.id, 5).await;
    let tags_before = master_tags::Entity::find().all(&*db).await.unwrap();
    let (ctx, logs) = order_context(&db, ALL);
    let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);

    assert_eq!(
        codes(tags.reorder(vec![t3.id, t3.id, t1.id]).await),
        [("tags.1".to_string(), "duplicate")]
    );
    assert_eq!(
        codes(tags.reorder(vec![t3.id, t1.id, t2.id + 100]).await),
        [("tags.2".to_string(), "not_found")]
    );
    assert_eq!(
        codes(tags.reorder(vec![t3.id, t1.id]).await),
        [("tags".to_string(), "incomplete")]
    );
    assert!(logs.changes.take().is_empty());

    tags.reorder(vec![t3.id, t1.id, t2.id]).await.unwrap();
    assert_eq!(
        pair_seqs(&db, order.id).await,
        [(t1.id, 2), (t2.id, 3), (t3.id, 1)]
    );
    assert_eq!(pair_seqs(&db, other.id).await, [(t1.id, 5)]);
    assert_eq!(
        logs.changes.take(),
        [
            "setting_order_tags:edit:3->1",
            "setting_order_tags:edit:1->2",
            "setting_order_tags:edit:2->3"
        ]
    );
    assert_eq!(
        master_tags::Entity::find().all(&*db).await.unwrap(),
        tags_before,
        "the targets keep their own order"
    );
    assert_ne!(raw_order(&db, order.id).await.modified, past());
}

// ---- other operations ----

#[tokio::test]
async fn other_operations_keep_the_positions_and_do_not_number_from_the_order_sent() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", 1, true).await;
    let b = insert_item(&db, order.id, "b", 2, true).await;
    let c = insert_item(&db, order.id, "c", 3, true).await;
    let t1 = insert_tag(&db, "t1", true).await;
    let t2 = insert_tag(&db, "t2", true).await;
    let t3 = insert_tag(&db, "t3", true).await;
    let t4 = insert_tag(&db, "t4", true).await;
    insert_pair(&db, order.id, t1.id, 1).await;
    insert_pair(&db, order.id, t2.id, 2).await;
    insert_pair(&db, order.id, t3.id, 3).await;
    let (ctx, _logs) = order_context(&db, ALL);
    let items = ctx.repo::<Orders>().has_many(Orders::ITEMS, order.id);
    let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);

    let d = items
        .append(vec![
            Child::Insert(order_items::ActiveModel {
                seq: Set(7),
                ..item("d")
            }),
            Child::Update(a.id, rename("a2")),
        ])
        .await
        .unwrap()[0];
    items
        .append(vec![
            Child::Update(d, Default::default()),
            Child::Update(c.id, Default::default()),
            Child::Update(b.id, Default::default()),
            Child::Update(a.id, Default::default()),
        ])
        .await
        .unwrap();
    items.delete(b.id).await.unwrap();
    assert_eq!(
        seqs_of(&db, order.id).await,
        named(&[("a2", 1), ("b", 2), ("c", 3), ("d", 7)])
    );

    tags.sync(vec![t3.id, t4.id, t1.id]).await.unwrap();
    assert_eq!(
        pair_seqs(&db, order.id).await,
        [(t1.id, 1), (t3.id, 3), (t4.id, 0)]
    );
    tags.attach(vec![t2.id]).await.unwrap();
    tags.detach(vec![t1.id]).await.unwrap();
    assert_eq!(
        pair_seqs(&db, order.id).await,
        [(t3.id, 3), (t4.id, 0), (t2.id, 0)]
    );
}

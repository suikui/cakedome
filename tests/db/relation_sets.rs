//! hasMany operations on given children and on every child of the parent: `append`, `update`,
//! `delete`, `delete_all` and `nullify`. Children left out of an operation are kept.

use crate::common::Conventions;
use std::sync::{Arc, Mutex};

use cakedome::Context;
use cakedome::association::HasManyOf;
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::policy::{Action, EntityPolicy, TablePolicy};
use cakedome::registry::RepoConfig;
use cakedome::repo::{Child, DefaultRepo, FindOptions, FindQuery, Repo, RepoError};
use cakedome::validate::ValidationInput;
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, DbErr, EntityTrait, QueryOrder,
};

use crate::common::registry;
use crate::entities::{customer_notes, customers, order_items, orders};
use crate::relation_edit::{
    Changes, codes, insert_item, insert_order, item, items_of, raw_order, rename,
};
use crate::support::{Log, context, db, identity, insert_customer, past};

/// Orders and their items (soft delete, NOT NULL foreign key).
struct Orders;

impl Orders {
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
}

impl Repo for Orders {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.conventions().association(Self::ITEMS)
    }
}

impl TablePolicy for Orders {}
impl EntityPolicy for Orders {}

/// Side effects of the item hooks, set by a test.
#[derive(Clone, Default)]
struct Hooks {
    /// After the next delete of an item, moves the item `.0` to the order `.1`.
    move_after_delete: Arc<Mutex<Option<(i64, i64)>>>,
    /// After the next edit of an item, moves the item `.0` to the order `.1`.
    move_after_save: Arc<Mutex<Option<(i64, i64)>>>,
}

/// Items: `scope(View)` hides "secret", `before_find` hides "other_tenant" and `validate`
/// refuses "ng".
struct Items {
    hooks: Hooks,
}

#[async_trait]
impl Repo for Items {
    type Entity = order_items::Entity;

    fn validate(&self, input: &ValidationInput<'_, order_items::Entity>, errors: &mut FieldErrors) {
        if matches!(&input.after.name, Set(name) if name == "ng") {
            errors.add("name", "ng", "使えない名前");
        }
    }

    async fn before_find(
        &self,
        _ctx: &Context,
        query: &mut FindQuery<order_items::Entity>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        query.filter(Condition::all().add(order_items::Column::Name.ne("other_tenant")));
        Ok(())
    }

    async fn after_save(
        &self,
        ctx: &Context,
        _model: &order_items::Model,
        mode: WriteMode,
        _before: Option<&order_items::Model>,
    ) -> Result<(), RepoError> {
        if mode == WriteMode::Edit {
            let moving = self.hooks.move_after_save.lock().unwrap().take();
            if let Some((item, order)) = moving {
                ctx.repo::<Items>()
                    .update(
                        item,
                        order_items::ActiveModel {
                            order_id: Set(order),
                            ..Default::default()
                        },
                    )
                    .await?;
            }
        }
        Ok(())
    }

    async fn after_delete(
        &self,
        ctx: &Context,
        _model: &order_items::Model,
    ) -> Result<(), RepoError> {
        let moving = self.hooks.move_after_delete.lock().unwrap().take();
        if let Some((item, order)) = moving {
            ctx.repo::<Items>()
                .update(
                    item,
                    order_items::ActiveModel {
                        order_id: Set(order),
                        ..Default::default()
                    },
                )
                .await?;
        }
        Ok(())
    }
}

#[async_trait]
impl TablePolicy for Items {
    async fn scope(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::View => Condition::all().add(order_items::Column::Name.ne("secret")),
            _ => Condition::all(),
        })
    }
}

impl EntityPolicy for Items {}

type Notes = DefaultRepo<customer_notes::Entity>;

/// Customers and their notes (hard delete, nullable foreign key).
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

const ALL: &[&str] = &[
    "entity.orders.*",
    "entity.order_items.*",
    "entity.customers.*",
    "entity.customer_notes.*",
];

struct Logs {
    changes: Log,
    hooks: Hooks,
}

fn sets_context(db: &DatabaseConnection, patterns: &[&str]) -> (Context, Logs) {
    let changes = Log::default();
    let hooks = Hooks::default();
    let mut r = registry();
    r.add(Orders);
    r.add(Items {
        hooks: hooks.clone(),
    })
    .conventions();
    r.add(Customers);
    r.add(Notes::new()).conventions();
    r.observe(Changes(changes.clone()));
    r.verify();
    (context(db, identity(patterns), r), Logs { changes, hooks })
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

async fn insert_note(
    db: &DatabaseConnection,
    customer_id: i64,
    body: &str,
) -> customer_notes::Model {
    customer_notes::ActiveModel {
        customer_id: Set(Some(customer_id)),
        body: Set(body.to_string()),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn notes_of(db: &DatabaseConnection) -> Vec<customer_notes::Model> {
    customer_notes::Entity::find()
        .order_by_asc(customer_notes::Column::Id)
        .all(db)
        .await
        .unwrap()
}

fn new_order(customer_id: i64) -> orders::ActiveModel {
    orders::ActiveModel {
        customer_id: Set(customer_id),
        title: Set("新しい注文".to_string()),
        ..Default::default()
    }
}

fn is_db_error<T: std::fmt::Debug>(result: &Result<T, RepoError>, text: &str) -> bool {
    matches!(result, Err(RepoError::Db(DbErr::Custom(m))) if m.contains(text))
}

// ---- given children ----

#[tokio::test]
async fn left_out_children_are_kept_and_an_empty_append_writes_nothing() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let pen = insert_item(&db, order.id, "ペン", true).await;
    let paper = insert_item(&db, order.id, "紙", true).await;
    let (ctx, logs) = sets_context(&db, ALL);
    let items = ctx.repo::<Orders>().has_many(Orders::ITEMS, order.id);

    let ids = items.append(Vec::new()).await.unwrap();
    assert!(ids.is_empty());
    assert_eq!(raw_order(&db, order.id).await, order, "no change, no touch");
    assert!(logs.changes.take().is_empty());

    let ids = items
        .append(vec![Child::Update(paper.id, rename("便箋"))])
        .await
        .unwrap();
    assert_eq!(ids, [paper.id]);
    let stored = items_of(&db, order.id).await;
    assert_eq!(stored[0], pen, "the child left out is not written");
    assert_eq!(stored[1].name, "便箋");
    assert_eq!(logs.changes.take(), ["order_items:edit"]);
    assert!(raw_order(&db, order.id).await.modified > order.modified);
}

#[tokio::test]
async fn update_changes_one_current_child() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let other = insert_order(&db, "別の注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let b = insert_item(&db, order.id, "b", true).await;
    let elsewhere = insert_item(&db, other.id, "elsewhere", true).await;
    let (ctx, logs) = sets_context(&db, ALL);
    let items = ctx.repo::<Orders>().has_many(Orders::ITEMS, order.id);

    let updated = items.update(a.id, rename("a2")).await.unwrap();
    assert_eq!((updated.name.as_str(), updated.order_id), ("a2", order.id));
    let touched = raw_order(&db, order.id).await;
    assert!(touched.modified > order.modified);

    let res = items.update(elsewhere.id, rename("x")).await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    let res = items
        .update(
            b.id,
            order_items::ActiveModel {
                order_id: Set(order.id),
                ..rename("x")
            },
        )
        .await;
    assert!(
        matches!(&res, Err(RepoError::ManagedColumn(c)) if c == "order_id"),
        "{res:?}"
    );
    let res = items
        .update(
            b.id,
            order_items::ActiveModel {
                id: Set(a.id),
                ..rename("x")
            },
        )
        .await;
    assert!(
        matches!(&res, Err(RepoError::ManagedColumn(c)) if c == "id"),
        "{res:?}"
    );
    assert_eq!(
        codes(items.update(b.id, rename("ng")).await),
        [("name".to_string(), "ng")]
    );
    assert_eq!(items.update(b.id, rename("b")).await.unwrap(), b);

    assert_eq!(
        raw_order(&db, order.id).await,
        touched,
        "no change, no touch"
    );
    assert_eq!(items_of(&db, order.id).await[1], b);
    assert_eq!(items_of(&db, other.id).await, [elsewhere]);
    assert_eq!(logs.changes.take(), ["order_items:edit"]);
}

#[tokio::test]
async fn delete_and_delete_all_follow_the_child_lifecycle() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let other = insert_order(&db, "別の注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let b = insert_item(&db, order.id, "b", true).await;
    insert_item(&db, order.id, "c", true).await;
    let elsewhere = insert_item(&db, other.id, "elsewhere", true).await;
    let customer = insert_customer(&db, "顧客", true).await;
    let somebody = insert_customer(&db, "別の顧客", true).await;
    insert_note(&db, customer.id, "n1").await;
    insert_note(&db, customer.id, "n2").await;
    let kept = insert_note(&db, somebody.id, "n3").await;
    let (ctx, logs) = sets_context(&db, ALL);
    let items = ctx.repo::<Orders>().has_many(Orders::ITEMS, order.id);

    items.delete(a.id).await.unwrap();
    let after_one = items_of(&db, order.id).await;
    for id in [a.id, elsewhere.id] {
        let res = items.delete(id).await;
        assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    }
    items.delete_all().await.unwrap();
    ctx.repo::<Customers>()
        .has_many(Customers::NOTES, customer.id)
        .delete_all()
        .await
        .unwrap();

    assert!(!after_one[0].is_active);
    assert_eq!(after_one[1], b, "the other children are kept as they are");
    assert!(items_of(&db, order.id).await.iter().all(|i| !i.is_active));
    assert_eq!(items_of(&db, other.id).await, [elsewhere]);
    assert_eq!(notes_of(&db).await, [kept], "notes are deleted physically");
    assert_eq!(
        logs.changes.take(),
        [
            "order_items:delete",
            "order_items:delete",
            "order_items:delete",
            "customer_notes:delete",
            "customer_notes:delete",
        ]
    );
}

#[tokio::test]
async fn nullify_keeps_the_child_and_needs_a_nullable_foreign_key() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let other = insert_customer(&db, "別の顧客", true).await;
    let n1 = insert_note(&db, customer.id, "n1").await;
    let n2 = insert_note(&db, customer.id, "n2").await;
    let elsewhere = insert_note(&db, other.id, "n3").await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let (ctx, logs) = sets_context(&db, ALL);
    let notes = ctx
        .repo::<Customers>()
        .has_many(Customers::NOTES, customer.id);

    notes.nullify(n1.id).await.unwrap();
    for id in [n1.id, elsewhere.id] {
        let res = notes.nullify(id).await;
        assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    }
    let required = ctx
        .repo::<Orders>()
        .has_many(Orders::ITEMS, order.id)
        .nullify(a.id)
        .await;

    let stored: Vec<(i64, Option<i64>)> = notes_of(&db)
        .await
        .iter()
        .map(|n| (n.id, n.customer_id))
        .collect();
    assert_eq!(
        stored,
        [
            (n1.id, None),
            (n2.id, Some(customer.id)),
            (elsewhere.id, Some(other.id)),
        ]
    );
    assert_eq!(codes(required), [("items".to_string(), "required")]);
    assert_eq!(
        items_of(&db, order.id).await,
        [a],
        "a required foreign key is not cleared, and the child is not deleted instead"
    );
    assert_eq!(logs.changes.take(), ["customer_notes:edit"]);
}

// ---- the boundary of the whole set ----

#[tokio::test]
async fn delete_all_refuses_while_a_child_is_hidden() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let secret = insert_item(&db, order.id, "secret", true).await;
    let (ctx, logs) = sets_context(&db, ALL);
    let items = ctx.repo::<Orders>().has_many(Orders::ITEMS, order.id);

    let res = items.delete_all().await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert_eq!(items_of(&db, order.id).await, [a.clone(), secret.clone()]);
    assert!(logs.changes.take().is_empty());

    let ids = items
        .append(vec![Child::Update(a.id, rename("a2"))])
        .await
        .unwrap();
    assert_eq!(ids, [a.id], "operations on given rows still work");
}

#[tokio::test]
async fn a_child_hidden_by_before_find_blocks_delete_all_even_unchecked() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let hidden = insert_item(&db, order.id, "other_tenant", true).await;
    let (ctx, _) = sets_context(&db, ALL);

    for orders in [ctx.repo::<Orders>(), ctx.repo::<Orders>().unchecked()] {
        let res = orders.has_many(Orders::ITEMS, order.id).delete_all().await;
        assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    }
    assert_eq!(items_of(&db, order.id).await, [a, hidden]);
}

#[tokio::test]
async fn soft_deleted_children_are_not_in_the_set() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    insert_item(&db, order.id, "a", true).await;
    let gone = insert_item(&db, order.id, "gone", false).await;
    let (ctx, logs) = sets_context(&db, ALL);

    ctx.repo::<Orders>()
        .has_many(Orders::ITEMS, order.id)
        .delete_all()
        .await
        .unwrap();

    let items = items_of(&db, order.id).await;
    assert!(!items[0].is_active);
    assert_eq!(items[1], gone);
    assert_eq!(logs.changes.take(), ["order_items:delete"]);
}

// ---- permissions ----

#[tokio::test]
async fn a_new_parent_can_only_add_rows() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let (ctx, _) = sets_context(&db, ALL);
    let orders = ctx.repo::<Orders>();

    let mut edit = orders
        .insert_relations(new_order(customer.id))
        .await
        .unwrap();
    let mut items = edit.has_many(Orders::ITEMS);
    let a = items.insert(item("a")).await.unwrap();
    let res = items.update(a.id, rename("a2")).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    let res = items.delete(a.id).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    let res = items.delete_all().await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    let res = items.nullify(a.id).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert!(edit.finish().await.is_err());
    assert!(orders::Entity::find().all(&*db).await.unwrap().is_empty());

    let mut edit = orders
        .insert_relations(new_order(customer.id))
        .await
        .unwrap();
    let ids = edit
        .has_many(Orders::ITEMS)
        .append(vec![Child::Insert(item("b")), Child::Insert(item("c"))])
        .await
        .unwrap();
    let saved = edit.finish().await.unwrap();
    let stored: Vec<i64> = items_of(&db, saved.id).await.iter().map(|i| i.id).collect();
    assert_eq!(ids, stored);
}

#[tokio::test]
async fn deleting_and_nullifying_need_the_child_permissions() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let customer = insert_customer(&db, "顧客", true).await;
    let n1 = insert_note(&db, customer.id, "n1").await;

    let no_delete = without(
        ALL,
        "order_items",
        &[
            "entity.order_items.view",
            "entity.order_items.add",
            "entity.order_items.edit",
        ],
    );
    let (ctx, _) = sets_context(&db, &no_delete);
    let items = ctx.repo::<Orders>().has_many(Orders::ITEMS, order.id);
    let res = items.delete(a.id).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    let res = items.delete_all().await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");

    let no_edit = without(
        ALL,
        "customer_notes",
        &[
            "entity.customer_notes.view",
            "entity.customer_notes.add",
            "entity.customer_notes.delete",
        ],
    );
    let (ctx, _) = sets_context(&db, &no_edit);
    let res = ctx
        .repo::<Customers>()
        .has_many(Customers::NOTES, customer.id)
        .nullify(n1.id)
        .await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");

    assert_eq!(items_of(&db, order.id).await, [a]);
    assert_eq!(notes_of(&db).await, [n1]);
}

// ---- hooks that change the set ----

#[tokio::test]
async fn a_hook_that_moves_a_child_away_fails_delete_all() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let other = insert_order(&db, "別の注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let b = insert_item(&db, order.id, "b", true).await;
    let (ctx, logs) = sets_context(&db, ALL);
    *logs.hooks.move_after_delete.lock().unwrap() = Some((b.id, other.id));

    let res = ctx
        .repo::<Orders>()
        .has_many(Orders::ITEMS, order.id)
        .delete_all()
        .await;

    assert!(is_db_error(&res, "left the association"), "{res:?}");
    assert_eq!(items_of(&db, order.id).await, [a, b]);
    assert!(items_of(&db, other.id).await.is_empty());
}

#[tokio::test]
async fn a_hook_that_moves_a_child_away_fails_append() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let other = insert_order(&db, "別の注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let b = insert_item(&db, order.id, "b", true).await;
    let (ctx, logs) = sets_context(&db, ALL);
    *logs.hooks.move_after_save.lock().unwrap() = Some((b.id, other.id));

    let res = ctx
        .repo::<Orders>()
        .has_many(Orders::ITEMS, order.id)
        .append(vec![
            Child::Update(a.id, rename("a2")),
            Child::Update(b.id, rename("b2")),
        ])
        .await;
    assert!(is_db_error(&res, "left the association"), "{res:?}");
    assert_eq!(items_of(&db, order.id).await, [a, b]);
    assert!(items_of(&db, other.id).await.is_empty());
}

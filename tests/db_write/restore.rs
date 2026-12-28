//! Soft-deleted rows: reading them (`Find::with_deleted`, `only_deleted`) and putting them back
//! (`Repo::restore`).

use crate::common::Conventions;
use crate::common::PlainDome;

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::observer::{Change, ChangeObserver};
use cakedome::policy::Action;
use cakedome::registry::Registry;
use cakedome::repo::{FindOptions, FindQuery, Loaded, RepoError};
use chrono::Utc;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, Set};

use crate::common::registry;
use crate::entities::{customers, master_tags, order_items, orders};
use crate::support::{
    Log, assert_between, context, db, in_transaction, insert_customer, insert_tag, is_usage_error,
    item_row, order_row, raw_customer, system_context, user,
};

type Customers = PlainDome<customers::Entity>;
type Items = PlainDome<order_items::Entity>;
type Tags = PlainDome<master_tags::Entity>;

struct Orders;

impl Orders {
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
}

impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::CUSTOMER)
            .association(Self::ITEMS)
    }
}

/// Lets only customers whose name starts with `a` be read or deleted, and leaves those that end with
/// `x` out in `before_find`. Logs the hooks and refuses the names of `refuse_before` and
/// `refuse_after`.
#[derive(Default)]
struct HookedCustomers {
    log: Log,
    refuse_before: Option<&'static str>,
    refuse_after: Option<&'static str>,
}

#[async_trait]
impl Dome for HookedCustomers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.conventions()
    }

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all().add(customers::Column::Name.starts_with("a")))
    }

    async fn before_find(
        &self,
        _ctx: &Context,
        query: &mut FindQuery<customers::Entity>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        query.filter(
            Condition::all()
                .not()
                .add(customers::Column::Name.ends_with("x")),
        );
        Ok(())
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        _am: &mut customers::ActiveModel,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log.push("before_save");
        Ok(())
    }

    async fn before_restore(
        &self,
        _ctx: &Context,
        model: &customers::Model,
    ) -> Result<(), RepoError> {
        self.log
            .push(format!("before_restore {} {}", model.name, model.is_active));
        if self.refuse_before == Some(model.name.as_str()) {
            return Err(RepoError::Forbidden);
        }
        Ok(())
    }

    async fn after_restore(
        &self,
        _ctx: &Context,
        model: &customers::Model,
    ) -> Result<(), RepoError> {
        self.log
            .push(format!("after_restore {} {}", model.name, model.is_active));
        if self.refuse_after == Some(model.name.as_str()) {
            return Err(RepoError::Forbidden);
        }
        Ok(())
    }
}

/// Logs the kind and whether each side of the change is there.
struct Recorder(Log);

#[async_trait]
impl ChangeObserver for Recorder {
    fn name(&self) -> &'static str {
        "recorder"
    }

    async fn on_change(&self, _ctx: &Context, change: &Change<'_>) -> Result<(), RepoError> {
        self.0.push(format!(
            "{} {} {}",
            change.kind.as_str(),
            change.before.is_some(),
            change.after.is_some_and(|row| row.contains_key("name")),
        ));
        Ok(())
    }
}

fn customers_context(db: &DatabaseConnection, permissions: &[&str]) -> Context {
    let mut r = registry();
    r.add(Customers::new()).conventions();
    context(db, user(permissions), r)
}

fn hooked_context(db: &DatabaseConnection, dome: HookedCustomers) -> Context {
    let mut r = registry();
    r.observe(Recorder(dome.log.clone()));
    r.add(dome);
    system_context(db, r)
}

fn orders_registry() -> Registry {
    let mut r = registry();
    r.add(Customers::new()).conventions();
    r.add(Items::new()).conventions();
    r.add(Orders);
    r.verify();
    r
}

async fn insert_order(db: &DatabaseConnection, customer_id: i64, active: bool) -> orders::Model {
    orders::ActiveModel {
        is_active: Set(active),
        ..order_row(customer_id, "o")
    }
    .insert(db)
    .await
    .unwrap()
}

async fn insert_item(db: &DatabaseConnection, order_id: i64, name: &str, active: bool) -> i64 {
    order_items::ActiveModel {
        is_active: Set(active),
        ..item_row(order_id, name, 1)
    }
    .insert(db)
    .await
    .unwrap()
    .id
}

fn names(rows: &[Loaded<customers::Model>]) -> Vec<&str> {
    rows.iter().map(|c| c.name.as_str()).collect()
}

fn models<M>(rows: Vec<Loaded<M>>) -> Vec<M> {
    rows.into_iter().map(Loaded::into_model).collect()
}

fn is_not_found<T>(res: &Result<T, RepoError>) -> bool {
    matches!(res, Err(RepoError::NotFound))
}

fn is_forbidden<T>(res: &Result<T, RepoError>) -> bool {
    matches!(res, Err(RepoError::Forbidden))
}

async fn is_active(db: &DatabaseConnection, id: i64) -> bool {
    raw_customer(db, id).await.unwrap().is_active
}

// Reading

#[tokio::test]
async fn with_deleted_and_only_deleted_choose_the_rows() {
    let db = db().await;
    insert_customer(&db, "a", true).await;
    let deleted = insert_customer(&db, "b", false).await;
    let ctx = customers_context(&db, &["entity.customers.view"]);
    let repo = ctx.repo::<Customers>();
    let by_name = customers::Column::Name;

    let all = repo.find().with_deleted().order_by_asc(by_name);
    assert_eq!(names(&all.all().await.unwrap()), ["a", "b"]);
    let only = repo.find().only_deleted().all().await.unwrap();
    assert_eq!(models(only), std::slice::from_ref(&deleted));
    assert_eq!(names(&repo.find().all().await.unwrap()), ["a"]);

    assert_eq!(repo.find().with_deleted().count().await.unwrap(), 2);
    assert_eq!(repo.find().only_deleted().count().await.unwrap(), 1);
    // The last one counts.
    let last = repo.find().with_deleted().only_deleted().count().await;
    assert_eq!(last.unwrap(), 1);

    let ids = repo
        .find()
        .only_deleted()
        .subquery(customers::Column::Id)
        .await
        .unwrap();
    let rows = repo
        .find()
        .with_deleted()
        .filter(customers::Column::Id.in_subquery(ids));
    assert_eq!(models(rows.all().await.unwrap()), [deleted]);
}

#[tokio::test]
async fn deleted_rows_are_read_within_the_permissions_and_before_find() {
    let db = db().await;
    insert_customer(&db, "a", false).await;
    insert_customer(&db, "ax", false).await;
    insert_customer(&db, "b", false).await;

    let ctx = hooked_context(&db, HookedCustomers::default());
    let repo = ctx.repo::<HookedCustomers>();
    let rows = repo.find().with_deleted().all().await.unwrap();
    assert_eq!(names(&rows), ["a"]);
    let rows = repo.find().only_deleted().all().await.unwrap();
    assert_eq!(names(&rows), ["a"]);

    let ctx = customers_context(&db, &["entity.customers.delete"]);
    let res = ctx.repo::<Customers>().find().with_deleted().all().await;
    assert!(is_forbidden(&res), "{res:?}");
}

/// Deleted rows are read of this table only; the contained rows still leave theirs out.
#[tokio::test]
async fn associations_of_deleted_rows_leave_out_their_own_deleted_rows() {
    let db = db().await;
    let gone = insert_customer(&db, "gone", false).await;
    let here = insert_customer(&db, "here", true).await;
    let first = insert_order(&db, gone.id, false).await;
    let second = insert_order(&db, here.id, false).await;
    insert_item(&db, first.id, "1", true).await;
    insert_item(&db, first.id, "2", false).await;
    let ctx = system_context(&db, orders_registry());
    let repo = ctx.repo::<Orders>();

    let rows = repo
        .find()
        .only_deleted()
        .order_by_asc(orders::Column::Id)
        .contain(Orders::CUSTOMER)
        .contain(Orders::ITEMS)
        .with_count(Orders::ITEMS)
        .all()
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows[0].related(Orders::CUSTOMER).unwrap().is_none());
    assert!(rows[1].related(Orders::CUSTOMER).unwrap().is_some());
    let items = rows[0].related(Orders::ITEMS).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "1");
    assert_eq!(rows[0].count(Orders::ITEMS).unwrap(), 1);

    let after = repo
        .find()
        .contain(Orders::ITEMS)
        .only_deleted()
        .all()
        .await;
    assert_eq!(after.unwrap().len(), 2);
    let after = repo.find().contain(Orders::ITEMS).with_deleted().count();
    assert_eq!(after.await.unwrap(), 2);
    let with_items = repo.find().with_deleted().has(Orders::ITEMS).all().await;
    assert_eq!(with_items.unwrap().len(), 1);
    let without = repo.find().with_deleted().doesnt_have(Orders::ITEMS);
    assert_eq!(without.count().await.unwrap(), 1);

    let mut chunks = repo.find().only_deleted().chunk_by_id(1).unwrap();
    let mut ids = Vec::new();
    while let Some(page) = chunks.next_page().await.unwrap() {
        ids.extend(page.iter().map(|order| order.id));
    }
    assert_eq!(ids, [first.id, second.id]);
}

#[tokio::test]
async fn a_table_without_soft_delete_has_no_deleted_rows_to_read_or_restore() {
    let db = db().await;
    let tag = insert_tag(&db, "t", true).await;
    let mut r = registry();
    r.add(Tags::new()).conventions();
    let ctx = system_context(&db, r);
    let repo = ctx.repo::<Tags>();

    let res = repo.find().with_deleted().all().await;
    assert!(is_usage_error(&res), "{res:?}");
    let res = repo.find().only_deleted().count().await;
    assert!(is_usage_error(&res), "{res:?}");
    let res = repo.restore(tag.id).await;
    assert!(is_usage_error(&res), "{res:?}");
}

// Restoring

#[tokio::test]
async fn a_restored_row_is_read_and_saved_like_any_other() {
    let db = db().await;
    let customer = insert_customer(&db, "a", true).await;
    let ctx = customers_context(&db, &["entity.customers.*"]);
    let repo = ctx.repo::<Customers>();
    repo.delete(customer.id).await.unwrap();
    assert!(is_not_found(&repo.get(customer.id).await));

    let from = Utc::now() - chrono::Duration::seconds(1);
    let restored = repo.restore(customer.id).await.unwrap();

    assert_between(restored.modified, from, Utc::now());
    assert_eq!(
        restored,
        customers::Model {
            modified: restored.modified,
            ..customer.clone()
        }
    );
    assert_eq!(repo.get(customer.id).await.unwrap(), restored);
    let renamed = customers::ActiveModel {
        name: Set("b".to_string()),
        ..Default::default()
    };
    let saved = repo.update(customer.id, renamed).await.unwrap();
    assert_eq!(saved.name, "b");
}

#[tokio::test]
async fn restore_needs_the_delete_permission() {
    let db = db().await;
    let customer = insert_customer(&db, "a", false).await;
    let ctx = customers_context(
        &db,
        &[
            "entity.customers.view",
            "entity.customers.add",
            "entity.customers.edit",
        ],
    );
    let res = ctx.repo::<Customers>().restore(customer.id).await;
    assert!(is_forbidden(&res), "{res:?}");
    assert!(!is_active(&db, customer.id).await);

    let ctx = customers_context(&db, &["entity.customers.delete"]);
    ctx.repo::<Customers>().restore(customer.id).await.unwrap();
    assert!(is_active(&db, customer.id).await);
}

#[tokio::test]
async fn only_a_deleted_row_within_reach_is_restored() {
    let db = db().await;
    let active = insert_customer(&db, "a", true).await;
    let outside = insert_customer(&db, "b", false).await;
    let left_out = insert_customer(&db, "ax", false).await;
    let log = Log::default();
    let ctx = hooked_context(
        &db,
        HookedCustomers {
            log: log.clone(),
            ..Default::default()
        },
    );
    let repo = ctx.repo::<HookedCustomers>();

    for id in [active.id, outside.id, left_out.id, 9_999] {
        let res = repo.restore(id).await;
        assert!(is_not_found(&res), "{id}: {res:?}");
    }
    assert!(log.take().is_empty());
    assert_eq!(raw_customer(&db, active.id).await, Some(active));
    assert!(!is_active(&db, outside.id).await);
    assert!(!is_active(&db, left_out.id).await);
}

#[tokio::test]
async fn restore_runs_its_own_hooks_and_the_observers() {
    let db = db().await;
    let customer = insert_customer(&db, "a", false).await;
    let log = Log::default();
    let ctx = hooked_context(
        &db,
        HookedCustomers {
            log: log.clone(),
            ..Default::default()
        },
    );
    let repo = ctx.repo::<HookedCustomers>();
    repo.restore(customer.id).await.unwrap();
    assert_eq!(
        log.take(),
        [
            "before_restore a false",
            "after_restore a true",
            "restore false true"
        ]
    );
}

#[tokio::test]
async fn an_error_of_a_restore_hook_leaves_the_row_deleted() {
    let db = db().await;
    let before = insert_customer(&db, "a1", false).await;
    let after = insert_customer(&db, "a2", false).await;
    let log = Log::default();
    let ctx = hooked_context(
        &db,
        HookedCustomers {
            log: log.clone(),
            refuse_before: Some("a1"),
            refuse_after: Some("a2"),
        },
    );
    let restore = async |id| {
        in_transaction(&ctx, async |tx| {
            tx.repo::<HookedCustomers>().restore(id).await
        })
        .await
    };

    let res = restore(before.id).await;
    assert!(is_forbidden(&res), "{res:?}");
    assert_eq!(log.take(), ["before_restore a1 false"]);
    let res = restore(after.id).await;
    assert!(is_forbidden(&res), "{res:?}");
    assert_eq!(
        log.take(),
        ["before_restore a2 false", "after_restore a2 true"]
    );
    assert_eq!(raw_customer(&db, before.id).await, Some(before));
    assert_eq!(raw_customer(&db, after.id).await, Some(after));
}

#[tokio::test]
async fn restore_joins_the_transaction_it_is_called_in() {
    let db = db().await;
    let customer = insert_customer(&db, "a", false).await;
    let ctx = customers_context(&db, &["entity.customers.*"]);

    let tx = ctx.begin().await.unwrap();
    tx.repo::<Customers>().restore(customer.id).await.unwrap();
    tx.repo::<Customers>().get(customer.id).await.unwrap();
    tx.rollback().await.unwrap();

    assert_eq!(raw_customer(&db, customer.id).await, Some(customer));
}

#[tokio::test]
async fn a_row_whose_unique_values_were_taken_is_not_restored() {
    let db = db().await;
    let mut r = registry();
    r.add(Items::new())
        .conventions()
        .unique([order_items::Column::OrderId, order_items::Column::Name]);
    let ctx = system_context(&db, r);
    let repo = ctx.repo::<Items>();
    let deleted = insert_item(&db, 1, "a", false).await;
    insert_item(&db, 1, "a", false).await;
    let taken = insert_item(&db, 1, "a", true).await;

    match repo.restore(deleted).await {
        Err(RepoError::Validation(errors)) => {
            assert_eq!(errors.0.keys().collect::<Vec<_>>(), ["order_id"]);
            assert_eq!(errors.0["order_id"][0].code, "unique");
        }
        other => panic!("not a validation error: {other:?}"),
    }
    let left = order_items::Entity::find_by_id(deleted).one(&*db).await;
    assert!(!left.unwrap().unwrap().is_active);

    repo.delete(taken).await.unwrap();
    // Another deleted row with the values does not count.
    assert!(repo.restore(deleted).await.unwrap().is_active);
}

/// As in an update, a foreign key that does not change is not checked again.
#[tokio::test]
async fn a_row_is_restored_although_the_row_it_refers_to_is_deleted() {
    let db = db().await;
    let customer = insert_customer(&db, "a", false).await;
    let order = insert_order(&db, customer.id, false).await;
    let item = insert_item(&db, order.id, "1", false).await;
    let ctx = system_context(&db, orders_registry());

    let restored = ctx.repo::<Orders>().restore(order.id).await.unwrap();
    assert!(restored.is_active);
    // The children stay as they are.
    let item = order_items::Entity::find_by_id(item).one(&*db).await;
    assert!(!item.unwrap().unwrap().is_active);
}

//! Which `RepoError` tells what: `Usage` for a mistake in the code of the application, `Db` for an
//! error of the database and `App` for an error of the application's own from a hook.

use std::error::Error;
use std::fmt;

use crate::common::Conventions;
use crate::common::PlainDome;

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::observer::{Change, ChangeObserver};
use cakedome::policy::Action;
use cakedome::repo::{FindOptions, FindQuery, RepoError};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, EntityTrait, Set};

use crate::backend::runs_on;
use crate::common::registry;
use crate::entities::{customers, order_items, orders};
use crate::entity_macro::entity;
use crate::support::{
    db, in_transaction, insert_customer, is_usage_error, raw_customer, system_context,
};

type Customers = PlainDome<customers::Entity>;
type Items = PlainDome<order_items::Entity>;

struct Orders;

impl Orders {
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
    const UNREGISTERED: HasManyOf<Self, Items> =
        HasManyOf::new("unregistered", order_items::Column::OrderId);
}

impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::CUSTOMER)
            .association(Self::ITEMS)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        vec!["unregistered"]
    }
}

#[derive(Debug, PartialEq)]
struct StockError {
    sku: &'static str,
}

impl fmt::Display for StockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "no stock of {}", self.sku)
    }
}

impl Error for StockError {}

/// The place that fails with a `StockError`.
#[derive(Clone, Copy, PartialEq)]
enum At {
    Can,
    BeforeFind,
    BeforeSave,
    AfterSave,
    BeforeDelete,
    Observer,
}

struct Failing(At);

impl Failing {
    fn check(&self, at: At) -> Result<(), RepoError> {
        if self.0 == at {
            return Err(RepoError::app(StockError { sku: "A-1" }));
        }
        Ok(())
    }
}

#[async_trait]
impl Dome for Failing {
    type Entity = customers::Entity;

    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.conventions()
    }

    async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        self.check(At::Can)?;
        Ok(true)
    }

    async fn before_find(
        &self,
        _ctx: &Context,
        _query: &mut FindQuery<customers::Entity>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        self.check(At::BeforeFind)
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        _am: &mut customers::ActiveModel,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.check(At::BeforeSave)
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        _model: &customers::Model,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.check(At::AfterSave)
    }

    async fn before_delete(
        &self,
        _ctx: &Context,
        _model: &customers::Model,
    ) -> Result<(), RepoError> {
        self.check(At::BeforeDelete)
    }
}

#[async_trait]
impl ChangeObserver for Failing {
    fn name(&self) -> &'static str {
        "failing"
    }

    async fn on_change(&self, _ctx: &Context, _change: &Change<'_>) -> Result<(), RepoError> {
        self.check(At::Observer)
    }
}

fn failing_context(db: &DatabaseConnection, at: At) -> Context {
    let mut r = registry();
    r.observe(Failing(at));
    r.add(Failing(at));
    system_context(db, r)
}

fn orders_context(db: &DatabaseConnection) -> Context {
    let mut r = registry();
    r.add(Customers::new()).conventions();
    r.add(Items::new()).conventions();
    r.add(Orders);
    r.verify();
    system_context(db, r)
}

fn renamed(name: &str) -> customers::ActiveModel {
    customers::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    }
}

#[track_caller]
fn assert_stock_error<T: fmt::Debug>(res: Result<T, RepoError>) {
    match res {
        Err(RepoError::App(error)) => {
            assert_eq!(
                error.downcast_ref::<StockError>(),
                Some(&StockError { sku: "A-1" })
            );
        }
        other => panic!("expected App: {other:?}"),
    }
}

#[tokio::test]
async fn an_error_of_the_application_reaches_the_caller() {
    let db = db().await;
    let customer = insert_customer(&db, "a", true).await;

    for at in [At::BeforeSave, At::AfterSave, At::Observer] {
        let ctx = failing_context(&db, at);
        let inserted = in_transaction(&ctx, async |tx| {
            tx.repo::<Failing>().insert(renamed("new")).await
        });
        assert_stock_error(inserted.await);
        let updated = in_transaction(&ctx, async |tx| {
            tx.repo::<Failing>().update(customer.id, renamed("b")).await
        });
        assert_stock_error(updated.await);
    }
    for at in [At::BeforeDelete, At::Observer] {
        let ctx = failing_context(&db, at);
        let deleted = in_transaction(&ctx, async |tx| {
            tx.repo::<Failing>().delete(customer.id).await
        });
        assert_stock_error(deleted.await);
    }
    for at in [At::Can, At::BeforeFind] {
        let ctx = failing_context(&db, at);
        assert_stock_error(ctx.repo::<Failing>().find().all().await);
        assert_stock_error(ctx.repo::<Failing>().get(customer.id).await);
    }

    let rows = customers::Entity::find().all(&*db).await.unwrap();
    assert_eq!(rows, [customer]);
}

#[tokio::test]
async fn an_error_of_the_application_leaves_the_transaction_around_it() {
    let db = db().await;
    let customer = insert_customer(&db, "a", true).await;
    let ctx = failing_context(&db, At::BeforeSave);

    let tx = ctx.begin().await.unwrap();
    let res = tx.repo::<Failing>().update(customer.id, renamed("b")).await;
    assert_stock_error(res);
    let next = tx.repo::<Failing>().get(customer.id).await;
    assert_eq!(next.unwrap(), customer);
    tx.commit().await.unwrap();

    assert_eq!(raw_customer(&db, customer.id).await, Some(customer));
}

#[test]
fn an_error_of_the_application_is_shown_as_itself() {
    let error = RepoError::app(StockError { sku: "A-1" });
    assert_eq!(error.to_string(), "no stock of A-1");
    assert_eq!(RepoError::app("stock is down").to_string(), "stock is down");
    let name = "stock".to_string();
    let error = RepoError::app(format!("{name} is down"));
    assert_eq!(error.to_string(), "stock is down");
}

#[tokio::test]
async fn a_mistake_in_the_code_is_a_usage_error() {
    let db = db().await;
    let customer = insert_customer(&db, "a", true).await;
    let ctx = orders_context(&db);
    let orders = ctx.repo::<Orders>();
    let order = orders
        .insert(orders::ActiveModel {
            customer_id: Set(customer.id),
            title: Set("o".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();

    let twice = orders
        .find()
        .contain(Orders::ITEMS)
        .contain(Orders::ITEMS)
        .all()
        .await;
    assert!(is_usage_error(&twice), "{twice:?}");
    let unregistered = orders.find().has(Orders::UNREGISTERED).all().await;
    assert!(is_usage_error(&unregistered), "{unregistered:?}");
    let unregistered = orders
        .has_many(Orders::UNREGISTERED, order.id)
        .delete_all()
        .await;
    assert!(is_usage_error(&unregistered), "{unregistered:?}");
    let default_path = orders.get_detail(order.id).await;
    assert!(is_usage_error(&default_path), "{default_path:?}");
    let empty_pages = orders.find().chunk_by_id(0).map(|_| ());
    assert!(is_usage_error(&empty_pages), "{empty_pages:?}");

    let rows = orders.find().contain(Orders::ITEMS).all().await.unwrap();
    let not_contained = rows[0]
        .related(Orders::CUSTOMER)
        .map(|_| ())
        .map_err(RepoError::from);
    assert!(is_usage_error(&not_contained), "{not_contained:?}");
}

#[tokio::test]
async fn an_error_of_the_database_is_a_db_error() {
    let db = db().await;
    let ctx = orders_context(&db);
    db.execute_unprepared("DROP TABLE order_items")
        .await
        .unwrap();

    let res = ctx.repo::<Items>().find().all().await;
    assert!(
        matches!(&res, Err(RepoError::Db(e)) if !matches!(e, DbErr::Custom(_))),
        "{res:?}"
    );
}

entity!(parents, "parents", {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
});
entity!(accounts, "accounts", {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
    pub parent_id: i64,
    #[serde(skip)]
    pub secret_code: String,
});

/// So the application shows the user a text of its own for `Db`.
#[tokio::test]
async fn only_a_db_error_has_the_text_of_the_database() {
    let db = db().await;
    for sql in [
        "CREATE TABLE parents (id BIGINT PRIMARY KEY)",
        "CREATE TABLE accounts (id BIGINT PRIMARY KEY, parent_id BIGINT NOT NULL, \
         secret_code VARCHAR(12) NOT NULL, CONSTRAINT one_code UNIQUE (secret_code), \
         CONSTRAINT of_parent FOREIGN KEY (parent_id) REFERENCES parents (id))",
        "INSERT INTO parents VALUES (1)",
        "INSERT INTO accounts VALUES (1, 1, 'taken')",
    ] {
        db.execute_unprepared(sql).await.unwrap();
    }
    let mut r = registry();
    r.add(PlainDome::<parents::Entity>::new());
    r.add(PlainDome::<accounts::Entity>::new());
    let ctx = system_context(&db, r);
    let account = |parent: i64, code: &str| accounts::ActiveModel {
        id: Set(2),
        parent_id: Set(parent),
        secret_code: Set(code.to_string()),
    };
    let accounts = ctx.repo::<PlainDome<accounts::Entity>>();

    let duplicate = accounts.insert(account(1, "taken")).await.unwrap_err();
    assert!(matches!(duplicate, RepoError::Duplicate), "{duplicate:?}");
    assert_eq!(duplicate.to_string(), "value is already in use");

    let parents = ctx.repo::<PlainDome<parents::Entity>>();
    let restricted = parents.purge(1).await.unwrap_err();
    assert!(
        matches!(restricted, RepoError::Restricted),
        "{restricted:?}"
    );
    assert_eq!(restricted.to_string(), "the row is still referenced");

    let error = accounts.insert(account(999, "free")).await.unwrap_err();
    assert!(matches!(error, RepoError::Db(_)), "{error:?}");
    if runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        assert!(error.to_string().contains("of_parent"), "{error}");
    }
}

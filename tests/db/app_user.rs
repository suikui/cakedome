//! The user of the request is a value of the application in the `Context`. The Dome reads it in its
//! permission methods, validation, hooks and observers, and cakedome only follows the answers.

use std::sync::Arc;

use cakedome::Context;
use cakedome::association::BelongsToOf;
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::observer::{Change, ChangeObserver};
use cakedome::policy::{Action, ColumnAccess};
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use cakedome::validate::ValidationInput;
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, Condition, DatabaseConnection};

use crate::common::{Conventions, registry};
use crate::entities::{customers, orders};
use crate::support::{Log, db, insert_customer, raw_customer};

struct AppUser {
    name: &'static str,
    admin: bool,
}

const ALICE: AppUser = AppUser {
    name: "alice",
    admin: false,
};
const ADMIN: AppUser = AppUser {
    name: "admin",
    admin: true,
};

fn name_of(ctx: &Context) -> &'static str {
    ctx.extension::<AppUser>()
        .map_or("nobody", |user| user.name)
}

/// An admin may do everything but delete, and others view and edit the customers of their own name.
/// Nobody sees the customers named `x*`, writes `email` or saves a customer named "refused". Logs
/// the user each method finds.
#[derive(Default)]
struct Customers {
    log: Log,
}

impl Customers {
    fn log(&self, method: &str, ctx: &Context) {
        self.log.push(format!("{method} {}", name_of(ctx)));
    }
}

#[async_trait]
impl Dome for Customers {
    type Entity = customers::Entity;

    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        self.log("can", ctx);
        Ok(match ctx.extension::<AppUser>() {
            Some(user) if user.admin => action != Action::Delete,
            Some(_) => matches!(action, Action::View | Action::Edit),
            None => false,
        })
    }

    async fn row_access(&self, ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        self.log("row_access", ctx);
        let shown = Condition::all().add(customers::Column::Name.not_like("x%"));
        Ok(match ctx.extension::<AppUser>() {
            Some(user) if !user.admin => shown.add(customers::Column::Name.eq(user.name)),
            _ => shown,
        })
    }

    async fn column_access(
        &self,
        ctx: &Context,
    ) -> Result<ColumnAccess<customers::Entity>, RepoError> {
        self.log("column_access", ctx);
        Ok(ColumnAccess::all().read_only(customers::Column::Email))
    }

    async fn validate(
        &self,
        input: &ValidationInput<'_, customers::Entity>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        self.log("validate", input.ctx);
        let admin = input.ctx.extension::<AppUser>().is_some_and(|u| u.admin);
        if !admin && matches!(input.after.account_no, Set(_)) {
            errors.add("account_no", "admin_only", "admin only");
        }
        Ok(())
    }

    async fn before_save(
        &self,
        ctx: &Context,
        am: &mut customers::ActiveModel,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log("before_save", ctx);
        if am.name == Set("refused".to_string()) {
            return Err(RepoError::Forbidden);
        }
        Ok(())
    }

    async fn after_save(
        &self,
        ctx: &Context,
        _model: &customers::Model,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log("after_save", ctx);
        Ok(())
    }
}

struct Observer(Log);

#[async_trait]
impl ChangeObserver for Observer {
    fn name(&self) -> &'static str {
        "observer"
    }

    async fn on_change(&self, ctx: &Context, _change: &Change<'_>) -> Result<(), RepoError> {
        self.0.push(format!("observer {}", name_of(ctx)));
        Ok(())
    }
}

struct Orders;

impl Orders {
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
}

#[async_trait]
impl Dome for Orders {
    type Entity = orders::Entity;

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions().association(Self::CUSTOMER)
    }

    async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(true)
    }
}

fn customers_registry() -> (Registry, Log) {
    let log = Log::default();
    let mut r = registry();
    r.add(Customers { log: log.clone() }).conventions();
    r.add(Orders);
    r.observe(Observer(log.clone()));
    r.verify();
    (r, log)
}

fn setup(db: &DatabaseConnection, user: AppUser) -> (Context, Log) {
    let (r, log) = customers_registry();
    let ctx = Context::new(db.clone(), Arc::new(r)).with_extension(user);
    (ctx, log)
}

fn edit(id: i64) -> customers::ActiveModel {
    customers::ActiveModel {
        id: Unchanged(id),
        ..Default::default()
    }
}

fn rename(id: i64, name: &str) -> customers::ActiveModel {
    customers::ActiveModel {
        name: Set(name.to_string()),
        ..edit(id)
    }
}

fn error_codes<T: std::fmt::Debug>(res: Result<T, RepoError>) -> Vec<(String, &'static str)> {
    match res {
        Err(RepoError::Validation(errors)) => errors
            .0
            .iter()
            .flat_map(|(field, list)| list.iter().map(move |e| (field.clone(), e.code)))
            .collect(),
        other => panic!("expected Validation: {other:?}"),
    }
}

/// The methods logged, each once, in alphabetical order.
fn methods(log: &Log) -> Vec<String> {
    let mut methods = log.take();
    methods.sort();
    methods.dedup();
    methods
}

const BY_ALICE: [&str; 7] = [
    "after_save alice",
    "before_save alice",
    "can alice",
    "column_access alice",
    "observer alice",
    "row_access alice",
    "validate alice",
];

#[tokio::test]
async fn every_method_of_the_dome_finds_the_user() {
    let db = db().await;
    let own = insert_customer(&db, "alice", true).await;
    let (ctx, log) = setup(&db, ALICE);

    ctx.repo::<Customers>()
        .update(own.id, rename(own.id, "alice 2"))
        .await
        .unwrap();

    assert_eq!(methods(&log), BY_ALICE);
}

#[tokio::test]
async fn a_transaction_and_a_savepoint_keep_the_user() {
    let db = db().await;
    let own = insert_customer(&db, "alice", true).await;
    let (ctx, log) = setup(&db, ALICE);

    let tx = ctx.begin().await.unwrap();
    let savepoint = tx.begin().await.unwrap();
    savepoint
        .repo::<Customers>()
        .update(own.id, rename(own.id, "alice 2"))
        .await
        .unwrap();
    savepoint.commit().await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(methods(&log), BY_ALICE);
}

#[tokio::test]
async fn the_answers_of_the_dome_follow_the_user() {
    let db = db().await;
    let alice = insert_customer(&db, "alice", true).await;
    let bob = insert_customer(&db, "bob", true).await;

    let (ctx, _) = setup(&db, ALICE);
    let repo = ctx.repo::<Customers>();
    assert_eq!(
        repo.find().all().await.unwrap(),
        std::slice::from_ref(&alice)
    );
    let res = repo.update(bob.id, rename(bob.id, "b")).await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    let numbered = |id| customers::ActiveModel {
        account_no: Set(Some(7)),
        ..edit(id)
    };
    assert_eq!(
        error_codes(repo.update(alice.id, numbered(alice.id)).await),
        [("account_no".to_string(), "admin_only")]
    );

    let (ctx, _) = setup(&db, ADMIN);
    let repo = ctx.repo::<Customers>();
    assert_eq!(repo.find().count().await.unwrap(), 2);
    let saved = repo.update(alice.id, numbered(alice.id)).await.unwrap();
    assert_eq!(saved.account_no, Some(7));
}

#[tokio::test]
async fn a_refused_action_is_forbidden_without_a_query_with_or_without_a_user() {
    let mut db = db().await;
    let customer = insert_customer(&db, "alice", true).await;
    let queries = Log::default();
    let seen = queries.clone();
    db.set_metric_callback(move |info| seen.push(info.statement.sql.clone()));

    let (r, _) = customers_registry();
    let nobody = Context::new(db.clone(), Arc::new(r));
    let repo = nobody.repo::<Customers>();
    let res = repo.get(customer.id).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    let res = repo.find().count().await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");

    let (ctx, _) = setup(&db, ALICE);
    let res = ctx.repo::<Customers>().delete(customer.id).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert_eq!(queries.take(), Vec::<String>::new());
}

/// The answers given before the user was set are not kept.
#[tokio::test]
async fn a_user_set_later_is_asked_again() {
    let db = db().await;
    let customer = insert_customer(&db, "alice", true).await;
    let (r, _) = customers_registry();
    let ctx = Context::new(db.clone(), Arc::new(r));
    let res = ctx.repo::<Customers>().get(customer.id).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");

    let ctx = ctx.with_extension(ALICE);

    ctx.repo::<Customers>().get(customer.id).await.unwrap();
}

#[tokio::test]
async fn a_user_that_can_do_everything_still_meets_the_other_checks() {
    let db = db().await;
    let shown = insert_customer(&db, "a", true).await;
    let hidden = insert_customer(&db, "x_hidden", true).await;
    let (ctx, _) = setup(&db, ADMIN);
    let repo = ctx.repo::<Customers>();

    let res = repo.get(hidden.id).await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    let email = customers::ActiveModel {
        email: Set(Some("a@example.com".to_string())),
        ..edit(shown.id)
    };
    let res = repo.update(shown.id, email).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    let res = repo.update(shown.id, rename(shown.id, "refused")).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert_eq!(raw_customer(&db, shown.id).await, Some(shown.clone()));

    let order = |customer_id| orders::ActiveModel {
        customer_id: Set(customer_id),
        title: Set("注文".to_string()),
        ..Default::default()
    };
    let orders = ctx.repo::<Orders>();
    for id in [hidden.id, shown.id.max(hidden.id) + 1000] {
        assert_eq!(
            error_codes(orders.insert(order(id)).await),
            [("customer_id".to_string(), "invalid_ref")]
        );
    }
    orders.insert(order(shown.id)).await.unwrap();
}

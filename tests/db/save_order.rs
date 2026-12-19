//! The order of a save: permissions, the current row, the caller's columns, the condition,
//! `before_save`, then validation of the values it produced, Warnings, the write and the hooks
//! after it. And the order of a delete: `before_delete` comes before the reference check.

use crate::common::Conventions;

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf};
use cakedome::dome::{DefaultDome, Dome, DomeConfig};
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::observer::{Change, ChangeObserver};
use cakedome::patch::{PatchError, Patching};
use cakedome::policy::ColumnAccess;
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use cakedome::validate::{ValidationInput, Warning};
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait};
use serde_json::json;

use crate::common::registry;
use crate::entities::{customers, order_items, orders};
use crate::support::{Log, context, db, identity, insert_customer, past, raw_customer};

const ALL: &[&str] = &["entity.*"];

/// `account_no` is read-only for callers; `before_save` fills it in: -1 for a customer named
/// "negative", 7 otherwise, and sets an email taken by another row for one named "dup".
/// `validate` refuses a negative `account_no`; a Warning is raised for `account_no` 7 on a
/// customer named "warn". Every step is logged.
struct Stamped {
    log: Log,
}

#[async_trait]
impl Dome for Stamped {
    type Entity = customers::Entity;

    fn initialize(t: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        t.conventions().unique([customers::Column::Email])
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<customers::Entity>, RepoError> {
        Ok(ColumnAccess::all().read_only(customers::Column::AccountNo))
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut customers::ActiveModel,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log.push("before_save");
        let name = match &am.name {
            Set(name) | Unchanged(name) => name.clone(),
            _ => String::new(),
        };
        am.account_no = Set(Some(if name == "negative" { -1 } else { 7 }));
        if name == "dup" {
            am.email = Set(Some("taken@example.com".to_string()));
        }
        Ok(())
    }

    fn validate(&self, input: &ValidationInput<'_, customers::Entity>, errors: &mut FieldErrors) {
        self.log.push("validate");
        if matches!(input.after.account_no, Set(Some(n)) if n < 0) {
            errors.add("account_no", "negative", "負の口座番号");
        }
    }

    async fn warnings(
        &self,
        _ctx: &Context,
        input: &ValidationInput<'_, customers::Entity>,
    ) -> Result<Vec<Warning>, RepoError> {
        self.log.push("warnings");
        let warn = matches!(&input.after.name, Set(name) if name == "warn")
            && input.after.account_no == Set(Some(7));
        Ok(if warn {
            vec![Warning::new("account_no", "check", "口座番号を確かめる")]
        } else {
            Vec::new()
        })
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        _model: &customers::Model,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log.push("after_save");
        Ok(())
    }
}

struct Observer(Log);

#[async_trait]
impl ChangeObserver for Observer {
    fn name(&self) -> &'static str {
        "observer"
    }

    async fn on_change(&self, _ctx: &Context, _change: &Change<'_>) -> Result<(), RepoError> {
        self.0.push("observer");
        Ok(())
    }
}

fn stamped_context(db: &DatabaseConnection, log: &Log) -> Context {
    let mut r = registry();
    r.add(Stamped { log: log.clone() });
    r.observe(Observer(log.clone()));
    context(db, identity(ALL), r)
}

fn named(name: &str) -> customers::ActiveModel {
    customers::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    }
}

fn renamed(id: i64, name: &str) -> customers::ActiveModel {
    customers::ActiveModel {
        id: Unchanged(id),
        ..named(name)
    }
}

fn error_codes(errors: &FieldErrors) -> Vec<(String, &'static str)> {
    errors
        .0
        .iter()
        .flat_map(|(field, list)| list.iter().map(move |e| (field.clone(), e.code)))
        .collect()
}

fn validation(res: Result<customers::Model, RepoError>) -> Vec<(String, &'static str)> {
    match res {
        Err(RepoError::Validation(errors)) => error_codes(&errors),
        other => panic!("expected Validation: {other:?}"),
    }
}

#[tokio::test]
async fn before_save_runs_before_validation_and_its_values_are_written() {
    let db = db().await;
    let log = Log::default();
    let ctx = stamped_context(&db, &log);
    let repo = ctx.repo::<Stamped>();

    let added = repo.insert(named("a")).await.unwrap();
    assert_eq!(added.account_no, Some(7));
    assert_eq!(
        log.take(),
        ["before_save", "validate", "after_save", "observer"]
    );

    let edited = repo.save(renamed(added.id, "b")).await.unwrap();
    assert_eq!((edited.name.as_str(), edited.account_no), ("b", Some(7)));
    assert_eq!(
        log.take(),
        ["before_save", "validate", "after_save", "observer"]
    );
}

#[tokio::test]
async fn a_read_only_column_from_the_caller_is_refused_before_before_save() {
    let db = db().await;
    let c = insert_customer(&db, "a", true).await;
    let log = Log::default();
    let ctx = stamped_context(&db, &log);
    let repo = ctx.repo::<Stamped>();

    let res = repo
        .save(customers::ActiveModel {
            account_no: Set(c.account_no),
            ..renamed(c.id, "b")
        })
        .await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    let res = repo
        .save_if(
            customers::ActiveModel {
                account_no: Set(Some(7)),
                ..renamed(c.id, "b")
            },
            customers::Column::Name.eq("別人"),
        )
        .await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");

    let patch = repo
        .patch(Some(c.id), &json!({"data": {"account_no": 7}}))
        .await;
    let errors = match patch {
        Err(PatchError::Invalid(errors)) => errors,
        Ok(patch) => match repo.save_patch(patch).await {
            Err(PatchError::Invalid(errors)) => errors,
            other => panic!("expected Invalid: {other:?}"),
        },
        Err(other) => panic!("expected Invalid: {other:?}"),
    };
    assert_eq!(
        error_codes(&errors),
        [("account_no".to_string(), "read_only")]
    );

    assert!(log.take().is_empty());
    assert_eq!(raw_customer(&db, c.id).await, Some(c));
}

#[tokio::test]
async fn a_condition_that_does_not_hold_stops_before_before_save() {
    let db = db().await;
    let c = insert_customer(&db, "a", true).await;
    let log = Log::default();
    let ctx = stamped_context(&db, &log);

    let res = ctx
        .repo::<Stamped>()
        .save_if(renamed(c.id, "b"), customers::Column::Name.eq("別人"))
        .await;

    assert!(matches!(res, Err(RepoError::Conflict)), "{res:?}");
    assert!(log.take().is_empty());
    assert_eq!(raw_customer(&db, c.id).await, Some(c));
}

#[tokio::test]
async fn values_from_before_save_are_validated() {
    let db = db().await;
    let c = insert_customer(&db, "a", true).await;
    customers::ActiveModel {
        name: Set("taken".to_string()),
        email: Set(Some("taken@example.com".to_string())),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(&*db)
    .await
    .unwrap();
    let log = Log::default();
    let ctx = stamped_context(&db, &log);
    let repo = ctx.repo::<Stamped>();

    let res = repo.save(renamed(c.id, "negative")).await;
    assert_eq!(validation(res), [("account_no".to_string(), "negative")]);
    assert_eq!(log.take(), ["before_save", "validate"]);
    let res = repo.save(renamed(c.id, "dup")).await;
    assert_eq!(validation(res), [("email".to_string(), "unique")]);
    assert_eq!(log.take(), ["before_save", "validate"]);
    assert_eq!(raw_customer(&db, c.id).await, Some(c));
}

#[tokio::test]
async fn warnings_see_the_values_from_before_save() {
    let db = db().await;
    let c = insert_customer(&db, "a", true).await;
    let log = Log::default();
    let ctx = stamped_context(&db, &log);
    let repo = ctx.repo::<Stamped>();

    let patch = repo
        .patch(Some(c.id), &json!({"data": {"name": "warn"}}))
        .await
        .unwrap();
    let res = repo.save_patch(patch).await;
    match res {
        Err(PatchError::Warnings(warnings)) => {
            let keys: Vec<&str> = warnings.iter().map(|w| w.key.as_str()).collect();
            assert_eq!(keys, ["account_no.check"]);
        }
        other => panic!("expected Warnings: {other:?}"),
    }
    assert_eq!(log.take(), ["before_save", "validate", "warnings"]);

    let body = json!({"data": {"name": "warn"}, "acceptWarnings": ["account_no.check"]});
    let patch = repo.patch(Some(c.id), &body).await.unwrap();
    let saved = repo.save_patch(patch).await.unwrap();
    assert_eq!(saved.account_no, Some(7));
    assert_eq!(
        log.take(),
        [
            "before_save",
            "validate",
            "warnings",
            "after_save",
            "observer"
        ]
    );
}

#[tokio::test]
async fn an_update_that_writes_nothing_runs_no_hook_or_validation() {
    let db = db().await;
    let mut c = customers::ActiveModel::from(insert_customer(&db, "a", true).await);
    c.account_no = Set(Some(-5));
    let c = c.update(&*db).await.unwrap();
    let log = Log::default();
    let ctx = stamped_context(&db, &log);
    let repo = ctx.repo::<Stamped>();

    let saved = repo
        .save(customers::ActiveModel {
            id: Unchanged(c.id),
            ..Default::default()
        })
        .await
        .unwrap();
    let patch = repo
        .patch(Some(c.id), &json!({"data": {"name": "a"}}))
        .await
        .unwrap();
    repo.save_patch(patch).await.unwrap();

    assert_eq!(saved, c);
    assert!(log.take().is_empty());
    assert_eq!(raw_customer(&db, c.id).await, Some(c));
}

/// Sets `customer_id` of a new order to the one named in its title when it is a number.
struct Retargeting;

impl Retargeting {
    const CUSTOMER: BelongsToOf<Self, DefaultDome<customers::Entity>> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
}

#[async_trait]
impl Dome for Retargeting {
    type Entity = orders::Entity;

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions().association(Self::CUSTOMER)
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut orders::ActiveModel,
        _mode: WriteMode,
        _before: Option<&orders::Model>,
    ) -> Result<(), RepoError> {
        if let Set(title) = &am.title
            && let Ok(id) = title.parse::<i64>()
        {
            am.customer_id = Set(id);
        }
        Ok(())
    }
}

#[tokio::test]
async fn a_reference_set_by_before_save_is_checked() {
    let db = db().await;
    let c = insert_customer(&db, "a", true).await;
    let mut r = registry();
    r.add(DefaultDome::<customers::Entity>::new()).conventions();
    r.add(Retargeting);
    let ctx = context(&db, identity(ALL), r);
    let order = |title: String| orders::ActiveModel {
        customer_id: Set(c.id),
        title: Set(title),
        ..Default::default()
    };

    let res = ctx
        .repo::<Retargeting>()
        .insert(order((c.id + 1000).to_string()))
        .await;
    match res {
        Err(RepoError::Validation(errors)) => assert_eq!(
            error_codes(&errors),
            [("customer_id".to_string(), "invalid_ref")]
        ),
        other => panic!("expected Validation: {other:?}"),
    }
    assert_eq!(orders::Entity::find().all(&*db).await.unwrap(), []);
}

/// Refuses to delete an order titled "locked"; the hook is logged.
struct Guarded {
    log: Log,
}

impl Guarded {
    const ITEMS: HasManyOf<Self, DefaultDome<order_items::Entity>> =
        HasManyOf::new("items", order_items::Column::OrderId);
}

#[async_trait]
impl Dome for Guarded {
    type Entity = orders::Entity;

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions().association(Self::ITEMS)
    }

    async fn before_delete(&self, _ctx: &Context, model: &orders::Model) -> Result<(), RepoError> {
        self.log.push("before_delete");
        if model.title == "locked" {
            return Err(RepoError::Forbidden);
        }
        Ok(())
    }
}

async fn order_with_an_item(db: &DatabaseConnection, title: &str) -> orders::Model {
    let customer = insert_customer(db, "顧客", true).await;
    let order = orders::ActiveModel {
        customer_id: Set(customer.id),
        title: Set(title.to_string()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    order_items::ActiveModel {
        order_id: Set(order.id),
        name: Set("明細".to_string()),
        seq: Set(0),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    order
}

#[tokio::test]
async fn before_delete_comes_before_the_reference_check() {
    let db = db().await;
    let locked = order_with_an_item(&db, "locked").await;
    let open = order_with_an_item(&db, "open").await;
    let log = Log::default();
    let mut r: Registry = registry();
    r.add(Guarded { log: log.clone() });
    r.add(DefaultDome::<order_items::Entity>::new())
        .conventions();
    let ctx = context(&db, identity(ALL), r);
    let repo = ctx.repo::<Guarded>();

    let res = repo.delete(locked.id).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    let res = repo.delete(open.id).await;
    assert!(matches!(res, Err(RepoError::Restricted(_))), "{res:?}");
    assert_eq!(log.take(), ["before_delete", "before_delete"]);
}

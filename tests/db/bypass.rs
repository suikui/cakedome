//! What a system save keeps, what a value set in `before_save` skips and what it does not, and
//! that deleting the children with their parent goes through the child Dome.

use crate::common::Conventions;
use cakedome::Context;
use cakedome::association::HasManyOf;
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::observer::{Change, ChangeObserver};
use cakedome::policy::{Action, ColumnAccess};
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use cakedome::validate::ValidationInput;
use sea_orm::ActiveValue::{self, Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ActiveModelTrait, Condition, DatabaseConnection, EntityTrait};

use crate::common::registry;
use crate::entities::{customers, order_items, orders};
use crate::support::{Log, context, db, insert_customer, past, system_context, user};

fn email_of(am: &customers::ActiveModel) -> Option<String> {
    match &am.email {
        ActiveValue::Set(v) | ActiveValue::Unchanged(v) => v.clone(),
        ActiveValue::NotSet => None,
    }
}

fn mode(mode: WriteMode) -> &'static str {
    match mode {
        WriteMode::Add => "add",
        WriteMode::Edit => "edit",
    }
}

/// `email` is read-only for callers and `validate` rejects one ending with "@hook". `before_save`
/// sets the email "derived@site" for the name "derive" and "derived@hook" for "derive_ng". Every
/// hook is logged.
struct Guarded {
    log: Log,
}

#[async_trait]
impl Dome for Guarded {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn validate(&self, input: &ValidationInput<'_, customers::Entity>, errors: &mut FieldErrors) {
        self.log.push("validate");
        if let ActiveValue::Set(name) | ActiveValue::Unchanged(name) = &input.after.name
            && name == "ng"
        {
            errors.add("name", "ng", "使えない名前");
        }
        if email_of(input.after).is_some_and(|e| e.ends_with("@hook")) {
            errors.add("email", "hook", "フックの値は入力できない");
        }
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut customers::ActiveModel,
        m: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log.push(format!("before_save:{}", mode(m)));
        if let ActiveValue::Set(name) | ActiveValue::Unchanged(name) = &am.name {
            match name.as_str() {
                "derive" => am.email = Set(Some("derived@site".to_string())),
                "derive_ng" => am.email = Set(Some("derived@hook".to_string())),
                _ => {}
            }
        }
        Ok(())
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        _model: &customers::Model,
        m: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log.push(format!("after_save:{}", mode(m)));
        Ok(())
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<customers::Entity>, RepoError> {
        Ok(ColumnAccess::all().read_only(customers::Column::Email))
    }
}

fn guarded_registry(log: &Log) -> Registry {
    let mut r: Registry = registry();
    r.add(Guarded { log: log.clone() }).conventions();
    r.verify();
    r
}

fn guarded(db: &DatabaseConnection, patterns: &[&str]) -> (Context, Log) {
    let log = Log::default();
    let r = guarded_registry(&log);
    (context(db, user(patterns), r), log)
}

fn new_customer(name: &str) -> customers::ActiveModel {
    customers::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    }
}

async fn raw_customer(db: &DatabaseConnection, id: i64) -> customers::Model {
    customers::Entity::find_by_id(id)
        .one(db)
        .await
        .unwrap()
        .unwrap()
}

const HOOKS_ON_ADD: [&str; 3] = ["before_save:add", "validate", "after_save:add"];

#[tokio::test]
async fn a_system_save_runs_validate_and_every_hook() {
    let db = db().await;
    let log = Log::default();
    let ctx = system_context(&db, guarded_registry(&log));
    let repo = ctx.repo::<Guarded>();

    let saved = repo.save(new_customer("u_ok")).await.unwrap();

    assert_eq!(saved.name, "u_ok");
    assert_eq!(log.take(), HOOKS_ON_ADD);

    let refused = repo.save(new_customer("ng")).await;

    assert!(
        matches!(refused, Err(RepoError::Validation(_))),
        "{refused:?}"
    );
    assert_eq!(log.take(), ["before_save:add", "validate"]);
}

fn assert_refused_email(res: Result<customers::Model, RepoError>) {
    match res {
        Err(RepoError::Validation(errors)) => assert_eq!(errors.0["email"][0].code, "hook"),
        other => panic!("expected Validation: {other:?}"),
    }
}

#[tokio::test]
async fn a_value_set_in_before_save_skips_can_write_but_not_validate() {
    let db = db().await;
    let (ctx, log) = guarded(&db, &["entity.customers.*"]);
    let repo = ctx.repo::<Guarded>();

    let mut typed = new_customer("typed");
    typed.email = Set(Some("typed@hook".to_string()));
    let checked = repo.save(typed).await;
    assert!(matches!(checked, Err(RepoError::Forbidden)), "{checked:?}");
    assert!(log.take().is_empty());

    assert_refused_email(repo.save(new_customer("derive_ng")).await);
    assert_eq!(log.take(), ["before_save:add", "validate"]);

    let derived = repo.save(new_customer("derive")).await.unwrap();
    assert_eq!(log.take(), HOOKS_ON_ADD);
    assert_eq!(
        raw_customer(&db, derived.id).await.email.as_deref(),
        Some("derived@site")
    );
}

#[tokio::test]
async fn a_value_set_in_before_save_on_edit_also_skips_can_write_but_not_validate() {
    let db = db().await;
    let c = insert_customer(&db, "before", true).await;
    let (ctx, _log) = guarded(&db, &["entity.customers.*"]);
    let repo = ctx.repo::<Guarded>();
    let rename = |name: &str| customers::ActiveModel {
        id: Unchanged(c.id),
        name: Set(name.to_string()),
        ..Default::default()
    };

    assert_refused_email(repo.save(rename("derive_ng")).await);
    assert_eq!(raw_customer(&db, c.id).await, c);

    repo.save(rename("derive")).await.unwrap();

    assert_eq!(
        raw_customer(&db, c.id).await.email.as_deref(),
        Some("derived@site")
    );
}

/// Order items that refuse deletion in three ways: `can(Delete)` is false when `refuse_can`, the
/// `row_access(Delete)` hides the item named "hidden", and `before_delete` refuses the one named "locked".
/// `before_delete` is logged.
struct Items {
    log: Log,
    refuse_can: bool,
}

#[async_trait]
impl Dome for Items {
    type Entity = order_items::Entity;

    async fn before_delete(
        &self,
        _ctx: &Context,
        model: &order_items::Model,
    ) -> Result<(), RepoError> {
        if model.name == "locked" {
            return Err(RepoError::Forbidden);
        }
        self.log.push(format!("before_delete:{}", model.name));
        Ok(())
    }

    async fn can(&self, _ctx: &Context, action: Action) -> Result<bool, RepoError> {
        Ok(!(self.refuse_can && action == Action::Delete))
    }

    async fn row_access(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::Delete => Condition::all().add(sea_orm::ColumnTrait::ne(
                &order_items::Column::Name,
                "hidden",
            )),
            _ => Condition::all(),
        })
    }
}

struct OrdersDome;

impl OrdersDome {
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
}

impl Dome for OrdersDome {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::ITEMS)
    }
}

/// Logs the table of every change it sees.
struct Tables {
    log: Log,
}

#[async_trait]
impl ChangeObserver for Tables {
    fn name(&self) -> &'static str {
        "tables"
    }

    async fn on_change(&self, _ctx: &Context, change: &Change<'_>) -> Result<(), RepoError> {
        self.log
            .push(format!("{}:{}", change.table, change.kind.as_str()));
        Ok(())
    }
}

struct Setup {
    ctx: Context,
    hooks: Log,
    changes: Log,
}

fn setup<P: Dome>(db: &DatabaseConnection, parent: P, refuse_can: bool) -> Setup {
    let (hooks, changes) = (Log::default(), Log::default());
    let mut r = registry();
    r.add(Items {
        log: hooks.clone(),
        refuse_can,
    })
    .conventions();
    r.add(parent);
    r.observe(Tables {
        log: changes.clone(),
    });
    r.verify();
    Setup {
        ctx: context(db, user(&["entity.orders.*", "entity.order_items.*"]), r),
        hooks,
        changes,
    }
}

async fn insert_order(db: &DatabaseConnection, item_names: &[&str]) -> (orders::Model, Vec<i64>) {
    let c = insert_customer(db, "orderer", true).await;
    let order = orders::ActiveModel {
        customer_id: Set(c.id),
        title: Set("o".to_string()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    let mut ids = Vec::new();
    for name in item_names {
        let item = order_items::ActiveModel {
            order_id: Set(order.id),
            name: Set(name.to_string()),
            is_active: Set(true),
            created: Set(past()),
            modified: Set(past()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
        ids.push(item.id);
    }
    (order, ids)
}

async fn active(db: &DatabaseConnection, order: i64, items: &[i64]) -> (bool, Vec<bool>) {
    let order = orders::Entity::find_by_id(order)
        .one(db)
        .await
        .unwrap()
        .unwrap()
        .is_active;
    let mut out = Vec::new();
    for id in items {
        out.push(
            order_items::Entity::find_by_id(*id)
                .one(db)
                .await
                .unwrap()
                .unwrap()
                .is_active,
        );
    }
    (order, out)
}

async fn delete_with_items(ctx: &Context, order: i64) -> Result<(), RepoError> {
    let tx = ctx.begin().await?;
    let orders = tx.repo::<OrdersDome>();
    orders
        .has_many(OrdersDome::ITEMS, order)
        .delete_all()
        .await?;
    orders.delete(order).await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn deleting_the_children_with_the_parent_stops_at_the_child_permissions() {
    for (names, refuse_can) in [
        (&["a", "b"][..], true),
        (&["a", "hidden"][..], false),
        (&["a", "locked"][..], false),
    ] {
        let db = db().await;
        let (order, items) = insert_order(&db, names).await;
        let s = setup(&db, OrdersDome, refuse_can);

        let deleted = delete_with_items(&s.ctx, order.id).await;

        assert!(deleted.is_err(), "{names:?}: {deleted:?}");
        assert_eq!(
            active(&db, order.id, &items).await,
            (true, vec![true, true]),
            "{names:?}: rolled back"
        );
    }
}

#[tokio::test]
async fn deleting_the_children_with_the_parent_runs_the_child_hooks_and_observers() {
    let db = db().await;
    let (order, items) = insert_order(&db, &["a", "b"]).await;
    let s = setup(&db, OrdersDome, false);

    delete_with_items(&s.ctx, order.id).await.unwrap();

    assert_eq!(
        active(&db, order.id, &items).await,
        (false, vec![false, false])
    );
    assert_eq!(s.hooks.take(), ["before_delete:a", "before_delete:b"]);
    let mut changes = s.changes.take();
    changes.sort();
    assert_eq!(
        changes,
        ["order_items:delete", "order_items:delete", "orders:delete"]
    );
}

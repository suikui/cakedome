//! What `unchecked`, `before_save` and `cascade_callbacks(false)` skip, and what they keep.

use cakedome::Context;
use cakedome::association::HasManyOf;
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::observer::{Change, ChangeObserver};
use cakedome::policy::{Action, ColumnAccess, EntityPolicy, TablePolicy};
use cakedome::registry::{Registry, RepoConfig};
use cakedome::repo::{Repo, RepoError};
use cakedome::validate::ValidationInput;
use sea_orm::ActiveValue::{self, Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ActiveModelTrait, Condition, DatabaseConnection, EntityTrait};

use crate::common::registry;
use crate::entities::{customers, order_items, orders};
use crate::support::{Log, context, db, identity, insert_customer, past};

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

/// `email` is read-only for callers and `validate` rejects one ending with "@hook"; `before_save`
/// sets exactly such an email when the name is "derive". Every hook is logged.
struct Guarded {
    log: Log,
}

#[async_trait]
impl Repo for Guarded {
    type Entity = customers::Entity;

    async fn before_rules(
        &self,
        _ctx: &Context,
        _am: &mut customers::ActiveModel,
        m: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log.push(format!("before_rules:{}", mode(m)));
        Ok(())
    }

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

    async fn after_rules(
        &self,
        _ctx: &Context,
        _am: &customers::ActiveModel,
        m: WriteMode,
        _before: Option<&customers::Model>,
        _errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        self.log.push(format!("after_rules:{}", mode(m)));
        Ok(())
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut customers::ActiveModel,
        m: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log.push(format!("before_save:{}", mode(m)));
        if matches!(&am.name, ActiveValue::Set(n) | ActiveValue::Unchanged(n) if n == "derive") {
            am.email = Set(Some("derived@hook".to_string()));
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

    async fn after_save_commit(
        &self,
        _ctx: &Context,
        _model: &customers::Model,
        m: WriteMode,
    ) -> Result<(), RepoError> {
        self.log.push(format!("commit:{}", mode(m)));
        Ok(())
    }
}

#[async_trait]
impl TablePolicy for Guarded {
    async fn columns(&self, _ctx: &Context) -> Result<ColumnAccess<customers::Entity>, RepoError> {
        Ok(ColumnAccess::all().read_only(customers::Column::Email))
    }
}

impl EntityPolicy for Guarded {}

fn guarded(db: &DatabaseConnection, patterns: &[&str]) -> (Context, Log) {
    let log = Log::default();
    let mut r: Registry = registry();
    r.add(Guarded { log: log.clone() });
    r.verify();
    (context(db, identity(patterns), r), log)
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

const HOOKS_ON_ADD: [&str; 6] = [
    "before_rules:add",
    "validate",
    "after_rules:add",
    "before_save:add",
    "after_save:add",
    "commit:add",
];

#[tokio::test]
async fn an_unchecked_save_still_runs_validate_and_every_hook() {
    let db = db().await;
    let (ctx, log) = guarded(&db, &[]);
    let repo = ctx.repo::<Guarded>().unchecked();

    let saved = repo.save(new_customer("u_ok")).await.unwrap();

    assert_eq!(saved.name, "u_ok");
    assert_eq!(log.take(), HOOKS_ON_ADD);

    let refused = repo.save(new_customer("ng")).await;

    assert!(
        matches!(refused, Err(RepoError::Validation(_))),
        "{refused:?}"
    );
    assert_eq!(
        log.take(),
        ["before_rules:add", "validate", "after_rules:add"]
    );
}

#[tokio::test]
async fn an_unchecked_save_writes_a_column_the_caller_cannot_write() {
    let db = db().await;
    let (ctx, _log) = guarded(&db, &["entity.customers.*"]);
    let mut am = new_customer("u_email");
    am.email = Set(Some("u@example.com".to_string()));

    let checked = ctx.repo::<Guarded>().save(am.clone()).await;
    let unchecked = ctx.repo::<Guarded>().unchecked().save(am).await.unwrap();

    assert!(matches!(checked, Err(RepoError::Forbidden)), "{checked:?}");
    assert_eq!(unchecked.email.as_deref(), Some("u@example.com"));
}

#[tokio::test]
async fn a_value_set_in_before_save_skips_can_write_and_validate() {
    let db = db().await;
    let (ctx, log) = guarded(&db, &["entity.customers.*"]);
    let repo = ctx.repo::<Guarded>();

    let mut typed = new_customer("typed");
    typed.email = Set(Some("typed@hook".to_string()));
    let checked = repo.save(typed.clone()).await;
    let unchecked = ctx.repo::<Guarded>().unchecked().save(typed).await;
    log.take();
    let derived = repo.save(new_customer("derive")).await.unwrap();

    assert!(matches!(checked, Err(RepoError::Forbidden)), "{checked:?}");
    assert!(
        matches!(unchecked, Err(RepoError::Validation(_))),
        "{unchecked:?}"
    );
    assert_eq!(log.take(), HOOKS_ON_ADD);
    assert_eq!(
        raw_customer(&db, derived.id).await.email.as_deref(),
        Some("derived@hook")
    );
}

#[tokio::test]
async fn a_value_set_in_before_save_on_edit_also_skips_can_write_and_validate() {
    let db = db().await;
    let c = insert_customer(&db, "before", true).await;
    let (ctx, _log) = guarded(&db, &["entity.customers.*"]);

    ctx.repo::<Guarded>()
        .save(customers::ActiveModel {
            id: Unchanged(c.id),
            name: Set("derive".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();

    assert_eq!(
        raw_customer(&db, c.id).await.email.as_deref(),
        Some("derived@hook")
    );
}

/// Order items that refuse deletion in three ways: `can(Delete)` is false when `refuse_can`, the
/// Delete scope hides the item named "hidden", and `can_delete` refuses the one named "locked".
/// `before_delete` is logged.
struct Items {
    log: Log,
    refuse_can: bool,
}

#[async_trait]
impl Repo for Items {
    type Entity = order_items::Entity;

    async fn before_delete(
        &self,
        _ctx: &Context,
        model: &order_items::Model,
    ) -> Result<(), RepoError> {
        self.log.push(format!("before_delete:{}", model.name));
        Ok(())
    }
}

#[async_trait]
impl TablePolicy for Items {
    async fn can(&self, _ctx: &Context, action: Action) -> Result<bool, RepoError> {
        Ok(!(self.refuse_can && action == Action::Delete))
    }

    async fn scope(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::Delete => Condition::all().add(sea_orm::ColumnTrait::ne(
                &order_items::Column::Name,
                "hidden",
            )),
            _ => Condition::all(),
        })
    }
}

#[async_trait]
impl EntityPolicy for Items {
    async fn can_delete(
        &self,
        _ctx: &Context,
        model: &order_items::Model,
    ) -> Result<bool, RepoError> {
        Ok(model.name != "locked")
    }
}

struct OrdersRepo;

impl OrdersRepo {
    const ITEMS: HasManyOf<Self, Items> =
        HasManyOf::new("items", order_items::Column::OrderId).dependent(true);
}

impl Repo for OrdersRepo {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.association(Self::ITEMS)
    }
}

impl TablePolicy for OrdersRepo {}
impl EntityPolicy for OrdersRepo {}

struct BulkOrdersRepo;

impl BulkOrdersRepo {
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId)
        .dependent(true)
        .cascade_callbacks(false);
}

impl Repo for BulkOrdersRepo {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.association(Self::ITEMS)
    }
}

impl TablePolicy for BulkOrdersRepo {}
impl EntityPolicy for BulkOrdersRepo {}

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

fn setup<P: Repo + TablePolicy + EntityPolicy>(
    db: &DatabaseConnection,
    parent: P,
    refuse_can: bool,
) -> Setup {
    let (hooks, changes) = (Log::default(), Log::default());
    let mut r = registry();
    r.add(Items {
        log: hooks.clone(),
        refuse_can,
    });
    r.add(parent);
    r.observe(Tables {
        log: changes.clone(),
    });
    r.verify();
    Setup {
        ctx: context(
            db,
            identity(&["entity.orders.*", "entity.order_items.*"]),
            r,
        ),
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

#[tokio::test]
async fn bulk_dependent_deletes_skip_the_child_policy_hooks_and_observers() {
    for (names, refuse_can) in [
        (&["a", "b"][..], true),
        (&["a", "hidden"][..], false),
        (&["a", "locked"][..], false),
    ] {
        let db = db().await;
        let (order, items) = insert_order(&db, names).await;
        let s = setup(&db, BulkOrdersRepo, refuse_can);

        s.ctx
            .repo::<BulkOrdersRepo>()
            .delete(order.id)
            .await
            .unwrap_or_else(|e| panic!("{names:?}: {e:?}"));

        assert_eq!(
            active(&db, order.id, &items).await,
            (false, vec![false, false]),
            "{names:?}"
        );
        assert!(s.hooks.take().is_empty(), "{names:?}: no child hooks");
        assert_eq!(s.changes.take(), ["orders:delete"], "{names:?}");
    }
}

#[tokio::test]
async fn row_by_row_dependent_deletes_stop_at_the_child_policy() {
    for (names, refuse_can) in [
        (&["a", "b"][..], true),
        (&["a", "hidden"][..], false),
        (&["a", "locked"][..], false),
    ] {
        let db = db().await;
        let (order, items) = insert_order(&db, names).await;
        let s = setup(&db, OrdersRepo, refuse_can);

        let deleted = s.ctx.repo::<OrdersRepo>().delete(order.id).await;

        assert!(deleted.is_err(), "{names:?}: {deleted:?}");
        assert_eq!(
            active(&db, order.id, &items).await,
            (true, vec![true, true]),
            "{names:?}: rolled back"
        );
    }
}

#[tokio::test]
async fn row_by_row_dependent_deletes_run_the_child_hooks_and_observers() {
    let db = db().await;
    let (order, items) = insert_order(&db, &["a", "b"]).await;
    let s = setup(&db, OrdersRepo, false);

    s.ctx.repo::<OrdersRepo>().delete(order.id).await.unwrap();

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

//! The system identity passes the default permissions, while the Dome's own permission methods,
//! hooks and checks still apply to it.

use crate::common::Conventions;
use std::sync::Arc;

use cakedome::Context;
use cakedome::association::BelongsToOf;
use cakedome::dome::{DefaultDome, Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::policy::{Action, AuthzMark, BasicIdentity, ColumnAccess, entity_permission};
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, Condition, DatabaseConnection};

use crate::common::registry;
use crate::entities::{customers, orders};
use crate::support::{Log, db, insert_customer, raw_customer};

fn system(db: &DatabaseConnection, registry: Registry) -> Context {
    Context::new(
        BasicIdentity::system(),
        db.clone(),
        AuthzMark::default(),
        Arc::new(registry),
    )
}

/// Never deletes, leaves out customers named `x_*`, keeps `email` read-only and refuses to save a
/// customer named "refused". The save hooks are logged.
#[derive(Default)]
struct Customers {
    log: Log,
}

#[async_trait]
impl Dome for Customers {
    type Entity = customers::Entity;

    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        Ok(action != Action::Delete && ctx.identity().can(&entity_permission::<Self>(action)))
    }

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all().add(customers::Column::Name.not_like("x%")))
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<customers::Entity>, RepoError> {
        Ok(ColumnAccess::all().read_only(customers::Column::Email))
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut customers::ActiveModel,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log.push("before_save");
        if am.name == Set("refused".to_string()) {
            return Err(RepoError::Forbidden);
        }
        Ok(())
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

struct Orders;

impl Orders {
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
}

impl Dome for Orders {
    type Entity = orders::Entity;

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions().association(Self::CUSTOMER)
    }
}

fn rename(id: i64, name: &str) -> customers::ActiveModel {
    customers::ActiveModel {
        id: Unchanged(id),
        name: Set(name.to_string()),
        ..Default::default()
    }
}

fn new_order(customer_id: i64) -> orders::ActiveModel {
    orders::ActiveModel {
        customer_id: Set(customer_id),
        title: Set("注文".to_string()),
        ..Default::default()
    }
}

fn error_codes(res: Result<orders::Model, RepoError>) -> Vec<(String, &'static str)> {
    match res {
        Err(RepoError::Validation(errors)) => errors
            .0
            .iter()
            .flat_map(|(field, list)| list.iter().map(move |e| (field.clone(), e.code)))
            .collect(),
        other => panic!("expected Validation: {other:?}"),
    }
}

#[tokio::test]
async fn the_system_passes_the_default_permissions() {
    let db = db().await;
    let c = insert_customer(&db, "a", true).await;
    let mut r = registry();
    r.add(DefaultDome::<customers::Entity>::new()).conventions();
    let ctx = system(&db, r);
    let repo = ctx.repo::<DefaultDome<customers::Entity>>();

    assert!(ctx.identity().is_system());
    assert_eq!(ctx.identity().user_id(), None);
    assert_eq!(repo.get(c.id).await.unwrap(), c);
    assert_eq!(repo.save(rename(c.id, "b")).await.unwrap().name, "b");
    repo.delete(c.id).await.unwrap();
    assert_eq!(repo.find().count().await.unwrap(), 0);
    assert!(ctx.authz().is_marked());
}

#[tokio::test]
async fn the_system_meets_the_domes_own_refusals() {
    let db = db().await;
    let shown = insert_customer(&db, "a", true).await;
    let hidden = insert_customer(&db, "x_hidden", true).await;
    let log = Log::default();
    let mut r = registry();
    r.add(Customers { log: log.clone() }).conventions();
    let ctx = system(&db, r);
    let repo = ctx.repo::<Customers>();

    let res = repo.delete(shown.id).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    let res = repo.get(hidden.id).await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    assert_eq!(repo.find().count().await.unwrap(), 1);
    let res = repo
        .save(customers::ActiveModel {
            id: Unchanged(shown.id),
            email: Set(Some("a@example.com".to_string())),
            ..Default::default()
        })
        .await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert!(log.take().is_empty());

    let res = repo.save(rename(shown.id, "refused")).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert_eq!(log.take(), ["before_save"]);
    assert_eq!(raw_customer(&db, shown.id).await, Some(shown.clone()));

    assert_eq!(repo.save(rename(shown.id, "b")).await.unwrap().name, "b");
    assert_eq!(log.take(), ["before_save", "after_save"]);
}

#[tokio::test]
async fn the_system_checks_belongs_to_references() {
    let db = db().await;
    let shown = insert_customer(&db, "a", true).await;
    let hidden = insert_customer(&db, "x_hidden", true).await;
    let mut r = registry();
    r.add(Customers::default()).conventions();
    r.add(Orders);
    let ctx = system(&db, r);
    let repo = ctx.repo::<Orders>();
    let missing = shown.id.max(hidden.id) + 1000;

    let invalid_ref = vec![("customer_id".to_string(), "invalid_ref")];
    assert_eq!(
        error_codes(repo.save(new_order(missing)).await),
        invalid_ref
    );
    assert_eq!(
        error_codes(repo.save(new_order(hidden.id)).await),
        invalid_ref
    );
    let saved = repo.save(new_order(shown.id)).await.unwrap();
    assert_eq!(saved.customer_id, shown.id);
}

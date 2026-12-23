//! Defaults of an add `patch` fill only the columns the caller can write. An omitted read-only
//! column stays `NotSet` for `before_save` or the DB to fill.

use crate::common::Conventions;

use cakedome::Context;
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::patch::{PatchError, Patching};
use cakedome::policy::ColumnAccess;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{DatabaseConnection, EntityTrait};
use serde_json::json;

use crate::common::{columns, registry};
use crate::entities::customers;
use crate::support::{Log, context, db, user};

const ALL: &[&str] = &["entity.*"];

/// Customers whose `email` and `account_no` are read-only when `read_only`. `before_save` logs
/// whether each of them is set.
struct Customers {
    read_only: bool,
    log: Log,
}

#[async_trait]
impl Dome for Customers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        t.conventions()
            .default(customers::Column::Email, json!("fixed@example.com"))
            .default(customers::Column::AccountNo, json!(7))
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<customers::Entity>, RepoError> {
        Ok(if self.read_only {
            ColumnAccess::all()
                .read_only(customers::Column::Email)
                .read_only(customers::Column::AccountNo)
        } else {
            ColumnAccess::all()
        })
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut customers::ActiveModel,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        let state = |set: bool| if set { "set" } else { "not set" };
        self.log.push(format!(
            "email {}, account_no {}",
            state(am.email != NotSet),
            state(am.account_no != NotSet)
        ));
        Ok(())
    }
}

fn customers_context(db: &DatabaseConnection, read_only: bool) -> (Context, Log) {
    let log = Log::default();
    let mut r = registry();
    r.add(Customers {
        read_only,
        log: log.clone(),
    });
    r.verify();
    (context(db, user(ALL), r), log)
}

async fn stored(db: &DatabaseConnection, id: i64) -> customers::Model {
    customers::Entity::find_by_id(id)
        .one(db)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn an_omitted_read_only_column_gets_no_default() {
    let db = db().await;
    let (ctx, log) = customers_context(&db, true);
    let repo = ctx.repo::<Customers>();

    let patch = repo
        .patch(None, &columns(json!({"name": "田中"})))
        .await
        .unwrap();
    assert_eq!(
        (patch.am.email.clone(), patch.am.account_no.clone()),
        (NotSet, NotSet)
    );
    let saved = repo.save_patch(patch).await.unwrap();

    assert_eq!(log.take(), ["email not set, account_no not set"]);
    let row = stored(&db, saved.id).await;
    assert_eq!((row.email, row.account_no), (None, None));
}

#[tokio::test]
async fn an_omitted_writable_column_gets_its_default() {
    let db = db().await;
    let (ctx, log) = customers_context(&db, false);
    let repo = ctx.repo::<Customers>();

    let patch = repo
        .patch(None, &columns(json!({"name": "田中"})))
        .await
        .unwrap();
    let saved = repo.save_patch(patch).await.unwrap();

    assert_eq!(log.take(), ["email set, account_no set"]);
    let row = stored(&db, saved.id).await;
    assert_eq!(
        (row.email.as_deref(), row.account_no),
        (Some("fixed@example.com"), Some(7))
    );
}

#[tokio::test]
async fn a_read_only_column_with_its_default_value_is_still_refused() {
    let db = db().await;
    let (ctx, log) = customers_context(&db, true);
    let repo = ctx.repo::<Customers>();

    let in_json = repo
        .patch(None, &columns(json!({"name": "田中", "account_no": 7})))
        .await
        .err();
    match in_json {
        Some(PatchError::Invalid(errors)) => {
            let codes: Vec<&str> = errors.0["account_no"].iter().map(|e| e.code).collect();
            assert_eq!(codes, ["read_only"]);
        }
        other => panic!("expected read_only on account_no: {other:?}"),
    }

    let mut patch = repo
        .patch(None, &columns(json!({"name": "田中"})))
        .await
        .unwrap();
    patch.am.account_no = Set(Some(7));
    let in_code = repo.save_patch(patch).await;

    assert!(
        matches!(in_code, Err(PatchError::Repo(RepoError::Forbidden))),
        "{:?}",
        in_code.err()
    );
    assert!(log.take().is_empty(), "before_save is not called");
    assert!(
        customers::Entity::find()
            .all(&*db)
            .await
            .unwrap()
            .is_empty()
    );
}

/// `before_save` fills the name of a new customer, which has no default and cannot be NULL.
struct NamedCustomers {
    read_only: bool,
    log: Log,
}

#[async_trait]
impl Dome for NamedCustomers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        t.conventions()
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<customers::Entity>, RepoError> {
        Ok(if self.read_only {
            ColumnAccess::all().read_only(customers::Column::Name)
        } else {
            ColumnAccess::all()
        })
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut customers::ActiveModel,
        mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log.push("before_save");
        if mode == WriteMode::Add {
            am.name = Set("named".to_string());
        }
        Ok(())
    }
}

fn named_context(db: &DatabaseConnection, read_only: bool) -> (Context, Log) {
    let log = Log::default();
    let mut r = registry();
    r.add(NamedCustomers {
        read_only,
        log: log.clone(),
    });
    r.verify();
    (context(db, user(ALL), r), log)
}

#[tokio::test]
async fn before_save_fills_an_omitted_required_column_the_caller_cannot_write() {
    let db = db().await;
    let (ctx, log) = named_context(&db, true);
    let repo = ctx.repo::<NamedCustomers>();

    let patch = repo.patch(None, &columns(json!({}))).await.unwrap();
    let saved = repo.save_patch(patch).await.unwrap();

    assert_eq!(log.take(), ["before_save"]);
    assert_eq!(stored(&db, saved.id).await.name, "named");
}

#[tokio::test]
async fn an_omitted_required_column_the_caller_can_write_is_refused_before_before_save() {
    let db = db().await;
    let (ctx, log) = named_context(&db, false);

    let refused = ctx
        .repo::<NamedCustomers>()
        .patch(None, &columns(json!({})))
        .await
        .err();

    match refused {
        Some(PatchError::Invalid(errors)) => {
            let codes: Vec<&str> = errors.0["name"].iter().map(|e| e.code).collect();
            assert_eq!(codes, ["required"]);
        }
        other => panic!("expected required on name: {other:?}"),
    }
    assert!(log.take().is_empty(), "before_save is not called");
}

//! Defaults of an add `patch` fill only the columns the caller can write. An omitted read-only
//! column stays `NotSet` for `before_save` or the DB to fill, and its dynamic default is not
//! computed.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::common::Conventions;

use cakedome::Context;
use cakedome::defaults::DynamicDefault;
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::patch::{PatchError, Patching};
use cakedome::policy::ColumnAccess;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{DatabaseConnection, EntityTrait};
use serde_json::{Value, json};

use crate::common::registry;
use crate::entities::customers;
use crate::support::{Log, context, db, identity};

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

/// Counts its calls.
struct Counted(Arc<AtomicUsize>);

#[async_trait]
impl DynamicDefault for Counted {
    async fn value(&self, _ctx: &Context) -> Result<Value, RepoError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(json!("dynamic@example.com"))
    }
}

fn customers_context(db: &DatabaseConnection, read_only: bool) -> (Context, Log, Arc<AtomicUsize>) {
    let log = Log::default();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut r = registry();
    r.add(Customers {
        read_only,
        log: log.clone(),
    })
    .default_from(customers::Column::Email, Counted(calls.clone()));
    r.verify();
    (context(db, identity(ALL), r), log, calls)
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
    let (ctx, log, calls) = customers_context(&db, true);
    let repo = ctx.repo::<Customers>();

    let patch = repo
        .patch(None, &json!({"data": {"name": "田中"}}))
        .await
        .unwrap();
    assert_eq!(
        (patch.am.email.clone(), patch.am.account_no.clone()),
        (NotSet, NotSet)
    );
    let saved = repo.save_patch(patch).await.unwrap();

    assert_eq!(log.take(), ["email not set, account_no not set"]);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "the dynamic default is not computed"
    );
    let row = stored(&db, saved.id).await;
    assert_eq!((row.email, row.account_no), (None, None));
}

#[tokio::test]
async fn an_omitted_writable_column_gets_the_dynamic_default_before_the_fixed_one() {
    let db = db().await;
    let (ctx, log, calls) = customers_context(&db, false);
    let repo = ctx.repo::<Customers>();

    let patch = repo
        .patch(None, &json!({"data": {"name": "田中"}}))
        .await
        .unwrap();
    let saved = repo.save_patch(patch).await.unwrap();

    assert_eq!(log.take(), ["email set, account_no set"]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let row = stored(&db, saved.id).await;
    assert_eq!(
        (row.email.as_deref(), row.account_no),
        (Some("dynamic@example.com"), Some(7))
    );
}

#[tokio::test]
async fn a_read_only_column_with_its_default_value_is_still_refused() {
    let db = db().await;
    let (ctx, log, _calls) = customers_context(&db, true);
    let repo = ctx.repo::<Customers>();

    let in_json = repo
        .patch(None, &json!({"data": {"name": "田中", "account_no": 7}}))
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
        .patch(None, &json!({"data": {"name": "田中"}}))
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

//! Conditional updates: `update_if` checks the condition after the permission and row_access checks, and
//! changes nothing when it is false.

use crate::common::{PlainDome, User, columns};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use cakedome::Context;
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::observer::{Change, ChangeObserver};
use cakedome::policy::Action;
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbBackend,
    DbErr, EntityTrait, PaginatorTrait,
};
use serde_json::json;

use crate::backend::runs_on;
use crate::entity_macro::entity;
use crate::support::{Log, context, create_table, db, in_transaction, past, user};

mod products {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "products")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        pub price: i64,
        pub version: i32,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub status: String,
        pub is_active: bool,
        pub modified: DateTimeUtc,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

use products::Column::{IsActive, Modified, Status, Version};

const ALL: &[&str] = &["entity.products.*"];

/// Logs the save hooks; `after_save` fails for a row named `fail`. With `arrived`, `before_save`
/// waits up to 500 ms for another save to reach it. Archived rows are outside `row_access(Edit)`;
/// locked rows cannot be edited.
#[derive(Clone, Default)]
struct Products {
    log: Log,
    arrived: Option<Arc<AtomicUsize>>,
}

#[async_trait]
impl Dome for Products {
    type Entity = products::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, products::Entity>) -> DomeConfig<'_, products::Entity> {
        e.soft_deleted_when_false(IsActive)
            .modified_column(Modified)
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        _am: &mut products::ActiveModel,
        _mode: WriteMode,
        before: Option<&products::Model>,
    ) -> Result<(), RepoError> {
        if before.is_some_and(|row| row.status == "locked") {
            return Err(RepoError::Forbidden);
        }
        self.log.push("before_save");
        if let Some(arrived) = &self.arrived {
            arrived.fetch_add(1, Ordering::SeqCst);
            for _ in 0..50 {
                if arrived.load(Ordering::SeqCst) >= 2 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        Ok(())
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        model: &products::Model,
        _mode: WriteMode,
        _before: Option<&products::Model>,
    ) -> Result<(), RepoError> {
        self.log.push("after_save");
        if model.name == "fail" {
            return Err(DbErr::Custom("after_save failed".to_string()).into());
        }
        Ok(())
    }

    async fn row_access(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::Edit => Condition::all().add(Status.ne("archived")),
            _ => Condition::all(),
        })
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

fn product_registry(dome: Products) -> Registry {
    let mut r = Registry::new();
    r.observe(Observer(dome.log.clone()));
    r.add(dome);
    r.verify();
    r
}

/// Creates the table and one product at version 3 in `status`, and returns a Context for
/// `patterns` with its log.
async fn setup(
    db: &DatabaseConnection,
    status: &str,
    patterns: &[&str],
) -> (Context, Log, products::Model) {
    create_table(db, products::Entity).await;
    let row = products::ActiveModel {
        name: Set("品".to_string()),
        price: Set(100),
        version: Set(3),
        status: Set(status.to_string()),
        is_active: Set(true),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    let products = Products::default();
    let log = products.log.clone();
    (
        context(db, user(patterns), product_registry(products)),
        log,
        row,
    )
}

fn priced(id: i64, price: i64) -> products::ActiveModel {
    products::ActiveModel {
        id: Unchanged(id),
        price: Set(price),
        ..Default::default()
    }
}

fn bumped(id: i64, price: i64, version: i32) -> products::ActiveModel {
    products::ActiveModel {
        version: Set(version),
        ..priced(id, price)
    }
}

async fn stored(db: &DatabaseConnection, id: i64) -> products::Model {
    products::Entity::find_by_id(id)
        .one(db)
        .await
        .unwrap()
        .unwrap()
}

async fn patch_of(ctx: &Context, id: i64, input: serde_json::Value) -> products::ActiveModel {
    let input = columns(input);
    ctx.repo::<Products>()
        .patch(Some(id), &input)
        .await
        .unwrap()
}

fn sorted(mut entries: Vec<String>) -> Vec<String> {
    entries.sort();
    entries
}

#[tokio::test]
async fn a_matching_version_saves_once_with_the_usual_hooks() {
    let db = db().await;
    let (ctx, log, row) = setup(&db, "draft", ALL).await;

    let saved = ctx
        .repo::<Products>()
        .update_if(row.id, bumped(row.id, 200, 4), Version.eq(3))
        .await
        .unwrap();

    assert_eq!((saved.price, saved.version), (200, 4));
    assert!(saved.modified > row.modified);
    assert_eq!(stored(&db, row.id).await, saved);
    assert_eq!(
        sorted(log.take()),
        ["after_save", "before_save", "observer"]
    );
}

#[tokio::test]
async fn a_false_condition_is_a_conflict_that_changes_and_calls_nothing() {
    let db = db().await;
    let (ctx, log, row) = setup(&db, "draft", ALL).await;

    let res = ctx
        .repo::<Products>()
        .update_if(row.id, bumped(row.id, 200, 4), Version.eq(2))
        .await;

    assert!(matches!(res, Err(RepoError::Conflict)), "{res:?}");
    assert_eq!(stored(&db, row.id).await, row);
    assert!(log.take().is_empty());
}

#[tokio::test]
async fn the_condition_is_checked_even_when_nothing_changes() {
    let db = db().await;
    let (ctx, _log, row) = setup(&db, "draft", ALL).await;
    let repo = ctx.repo::<Products>();
    let nothing = products::ActiveModel {
        id: Unchanged(row.id),
        ..Default::default()
    };

    for unchanged in [nothing, priced(row.id, row.price)] {
        let res = repo
            .update_if(row.id, unchanged.clone(), Version.eq(2))
            .await;
        assert!(matches!(res, Err(RepoError::Conflict)), "{res:?}");
        assert_eq!(
            repo.update_if(row.id, unchanged, Version.eq(3))
                .await
                .unwrap(),
            row
        );
        assert_eq!(stored(&db, row.id).await, row);
    }
}

#[tokio::test]
async fn a_business_condition_allows_later_saves_while_it_holds() {
    let db = db().await;
    let (ctx, _log, row) = setup(&db, "draft", ALL).await;
    let repo = ctx.repo::<Products>();
    let draft = || Status.eq("draft");

    repo.update_if(row.id, priced(row.id, 200), draft())
        .await
        .unwrap();
    repo.update_if(row.id, priced(row.id, 300), draft())
        .await
        .unwrap();
    repo.update(
        row.id,
        products::ActiveModel {
            id: Unchanged(row.id),
            status: Set("published".to_string()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let res = repo.update_if(row.id, priced(row.id, 400), draft()).await;
    assert!(matches!(res, Err(RepoError::Conflict)), "{res:?}");

    let published_at = |version: i32| {
        Condition::all()
            .add(Status.eq("published"))
            .add(Version.eq(version))
    };
    let res = repo
        .update_if(row.id, priced(row.id, 500), published_at(2))
        .await;
    assert!(matches!(res, Err(RepoError::Conflict)), "{res:?}");
    repo.update_if(row.id, priced(row.id, 600), published_at(3))
        .await
        .unwrap();
    assert_eq!(stored(&db, row.id).await.price, 600);
}

#[tokio::test]
async fn the_modified_time_read_from_the_db_can_be_the_condition() {
    let db = db().await;
    let (ctx, _log, row) = setup(&db, "draft", ALL).await;
    let repo = ctx.repo::<Products>();
    let read = repo.get(row.id).await.unwrap();

    repo.update_if(row.id, priced(row.id, 200), Modified.eq(read.modified))
        .await
        .unwrap();
    let res = repo
        .update_if(row.id, priced(row.id, 300), Modified.eq(read.modified))
        .await;

    assert!(matches!(res, Err(RepoError::Conflict)), "{res:?}");
    assert_eq!(stored(&db, row.id).await.price, 200);
}

#[tokio::test]
async fn update_if_only_updates_an_existing_row() {
    let db = db().await;
    let (ctx, log, row) = setup(&db, "draft", ALL).await;
    let repo = ctx.repo::<Products>();
    let new = products::ActiveModel {
        name: Set("新".to_string()),
        price: Set(1),
        version: Set(1),
        status: Set("draft".to_string()),
        ..Default::default()
    };

    for missing in [new, priced(row.id + 1, 1)] {
        let res = repo.update_if(row.id + 1, missing, Version.eq(3)).await;
        assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    }

    assert_eq!(products::Entity::find().count(&*db).await.unwrap(), 1);
    assert!(log.take().is_empty());
}

#[tokio::test]
async fn rows_outside_row_access_for_edit_are_not_found_whatever_the_condition() {
    let db = db().await;
    let (ctx, _log, archived) = setup(&db, "archived", ALL).await;
    let repo = ctx.repo::<Products>();
    for condition in [Version.eq(3), Version.eq(2)] {
        let res = repo
            .update_if(archived.id, priced(archived.id, 200), condition)
            .await;
        assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    }

    let mut deleted = products::ActiveModel::from(archived.clone());
    deleted.status = Set("draft".to_string());
    deleted.is_active = Set(false);
    deleted.update(&*db).await.unwrap();
    let either = Condition::any()
        .add(IsActive.eq(false))
        .add(IsActive.eq(true));
    for condition in [Condition::all().add(Version.eq(3)), either] {
        let res = repo
            .update_if(archived.id, priced(archived.id, 200), condition)
            .await;
        assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    }
    assert_eq!(stored(&db, archived.id).await.price, 100);
}

#[tokio::test]
async fn permission_errors_come_before_the_condition_and_before_save_after_it() {
    let db = db().await;
    let (ctx, _log, row) = setup(&db, "draft", &["entity.products.view"]).await;
    let res = ctx
        .repo::<Products>()
        .update_if(row.id, priced(row.id, 200), Version.eq(2))
        .await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");

    let db = crate::support::db().await;
    let (ctx, log, locked) = setup(&db, "locked", ALL).await;
    let repo = ctx.repo::<Products>();
    let res = repo
        .update_if(locked.id, priced(locked.id, 200), Version.eq(2))
        .await;
    assert!(matches!(res, Err(RepoError::Conflict)), "{res:?}");
    let res = repo
        .update_if(locked.id, priced(locked.id, 200), Version.eq(3))
        .await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert!(log.take().is_empty());
    assert_eq!(stored(&db, locked.id).await, locked);
}

#[tokio::test]
async fn the_system_keeps_the_condition() {
    let db = db().await;
    let (_ctx, _log, row) = setup(&db, "draft", &[]).await;
    let ctx = context(&db, User::system(), product_registry(Products::default()));

    let res = ctx
        .repo::<Products>()
        .update_if(row.id, priced(row.id, 200), Version.eq(2))
        .await;

    assert!(matches!(res, Err(RepoError::Conflict)), "{res:?}");
    assert_eq!(stored(&db, row.id).await, row);
}

#[tokio::test]
async fn a_failing_after_save_leaves_the_row() {
    let db = db().await;
    let (ctx, log, row) = setup(&db, "draft", ALL).await;
    let failing = products::ActiveModel {
        name: Set("fail".to_string()),
        ..priced(row.id, 200)
    };

    let res = in_transaction(&ctx, async |tx| {
        let repo = tx.repo::<Products>();
        repo.update_if(row.id, failing, Version.eq(3)).await
    })
    .await;

    assert!(matches!(res, Err(RepoError::Db(_))), "{res:?}");
    assert_eq!(stored(&db, row.id).await, row);
    let entries = log.take();
    assert!(entries.contains(&"after_save".to_string()), "{entries:?}");
}

/// Two saves of version 3 to 4 from separate Contexts at once: one wins, the other gets
/// `Conflict` (or `Db` where SQLite cannot take the write lock), and only one change is announced.
#[tokio::test]
async fn racing_saves_of_one_version_do_not_both_succeed() {
    let db = db().await;
    let (_ctx, _log, row) = setup(&db, "draft", ALL).await;
    let arrived = Arc::new(AtomicUsize::new(0));
    let log = Log::default();
    let id = row.id;
    let save = |price: i64| {
        let products = Products {
            log: log.clone(),
            arrived: Some(arrived.clone()),
        };
        let ctx = context(&db, user(ALL), product_registry(products));
        async move {
            ctx.repo::<Products>()
                .update_if(id, bumped(id, price, 4), Version.eq(3))
                .await
                .map(|m| m.price)
        }
    };

    let results = tokio::join!(save(200), save(300));

    let won = match results {
        (Ok(won), Err(RepoError::Conflict | RepoError::Db(_)))
        | (Err(RepoError::Conflict | RepoError::Db(_)), Ok(won)) => won,
        other => panic!("{other:?}"),
    };
    let current = stored(&db, row.id).await;
    assert_eq!((current.price, current.version), (won, 4));
    let entries = log.take();
    assert_eq!(
        entries.iter().filter(|e| *e == "observer").count(),
        1,
        "{entries:?}"
    );
}

// ---- JSON ----

#[tokio::test]
async fn an_update_from_patch_needs_no_modified_time_and_writes_it_only_on_a_change() {
    let db = db().await;
    let (ctx, _log, row) = setup(&db, "draft", ALL).await;
    let repo = ctx.repo::<Products>();

    let am = patch_of(&ctx, row.id, json!({"price": 100})).await;
    assert_eq!(repo.update(row.id, am).await.unwrap(), row);

    let am = patch_of(&ctx, row.id, json!({"price": 200})).await;
    let saved = repo.update(row.id, am).await.unwrap();
    assert_eq!(saved.price, 200);
    assert!(saved.modified > row.modified);
}

#[tokio::test]
async fn the_modified_time_is_no_input() {
    let db = db().await;
    let (ctx, _log, row) = setup(&db, "draft", ALL).await;
    let input = columns(json!({"price": 200, "modified": row.modified.to_rfc3339()}));

    let res = ctx.repo::<Products>().patch(Some(row.id), &input).await;

    match res.err() {
        Some(RepoError::Validation(errors)) => {
            assert_eq!(errors.0.len(), 1);
            assert_eq!(errors.0["modified"][0].code, "read_only");
        }
        other => panic!("expected Validation: {other:?}"),
    }
}

#[tokio::test]
async fn update_if_of_a_patch_returns_a_conflict_on_a_false_condition() {
    let db = db().await;
    let (ctx, log, row) = setup(&db, "draft", ALL).await;
    let repo = ctx.repo::<Products>();
    let am = patch_of(&ctx, row.id, json!({"price": 200})).await;

    let res = repo.update_if(row.id, am, Version.eq(2)).await;

    assert!(matches!(res, Err(RepoError::Conflict)), "{res:?}");
    assert_eq!(stored(&db, row.id).await, row);
    assert!(log.take().is_empty());
}

async fn insert_product(db: &DatabaseConnection, version: i32, status: &str) -> products::Model {
    products::ActiveModel {
        name: Set(format!("品{version}")),
        price: Set(100),
        version: Set(version),
        status: Set(status.to_string()),
        is_active: Set(true),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

#[tokio::test]
async fn updates_refuse_a_patch_whose_key_the_app_changed() {
    let db = db().await;
    let (ctx, log, row) = setup(&db, "draft", ALL).await;
    let other = insert_product(&db, 5, "draft").await;
    let repo = ctx.repo::<Products>();
    let mut am = patch_of(&ctx, row.id, json!({"price": 200})).await;
    am.id = Set(other.id);

    for res in [
        repo.update(row.id, am.clone()).await,
        repo.update_if(row.id, am, Version.eq(3)).await,
    ] {
        assert!(
            matches!(&res, Err(RepoError::ManagedColumn(c)) if c == "id"),
            "{res:?}"
        );
    }
    assert_eq!(stored(&db, row.id).await, row);
    assert_eq!(stored(&db, other.id).await, other);
    assert!(log.take().is_empty());
}

#[tokio::test]
async fn update_if_checks_the_condition_on_the_row_the_app_set_in_a_patch() {
    let db = db().await;
    let (ctx, log, row) = setup(&db, "draft", ALL).await;
    let other = insert_product(&db, 5, "draft").await;
    let repo = ctx.repo::<Products>();
    let mut am = patch_of(&ctx, row.id, json!({"price": 200})).await;
    am.id = Set(other.id);

    let res = repo.update_if(other.id, am, Version.eq(3)).await;

    assert!(matches!(res, Err(RepoError::Conflict)), "{res:?}");
    assert_eq!(stored(&db, row.id).await, row);
    assert_eq!(stored(&db, other.id).await, other);
    assert!(log.take().is_empty());
}

#[tokio::test]
async fn a_patch_with_a_changed_key_cannot_reach_a_row_outside_the_edit_scope() {
    let db = db().await;
    let (ctx, log, row) = setup(&db, "draft", ALL).await;
    let archived = insert_product(&db, 5, "archived").await;
    let repo = ctx.repo::<Products>();
    let mut am = patch_of(&ctx, row.id, json!({"price": 200})).await;
    am.id = Set(archived.id);

    let res = repo.update(archived.id, am).await;

    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    assert_eq!(stored(&db, row.id).await, row);
    assert_eq!(stored(&db, archived.id).await, archived);
    assert!(log.take().is_empty());
}

entity!(edits, "edits", {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub version: i32,
    pub modified: DateTimeUtc,
});

/// The time is the same after an update, and also after a `touch` of the row.
#[tokio::test]
async fn in_a_column_of_whole_seconds_only_a_version_refuses_an_old_save() {
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    let db = db().await;
    let sql = match db.get_database_backend() {
        DbBackend::Postgres => {
            "CREATE TABLE edits (id BIGSERIAL PRIMARY KEY, version INT NOT NULL, \
             modified TIMESTAMPTZ(0) NOT NULL)"
        }
        _ => {
            "CREATE TABLE edits (id BIGINT AUTO_INCREMENT PRIMARY KEY, version INT NOT NULL, \
             modified DATETIME NOT NULL)"
        }
    };
    db.execute_unprepared(sql).await.unwrap();
    let mut r = Registry::new();
    r.add(PlainDome::<edits::Entity>::new())
        .modified_column(edits::Column::Modified);
    r.verify();
    let ctx = context(&db, user(&["*"]), r);
    let repo = ctx.repo::<PlainDome<edits::Entity>>();
    let version = |version| edits::ActiveModel {
        version: Set(version),
        ..Default::default()
    };

    // The second can change in between. Then it tries again.
    for _ in 0..20 {
        let read = repo.insert(version(0)).await.unwrap();
        let is_unchanged = || edits::Column::Modified.eq(read.modified);
        repo.update_if(read.id, version(1), is_unchanged())
            .await
            .unwrap();
        if repo.touch(read.id).await.unwrap().modified != read.modified {
            continue;
        }

        let old = edits::Column::Version.eq(read.version);
        let by_version = repo.update_if(read.id, version(1), old).await;
        assert!(
            matches!(by_version, Err(RepoError::Conflict)),
            "{by_version:?}"
        );
        let by_time = repo.update_if(read.id, version(9), is_unchanged()).await;
        assert_eq!(by_time.unwrap().version, 9);
        return;
    }
    panic!("the second changed every time");
}

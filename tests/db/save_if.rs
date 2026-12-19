//! Conditional saves: `save_if`, `save_patch_if`, `edit_relations_if` and `only_if` check the
//! condition on the locked row, after the permission and scope checks, and change nothing when it
//! is false.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use cakedome::Context;
use cakedome::association::HasManyOf;
use cakedome::marshal::WriteMode;
use cakedome::observer::{Change, ChangeObserver};
use cakedome::patch::{Patch, PatchError, Patching};
use cakedome::policy::{Action, EntityPolicy, TablePolicy};
use cakedome::registry::{Registry, RepoConfig};
use cakedome::repo::{DefaultRepo, Repo, RepoError};
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, DbErr, EntityTrait,
    PaginatorTrait, QueryFilter,
};
use serde_json::json;

use crate::entities::{customer_notes, customers};
use crate::support::{Log, context, create_table, db, identity, insert_customer, past};

mod products {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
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
/// waits up to 500 ms for another save to reach it.
#[derive(Clone, Default)]
struct Products {
    log: Log,
    arrived: Option<Arc<AtomicUsize>>,
}

#[async_trait]
impl Repo for Products {
    type Entity = products::Entity;

    fn initialize(e: RepoConfig<'_, products::Entity>) -> RepoConfig<'_, products::Entity> {
        e.soft_delete(IsActive).modified_column(Modified)
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        _am: &mut products::ActiveModel,
        _mode: WriteMode,
        _before: Option<&products::Model>,
    ) -> Result<(), RepoError> {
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

    async fn after_save_commit(
        &self,
        _ctx: &Context,
        _model: &products::Model,
        _mode: WriteMode,
    ) -> Result<(), RepoError> {
        self.log.push("after_save_commit");
        Ok(())
    }
}

/// Archived rows are outside the edit scope; locked rows cannot be edited.
#[async_trait]
impl TablePolicy for Products {
    async fn scope(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::Edit => Condition::all().add(Status.ne("archived")),
            _ => Condition::all(),
        })
    }
}

#[async_trait]
impl EntityPolicy for Products {
    async fn can_edit(
        &self,
        _ctx: &Context,
        before: &products::Model,
        _after: &products::ActiveModel,
    ) -> Result<bool, RepoError> {
        Ok(before.status != "locked")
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

fn product_registry(repo: Products) -> Registry {
    let mut r = Registry::new(&[], &[]);
    r.observe(Observer(repo.log.clone()));
    r.add(repo);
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
        context(db, identity(patterns), product_registry(products)),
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

async fn patch_of(ctx: &Context, id: Option<i64>, body: serde_json::Value) -> Patch<Products> {
    ctx.repo::<Products>().patch(id, &body).await.unwrap()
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
        .save_if(bumped(row.id, 200, 4), Version.eq(3))
        .await
        .unwrap();

    assert_eq!((saved.price, saved.version), (200, 4));
    assert!(saved.modified > row.modified);
    assert_eq!(stored(&db, row.id).await, saved);
    assert_eq!(
        sorted(log.take()),
        ["after_save", "after_save_commit", "before_save", "observer"]
    );
}

#[tokio::test]
async fn a_false_condition_is_a_conflict_that_changes_and_calls_nothing() {
    let db = db().await;
    let (ctx, log, row) = setup(&db, "draft", ALL).await;

    let res = ctx
        .repo::<Products>()
        .save_if(bumped(row.id, 200, 4), Version.eq(2))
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
    let unchanged = || products::ActiveModel {
        id: Unchanged(row.id),
        ..Default::default()
    };

    let res = repo.save_if(unchanged(), Version.eq(2)).await;
    assert!(matches!(res, Err(RepoError::Conflict)), "{res:?}");
    assert_eq!(repo.save_if(unchanged(), Version.eq(3)).await.unwrap(), row);
    assert_eq!(stored(&db, row.id).await, row);
}

#[tokio::test]
async fn a_business_condition_allows_later_saves_while_it_holds() {
    let db = db().await;
    let (ctx, _log, row) = setup(&db, "draft", ALL).await;
    let repo = ctx.repo::<Products>();
    let draft = || Status.eq("draft");

    repo.save_if(priced(row.id, 200), draft()).await.unwrap();
    repo.save_if(priced(row.id, 300), draft()).await.unwrap();
    repo.save(products::ActiveModel {
        id: Unchanged(row.id),
        status: Set("published".to_string()),
        ..Default::default()
    })
    .await
    .unwrap();
    let res = repo.save_if(priced(row.id, 400), draft()).await;
    assert!(matches!(res, Err(RepoError::Conflict)), "{res:?}");

    let published_at = |version: i32| {
        Condition::all()
            .add(Status.eq("published"))
            .add(Version.eq(version))
    };
    let res = repo.save_if(priced(row.id, 500), published_at(2)).await;
    assert!(matches!(res, Err(RepoError::Conflict)), "{res:?}");
    repo.save_if(priced(row.id, 600), published_at(3))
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

    repo.save_if(priced(row.id, 200), Modified.eq(read.modified))
        .await
        .unwrap();
    let res = repo
        .save_if(priced(row.id, 300), Modified.eq(read.modified))
        .await;

    assert!(matches!(res, Err(RepoError::Conflict)), "{res:?}");
    assert_eq!(stored(&db, row.id).await.price, 200);
}

#[tokio::test]
async fn save_if_only_updates_an_existing_row() {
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

    let res = repo.save_if(new, Version.eq(1)).await;
    assert!(matches!(res, Err(RepoError::Db(_))), "{res:?}");
    let res = repo.save_if(priced(row.id + 1, 1), Version.eq(3)).await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");

    assert_eq!(products::Entity::find().count(&*db).await.unwrap(), 1);
    assert!(log.take().is_empty());
}

#[tokio::test]
async fn rows_outside_the_edit_scope_are_not_found_whatever_the_condition() {
    let db = db().await;
    let (ctx, _log, archived) = setup(&db, "archived", ALL).await;
    let repo = ctx.repo::<Products>();
    for condition in [Version.eq(3), Version.eq(2)] {
        let res = repo.save_if(priced(archived.id, 200), condition).await;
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
        let res = repo.save_if(priced(archived.id, 200), condition).await;
        assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    }
    assert_eq!(stored(&db, archived.id).await.price, 100);
}

#[tokio::test]
async fn permission_errors_come_before_the_condition() {
    let db = db().await;
    let (ctx, _log, row) = setup(&db, "draft", &["entity.products.view"]).await;
    let res = ctx
        .repo::<Products>()
        .save_if(priced(row.id, 200), Version.eq(2))
        .await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");

    let db = crate::support::db().await;
    let (ctx, _log, locked) = setup(&db, "locked", ALL).await;
    let res = ctx
        .repo::<Products>()
        .save_if(priced(locked.id, 200), Version.eq(2))
        .await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
}

#[tokio::test]
async fn unchecked_keeps_the_condition() {
    let db = db().await;
    let (ctx, _log, row) = setup(&db, "draft", &[]).await;

    let res = ctx
        .repo::<Products>()
        .unchecked()
        .save_if(priced(row.id, 200), Version.eq(2))
        .await;

    assert!(matches!(res, Err(RepoError::Conflict)), "{res:?}");
    assert_eq!(stored(&db, row.id).await, row);
}

#[tokio::test]
async fn a_failing_after_save_leaves_the_row_and_no_commit_notice() {
    let db = db().await;
    let (ctx, log, row) = setup(&db, "draft", ALL).await;
    let failing = products::ActiveModel {
        name: Set("fail".to_string()),
        ..priced(row.id, 200)
    };

    let res = ctx.repo::<Products>().save_if(failing, Version.eq(3)).await;

    assert!(matches!(res, Err(RepoError::Db(_))), "{res:?}");
    assert_eq!(stored(&db, row.id).await, row);
    let entries = log.take();
    assert!(entries.contains(&"after_save".to_string()), "{entries:?}");
    assert!(
        !entries.contains(&"after_save_commit".to_string()),
        "{entries:?}"
    );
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
        let ctx = context(&db, identity(ALL), product_registry(products));
        async move {
            ctx.repo::<Products>()
                .save_if(bumped(id, price, 4), Version.eq(3))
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
    for once in ["after_save_commit", "observer"] {
        assert_eq!(
            entries.iter().filter(|e| *e == once).count(),
            1,
            "{entries:?}"
        );
    }
}

// ---- JSON ----

#[tokio::test]
async fn save_patch_needs_no_modified_time_and_writes_it_only_on_a_change() {
    let db = db().await;
    let (ctx, _log, row) = setup(&db, "draft", ALL).await;
    let repo = ctx.repo::<Products>();

    let p = repo
        .patch(Some(row.id), &json!({"data": {"price": 100}}))
        .await
        .unwrap();
    assert_eq!(repo.save_patch(p).await.unwrap(), row);

    let p = repo
        .patch(Some(row.id), &json!({"data": {"price": 200}}))
        .await
        .unwrap();
    let saved = repo.save_patch(p).await.unwrap();
    assert_eq!(saved.price, 200);
    assert!(saved.modified > row.modified);
}

#[tokio::test]
async fn a_top_level_modified_time_is_refused() {
    let db = db().await;
    let (ctx, _log, row) = setup(&db, "draft", ALL).await;
    let body = json!({"data": {"price": 200}, "modified": row.modified.to_rfc3339()});

    let err = ctx
        .repo::<Products>()
        .patch(Some(row.id), &body)
        .await
        .err();

    assert!(matches!(err, Some(PatchError::BadRequest(_))), "{err:?}");
}

#[tokio::test]
async fn save_patch_if_returns_the_current_row_on_a_false_condition() {
    let db = db().await;
    let (ctx, log, row) = setup(&db, "draft", ALL).await;
    let repo = ctx.repo::<Products>();
    let p = repo
        .patch(Some(row.id), &json!({"data": {"price": 200}}))
        .await
        .unwrap();

    match repo.save_patch_if(p, Version.eq(2)).await {
        Err(PatchError::Conflict { current }) => {
            assert_eq!(
                (current["price"].clone(), current["version"].clone()),
                (json!(100), json!(3))
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(stored(&db, row.id).await, row);
    assert!(log.take().is_empty());
}

#[tokio::test]
async fn save_patch_if_keeps_the_target_and_the_accepted_warnings() {
    let db = db().await;
    create_table(&db, products::Entity).await;
    let mut r = Registry::new(&[], &[]);
    r.add(Products::default())
        .warn_duplicate([products::Column::Name]);
    r.verify();
    let ctx = context(&db, identity(ALL), r);
    let repo = ctx.repo::<Products>();
    let add =
        |name: &str| json!({"data": {"name": name, "price": 1, "version": 1, "status": "draft"}});
    repo.save_patch(patch_of(&ctx, None, add("a")).await)
        .await
        .unwrap();
    let second = repo
        .save_patch(patch_of(&ctx, None, add("b")).await)
        .await
        .unwrap();
    let rename =
        |accept: serde_json::Value| json!({"data": {"name": "a"}, "acceptWarnings": accept});

    let p = patch_of(&ctx, Some(second.id), rename(json!([]))).await;
    let res = repo.save_patch_if(p, Version.eq(1)).await;
    assert!(matches!(res, Err(PatchError::Warnings(_))), "{res:?}");
    let p = patch_of(&ctx, Some(second.id), rename(json!(["name.duplicate"]))).await;
    let saved = repo.save_patch_if(p, Version.eq(1)).await.unwrap();
    assert_eq!((saved.id, saved.name.as_str()), (second.id, "a"));
    assert_eq!(stored(&db, second.id).await.name, "a");
}

// ---- association edits ----

type Notes = DefaultRepo<customer_notes::Entity>;

struct NotedCustomers;

impl NotedCustomers {
    const NOTES: HasManyOf<Self, Notes> =
        HasManyOf::new("notes", customer_notes::Column::CustomerId);
}

impl Repo for NotedCustomers {
    type Entity = customers::Entity;

    fn initialize(e: RepoConfig<'_, customers::Entity>) -> RepoConfig<'_, customers::Entity> {
        use customers::Column::{Created, IsActive, Modified};
        e.soft_delete(IsActive)
            .created_column(Created)
            .modified_column(Modified)
            .association(Self::NOTES)
    }
}

impl TablePolicy for NotedCustomers {}

/// A customer named 凍結 cannot be edited.
#[async_trait]
impl EntityPolicy for NotedCustomers {
    async fn can_edit(
        &self,
        _ctx: &Context,
        before: &customers::Model,
        _after: &customers::ActiveModel,
    ) -> Result<bool, RepoError> {
        Ok(before.name != "凍結")
    }
}

const NOTED: &[&str] = &["entity.customers.*", "entity.customer_notes.*"];

fn noted_context(db: &DatabaseConnection, patterns: &[&str]) -> Context {
    use customer_notes::Column::{Created, Modified};
    let mut r = Registry::new(&[], &[]);
    r.add(NotedCustomers);
    r.add(Notes::new())
        .created_column(Created)
        .modified_column(Modified);
    r.verify();
    context(db, identity(patterns), r)
}

fn note(body: &str) -> customer_notes::ActiveModel {
    customer_notes::ActiveModel {
        body: Set(body.to_string()),
        ..Default::default()
    }
}

async fn notes_of(db: &DatabaseConnection, customer_id: i64) -> u64 {
    customer_notes::Entity::find()
        .filter(customer_notes::Column::CustomerId.eq(customer_id))
        .count(db)
        .await
        .unwrap()
}

#[tokio::test]
async fn edit_relations_if_checks_the_parent_once_when_it_opens() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let ctx = noted_context(&db, NOTED);
    let repo = ctx.repo::<NotedCustomers>();

    let mut edit = repo
        .edit_relations_if(
            customer.id,
            customers::Column::Modified.eq(customer.modified),
        )
        .await
        .unwrap();
    edit.has_many(NotedCustomers::NOTES)
        .insert(note("一"))
        .await
        .unwrap();
    edit.has_many(NotedCustomers::NOTES)
        .insert(note("二"))
        .await
        .unwrap();
    edit.finish().await.unwrap();
    assert_eq!(notes_of(&db, customer.id).await, 2);

    let res = repo
        .edit_relations_if(customer.id, customers::Column::Name.eq("別人"))
        .await
        .err();
    assert!(matches!(res, Some(RepoError::Conflict)), "{res:?}");
    let mut edit = repo.edit_relations(customer.id).await.unwrap();
    edit.has_many(NotedCustomers::NOTES)
        .insert(note("三"))
        .await
        .unwrap();
    edit.finish().await.unwrap();
    assert_eq!(notes_of(&db, customer.id).await, 3);
}

#[tokio::test]
async fn the_parent_condition_comes_after_permission_and_scope() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let deleted = insert_customer(&db, "削除済み", false).await;
    let frozen = insert_customer(&db, "凍結", true).await;
    let false_condition = || customers::Column::Name.eq("別人");

    let ctx = noted_context(&db, &["entity.customers.view", "entity.customer_notes.*"]);
    let res = ctx
        .repo::<NotedCustomers>()
        .edit_relations_if(customer.id, false_condition())
        .await
        .err();
    assert!(matches!(res, Some(RepoError::Forbidden)), "{res:?}");

    let ctx = noted_context(&db, NOTED);
    let repo = ctx.repo::<NotedCustomers>();
    let res = repo
        .edit_relations_if(deleted.id, false_condition())
        .await
        .err();
    assert!(matches!(res, Some(RepoError::NotFound)), "{res:?}");
    let res = repo
        .edit_relations_if(frozen.id, false_condition())
        .await
        .err();
    assert!(matches!(res, Some(RepoError::Forbidden)), "{res:?}");
}

#[tokio::test]
async fn only_if_makes_each_handle_operation_check_the_parent() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let ctx = noted_context(&db, NOTED);
    let repo = ctx.repo::<NotedCustomers>();

    let res = repo
        .has_many(NotedCustomers::NOTES, customer.id)
        .only_if(customers::Column::Name.eq("別人"))
        .insert(note("一"))
        .await;
    assert!(matches!(res, Err(RepoError::Conflict)), "{res:?}");
    assert_eq!(notes_of(&db, customer.id).await, 0);

    let notes = repo
        .has_many(NotedCustomers::NOTES, customer.id)
        .only_if(customers::Column::Name.eq("顧客"));
    notes.insert(note("一")).await.unwrap();
    notes.insert(note("二")).await.unwrap();
    assert_eq!(notes_of(&db, customer.id).await, 2);
}

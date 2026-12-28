//! Soft delete with a flag that is true on a deleted row. The other tests use one that is false.

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::meta::Lifecycle;
use cakedome::policy::ColumnAccess;
use cakedome::registry::Registry;
use cakedome::repo::{Loaded, RepoError};
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ColumnTrait, ColumnType, ConnectionTrait, DatabaseConnection, EntityTrait, IntoActiveModel,
};
use serde_json::{Value, json};

use crate::schema_view::{Field, field};
use crate::support::{TestDb, create_table, db, in_transaction, system_context};

mod folders {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "folders")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        pub is_deleted: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod pages {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "pages")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub folder_id: i64,
        pub is_deleted: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// Saving the name "gone" deletes the row first. The names "flagged" and "deleted" set the flag.
struct Folders;

impl Folders {
    const PAGES: HasManyOf<Self, Pages> = HasManyOf::new("pages", pages::Column::FolderId);
}

#[async_trait]
impl Dome for Folders {
    type Entity = folders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, folders::Entity>) -> DomeConfig<'_, folders::Entity> {
        e.soft_deleted_when_true(folders::Column::IsDeleted)
            .unique([folders::Column::Name])
            .association(Self::PAGES)
    }

    async fn before_save(
        &self,
        ctx: &Context,
        am: &mut folders::ActiveModel,
        _mode: WriteMode,
        _before: Option<&folders::Model>,
    ) -> Result<(), RepoError> {
        if am.name.try_as_ref().is_some_and(|name| name == "gone") {
            let sql = "UPDATE folders SET is_deleted = TRUE";
            ctx.conn().execute_unprepared(sql).await?;
        }
        match am.name.try_as_ref().map(String::as_str) {
            Some("flagged") => am.is_deleted = Set(false),
            Some("deleted") => am.is_deleted = Set(true),
            _ => {}
        }
        Ok(())
    }
}

/// Nobody may write its flag.
struct Pages;

impl Pages {
    const FOLDER: BelongsToOf<Self, Folders> = BelongsToOf::new("folder", pages::Column::FolderId);
}

#[async_trait]
impl Dome for Pages {
    type Entity = pages::Entity;

    crate::common::can_by_user!();

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<pages::Entity>, RepoError> {
        Ok(ColumnAccess::all().read_only(pages::Column::IsDeleted))
    }

    fn initialize(e: DomeConfig<'_, pages::Entity>) -> DomeConfig<'_, pages::Entity> {
        e.soft_deleted_when_true(pages::Column::IsDeleted)
            .association(Self::FOLDER)
    }
}

async fn setup() -> (TestDb, Context) {
    let db = db().await;
    create_table(&db, folders::Entity).await;
    create_table(&db, pages::Entity).await;
    let mut r = Registry::new();
    r.add(Folders);
    r.add(Pages);
    r.verify();
    let ctx = system_context(&db, r);
    (db, ctx)
}

fn folder(name: &str) -> folders::ActiveModel {
    folders::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    }
}

fn page(folder_id: i64) -> pages::ActiveModel {
    pages::ActiveModel {
        folder_id: Set(folder_id),
        ..Default::default()
    }
}

async fn is_deleted(db: &DatabaseConnection, id: i64) -> bool {
    let row = folders::Entity::find_by_id(id).one(db).await.unwrap();
    row.unwrap().is_deleted
}

fn error_code<T: std::fmt::Debug>(result: Result<T, RepoError>, field: &str) -> &'static str {
    match result {
        Err(RepoError::Validation(errors)) => errors.0[field][0].code,
        other => panic!("expected an error of {field}: {other:?}"),
    }
}

#[tokio::test]
async fn an_insert_a_delete_and_a_restore_set_the_flag() {
    let (db, ctx) = setup().await;
    let repo = ctx.repo::<Folders>();
    let meta = ctx.registry().meta_of::<folders::Entity>().unwrap();
    assert_eq!(
        meta.lifecycle,
        Lifecycle::SoftDelete {
            column: "is_deleted",
            deleted: true
        }
    );

    let id = repo.insert(folder("a")).await.unwrap().id;
    assert!(!is_deleted(&db, id).await);
    assert_eq!(repo.get(id).await.unwrap().name, "a");

    repo.delete(id).await.unwrap();
    assert!(is_deleted(&db, id).await);
    let written = [
        repo.get(id).await.map(drop),
        repo.update(id, folder("b")).await.map(drop),
        repo.touch(id).await.map(drop),
        repo.delete(id).await,
    ];
    for result in written {
        assert!(matches!(result, Err(RepoError::NotFound)), "{result:?}");
    }

    assert!(!repo.restore(id).await.unwrap().is_deleted);
    assert!(!is_deleted(&db, id).await);
    let again = repo.restore(id).await;
    assert!(matches!(again, Err(RepoError::NotFound)), "{again:?}");

    repo.delete(id).await.unwrap();
    repo.purge(id).await.unwrap();
    let row = folders::Entity::find_by_id(id).one(&*db).await.unwrap();
    assert_eq!(row, None);
}

#[tokio::test]
async fn reads_leave_out_the_deleted_rows_unless_asked_for() {
    let (_db, ctx) = setup().await;
    let repo = ctx.repo::<Folders>();
    let kept = repo.insert(folder("kept")).await.unwrap().id;
    let gone = repo.insert(folder("old")).await.unwrap().id;
    repo.delete(gone).await.unwrap();
    let ids =
        |rows: Vec<Loaded<folders::Model>>| rows.into_iter().map(|row| row.id).collect::<Vec<_>>();

    assert_eq!(ids(repo.find().all().await.unwrap()), [kept]);
    assert_eq!(repo.find().count().await.unwrap(), 1);
    let deleted = repo.find().only_deleted().all().await.unwrap();
    assert_eq!(ids(deleted), [gone]);
    let every = repo.find().with_deleted().all().await.unwrap();
    assert_eq!(ids(every), [kept, gone]);
}

#[tokio::test]
async fn associations_leave_out_the_deleted_rows() {
    let (_db, ctx) = setup().await;
    let (folders, pages) = (ctx.repo::<Folders>(), ctx.repo::<Pages>());
    let full = folders.insert(folder("full")).await.unwrap().id;
    let emptied = folders.insert(folder("emptied")).await.unwrap().id;
    let kept = pages.insert(page(full)).await.unwrap().id;
    let of_emptied = folders.has_many(Folders::PAGES, emptied);
    for parent in [full, emptied] {
        let deleted = pages.insert(page(parent)).await.unwrap().id;
        pages.delete(deleted).await.unwrap();
    }

    let rows = folders
        .find()
        .contain(Folders::PAGES)
        .with_count(Folders::PAGES)
        .all()
        .await
        .unwrap();
    let read: Vec<(Vec<i64>, u64)> = rows
        .iter()
        .map(|row| {
            let pages = row.related(Folders::PAGES).unwrap();
            let ids = pages.iter().map(|page| page.id).collect();
            (ids, row.count(Folders::PAGES).unwrap())
        })
        .collect();
    assert_eq!(read, [(vec![kept], 1), (vec![], 0)]);
    let having = folders.find().has(Folders::PAGES).all().await.unwrap();
    assert_eq!(having.len(), 1);
    of_emptied.delete_all().await.unwrap();

    folders.delete(full).await.unwrap();
    let refused = pages.insert(page(full)).await;
    assert_eq!(error_code(refused, "folder_id"), "invalid_ref");
}

#[tokio::test]
async fn a_deleted_row_does_not_count_as_a_duplicate_until_it_is_restored() {
    let (_db, ctx) = setup().await;
    let repo = ctx.repo::<Folders>();
    let first = repo.insert(folder("a")).await.unwrap().id;
    assert_eq!(error_code(repo.insert(folder("a")).await, "name"), "unique");

    repo.delete(first).await.unwrap();
    let second = repo.insert(folder("a")).await.unwrap().id;
    assert_eq!(error_code(repo.restore(first).await, "name"), "unique");

    repo.delete(second).await.unwrap();
    repo.restore(first).await.unwrap();
}

#[tokio::test]
async fn a_row_deleted_before_it_is_written_is_not_found_or_a_conflict() {
    let (db, ctx) = setup().await;
    let repo = ctx.repo::<Folders>();
    let id = repo.insert(folder("a")).await.unwrap().id;

    let updated = in_transaction(&ctx, async |tx| {
        tx.repo::<Folders>().update(id, folder("gone")).await
    })
    .await;
    assert!(matches!(updated, Err(RepoError::NotFound)), "{updated:?}");
    let updated = in_transaction(&ctx, async |tx| {
        let named = folders::Column::Name.eq("a");
        let repo = tx.repo::<Folders>();
        repo.update_if(id, folder("gone"), named).await
    })
    .await;
    assert!(matches!(updated, Err(RepoError::Conflict)), "{updated:?}");
    assert!(!is_deleted(&db, id).await);
}

#[tokio::test]
async fn the_flag_of_a_deleted_row_is_not_an_input() {
    let (_db, ctx) = setup().await;
    let repo = ctx.repo::<Folders>();
    let row = repo.insert(folder("a")).await.unwrap();
    let deleted = || folders::ActiveModel {
        is_deleted: Set(true),
        ..folder("b")
    };
    for result in [
        repo.insert(deleted()).await,
        repo.update(row.id, deleted()).await,
        repo.insert(folder("deleted")).await,
        repo.update(row.id, folder("deleted")).await,
    ] {
        assert!(
            matches!(&result, Err(RepoError::ManagedColumn(c)) if c == "is_deleted"),
            "{result:?}"
        );
    }
}

#[tokio::test]
async fn the_json_and_the_schema_have_the_flag() {
    let (_db, ctx) = setup().await;
    let (folders, pages) = (ctx.repo::<Folders>(), ctx.repo::<Pages>());
    let kept = folders.insert(folder("kept")).await.unwrap().id;
    pages.insert(page(kept)).await.unwrap();
    let gone = folders.insert(folder("old")).await.unwrap().id;
    folders.delete(gone).await.unwrap();

    let every = folders.find().with_deleted().contain(Folders::PAGES);
    let rows = every.all().await.unwrap();
    let json = folders.to_json(&rows).await.unwrap();
    let flags: Vec<&Value> = json.iter().map(|row| &row["is_deleted"]).collect();
    assert_eq!(flags, [&json!(false), &json!(true)]);
    assert_eq!(json[0]["pages"][0]["is_deleted"], json!(false));

    let schema = folders.schema().await.unwrap();
    assert_eq!(
        field(&schema.fields, "is_deleted"),
        Field::new("is_deleted", ColumnType::Boolean).read_only()
    );
}

#[tokio::test]
async fn the_flag_of_a_row_that_is_not_deleted_can_be_given() {
    let (_db, ctx) = setup().await;
    let (folders, pages) = (ctx.repo::<Folders>(), ctx.repo::<Pages>());
    let row = folders.insert(folder("flagged")).await.unwrap();
    assert!(!row.is_deleted);
    let first = folders.insert(folder("first")).await.unwrap();
    let renamed = folders.update(row.id, folder("a")).await.unwrap();
    let renamed = folders.update(renamed.id, folder("flagged")).await.unwrap();
    assert_eq!((renamed.id, renamed.is_deleted), (row.id, false));

    // A row that was read, saved again as a new one.
    let mut copy = first.clone().into_active_model();
    copy.id = NotSet;
    copy.name = Set("copy".to_string());
    let copied = folders.insert(copy).await.unwrap();
    assert!(copied.id != first.id && !copied.is_deleted);
    folders.delete(first.id).await.unwrap();
    let gone = folders.find().only_deleted().first().await.unwrap();
    let copy = folders::ActiveModel {
        id: NotSet,
        ..gone.unwrap().into_model().into_active_model()
    };
    let refused = folders.insert(copy).await;
    assert!(
        matches!(&refused, Err(RepoError::ManagedColumn(c)) if c == "is_deleted"),
        "{refused:?}"
    );

    // Giving the flag needs no permission to write it, as nothing is written.
    let kept = |folder_id| pages::ActiveModel {
        is_deleted: Set(false),
        ..page(folder_id)
    };
    let page = pages.insert(kept(row.id)).await.unwrap();
    let moved = pages.update(page.id, kept(copied.id)).await.unwrap();
    assert_eq!((moved.folder_id, moved.is_deleted), (copied.id, false));
}

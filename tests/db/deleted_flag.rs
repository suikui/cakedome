//! Soft delete with a flag that is true on a deleted row. The other tests use one that is false.

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::meta::Lifecycle;
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait};

use crate::support::{TestDb, create_table, db, system_context};

mod folders {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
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

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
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

/// Saving the name "gone" deletes the row first.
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
        Ok(())
    }
}

struct Pages;

impl Pages {
    const FOLDER: BelongsToOf<Self, Folders> = BelongsToOf::new("folder", pages::Column::FolderId);
}

impl Dome for Pages {
    type Entity = pages::Entity;

    crate::common::can_by_user!();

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
    let ids = |rows: Vec<folders::Model>| rows.into_iter().map(|row| row.id).collect::<Vec<_>>();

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

    let updated = repo.update(id, folder("gone")).await;
    assert!(matches!(updated, Err(RepoError::NotFound)), "{updated:?}");
    let named = folders::Column::Name.eq("a");
    let updated = repo.update_if(id, folder("gone"), named).await;
    assert!(matches!(updated, Err(RepoError::Conflict)), "{updated:?}");
    assert!(!is_deleted(&db, id).await);
}

#[tokio::test]
async fn the_flag_is_neither_input_nor_output() {
    let (_db, ctx) = setup().await;
    let repo = ctx.repo::<Folders>();
    let row = repo.insert(folder("a")).await.unwrap();
    for is_deleted in [true, false] {
        let flagged = || folders::ActiveModel {
            is_deleted: Set(is_deleted),
            ..folder("b")
        };
        for result in [
            repo.insert(flagged()).await,
            repo.update(row.id, flagged()).await,
        ] {
            assert!(
                matches!(&result, Err(RepoError::ManagedColumn(c)) if c == "is_deleted"),
                "{result:?}"
            );
        }
    }
    let json = repo.to_json(&[row.into()]).await.unwrap();
    assert_eq!(json[0].get("is_deleted"), None);
}

//! Soft delete with the time of the delete, which is NULL while the row is not deleted.

use std::borrow::Borrow;

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::meta::Lifecycle;
use cakedome::policy::Action;
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use chrono::{DateTime, SubsecRound, Utc};
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, IntoActiveModel, QueryFilter,
};
use serde_json::{Value, json};

use crate::common::columns;
use crate::schema_view::{field, managed};
use crate::support::{TestDb, assert_between, create_table, db, in_transaction, system_context};

mod notes {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "timed_notes")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        pub parent_id: Option<i64>,
        pub modified: DateTimeUtc,
        pub deleted_at: Option<DateTimeUtc>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// Saving the name "gone" deletes the row first.
struct Notes;

impl Notes {
    const REPLIES: HasManyOf<Self, Self> = HasManyOf::new("replies", notes::Column::ParentId);
    const PARENT: BelongsToOf<Self, Self> = BelongsToOf::new("parent", notes::Column::ParentId);
}

#[async_trait]
impl Dome for Notes {
    type Entity = notes::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, notes::Entity>) -> DomeConfig<'_, notes::Entity> {
        e.soft_deleted_at(notes::Column::DeletedAt)
            .modified_column(notes::Column::Modified)
            .unique([notes::Column::Name])
            .association(Self::REPLIES)
            .association(Self::PARENT)
    }

    async fn before_save(
        &self,
        ctx: &Context,
        am: &mut notes::ActiveModel,
        _mode: WriteMode,
        _before: Option<&notes::Model>,
    ) -> Result<(), RepoError> {
        if am.name.try_as_ref().is_some_and(|name| name == "gone") {
            let sql = "UPDATE timed_notes SET deleted_at = modified";
            ctx.conn().execute_unprepared(sql).await?;
        }
        Ok(())
    }
}

async fn setup() -> (TestDb, Context) {
    let db = db().await;
    create_table(&db, notes::Entity).await;
    let mut r = Registry::new();
    r.add(Notes);
    r.verify();
    let ctx = system_context(&db, r);
    (db, ctx)
}

fn note(name: &str) -> notes::ActiveModel {
    notes::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    }
}

fn reply(parent_id: i64, name: &str) -> notes::ActiveModel {
    notes::ActiveModel {
        parent_id: Set(Some(parent_id)),
        ..note(name)
    }
}

fn now() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(6)
}

async fn stored(db: &DatabaseConnection, id: i64) -> notes::Model {
    let row = notes::Entity::find_by_id(id).one(db).await.unwrap();
    row.unwrap()
}

fn names(rows: &[impl Borrow<notes::Model>]) -> Vec<&str> {
    rows.iter().map(|row| row.borrow().name.as_str()).collect()
}

fn error_code<T: std::fmt::Debug>(result: Result<T, RepoError>, field: &str) -> &'static str {
    match result {
        Err(RepoError::Validation(errors)) => errors.0[field][0].code,
        other => panic!("expected an error of {field}: {other:?}"),
    }
}

#[tokio::test]
async fn a_delete_sets_the_time_and_a_restore_clears_it() {
    let (db, ctx) = setup().await;
    let repo = ctx.repo::<Notes>();
    let meta = ctx.registry().meta_of::<notes::Entity>().unwrap();
    assert_eq!(
        meta.lifecycle,
        Lifecycle::SoftDeletedAt {
            column: "deleted_at"
        }
    );
    let field = meta.fields.iter().find(|f| f.name == "deleted_at").unwrap();
    assert!(field.managed);

    let id = repo.insert(note("a")).await.unwrap().id;
    assert_eq!(stored(&db, id).await.deleted_at, None);

    let from = now();
    repo.delete(id).await.unwrap();
    let deleted = stored(&db, id).await;
    assert_between(deleted.deleted_at.unwrap(), from, Utc::now());
    assert_eq!(deleted.deleted_at, Some(deleted.modified));
    let written = [
        repo.get(id).await.map(drop),
        repo.update(id, note("b")).await.map(drop),
        repo.touch(id).await.map(drop),
        repo.delete(id).await,
    ];
    for result in written {
        assert!(matches!(result, Err(RepoError::NotFound)), "{result:?}");
    }
    assert_eq!(stored(&db, id).await, deleted);

    assert_eq!(repo.restore(id).await.unwrap().deleted_at, None);
    assert_eq!(stored(&db, id).await.deleted_at, None);
    let again = repo.restore(id).await;
    assert!(matches!(again, Err(RepoError::NotFound)), "{again:?}");

    repo.delete(id).await.unwrap();
    repo.purge(id).await.unwrap();
    let row = notes::Entity::find_by_id(id).one(&*db).await.unwrap();
    assert_eq!(row, None);
}

#[tokio::test]
async fn reads_leave_out_the_deleted_rows_unless_asked_for() {
    let (_db, ctx) = setup().await;
    let repo = ctx.repo::<Notes>();
    for name in ["kept", "first", "second"] {
        let id = repo.insert(note(name)).await.unwrap().id;
        if name != "kept" {
            repo.delete(id).await.unwrap();
        }
    }

    assert_eq!(names(&repo.find().all().await.unwrap()), ["kept"]);
    assert_eq!(repo.find().count().await.unwrap(), 1);
    let latest = repo.find().only_deleted();
    let latest = latest.order_by_desc(notes::Column::DeletedAt).all().await;
    assert_eq!(names(&latest.unwrap()), ["second", "first"]);
    let every = repo.find().with_deleted().all().await.unwrap();
    assert_eq!(names(&every), ["kept", "first", "second"]);
    let editable = repo.scope(Action::Edit).await.unwrap();
    let conn = ctx.conn();
    let found = notes::Entity::find().filter(editable).all(&conn).await;
    assert_eq!(names(&found.unwrap()), ["kept"]);
}

#[tokio::test]
async fn associations_leave_out_the_deleted_rows() {
    let (_db, ctx) = setup().await;
    let repo = ctx.repo::<Notes>();
    let parent = repo.insert(note("parent")).await.unwrap().id;
    repo.insert(reply(parent, "kept")).await.unwrap();
    let gone = repo.insert(reply(parent, "old")).await.unwrap().id;
    repo.delete(gone).await.unwrap();

    let rows = repo
        .find()
        .filter(notes::Column::Id.eq(parent))
        .contain(Notes::REPLIES)
        .with_count(Notes::REPLIES)
        .all()
        .await
        .unwrap();
    let replies = rows[0].related(Notes::REPLIES).unwrap();
    assert_eq!((replies.len(), replies[0].name.as_str()), (1, "kept"));
    assert_eq!(rows[0].count(Notes::REPLIES).unwrap(), 1);

    let replies_of = repo.has_many(Notes::REPLIES, parent);
    replies_of.delete_all().await.unwrap();
    let having = repo.find().has(Notes::REPLIES).count().await.unwrap();
    assert_eq!(having, 0);
    repo.delete(parent).await.unwrap();
    let refused = repo.insert(reply(parent, "late")).await;
    assert_eq!(error_code(refused, "parent_id"), "invalid_ref");
}

#[tokio::test]
async fn a_deleted_row_does_not_count_as_a_duplicate_until_it_is_restored() {
    let (_db, ctx) = setup().await;
    let repo = ctx.repo::<Notes>();
    let first = repo.insert(note("a")).await.unwrap().id;
    assert_eq!(error_code(repo.insert(note("a")).await, "name"), "unique");

    repo.delete(first).await.unwrap();
    let second = repo.insert(note("a")).await.unwrap().id;
    assert_eq!(error_code(repo.restore(first).await, "name"), "unique");

    repo.delete(second).await.unwrap();
    repo.restore(first).await.unwrap();
}

#[tokio::test]
async fn a_row_deleted_before_it_is_written_is_not_found_or_a_conflict() {
    let (db, ctx) = setup().await;
    let repo = ctx.repo::<Notes>();
    let id = repo.insert(note("a")).await.unwrap().id;

    let updated = in_transaction(&ctx, async |tx| {
        tx.repo::<Notes>().update(id, note("gone")).await
    })
    .await;
    assert!(matches!(updated, Err(RepoError::NotFound)), "{updated:?}");
    let updated = in_transaction(&ctx, async |tx| {
        let named = notes::Column::Name.eq("a");
        let repo = tx.repo::<Notes>();
        repo.update_if(id, note("gone"), named).await
    })
    .await;
    assert!(matches!(updated, Err(RepoError::Conflict)), "{updated:?}");
    assert_eq!(stored(&db, id).await.deleted_at, None);
}

#[tokio::test]
async fn the_time_is_not_an_input() {
    let (_db, ctx) = setup().await;
    let repo = ctx.repo::<Notes>();
    let row = repo.insert(note("a")).await.unwrap();
    let timed = |deleted_at| notes::ActiveModel {
        deleted_at: Set(deleted_at),
        ..note("b")
    };
    for result in [
        repo.insert(timed(Some(now()))).await,
        repo.update(row.id, timed(Some(now()))).await,
    ] {
        assert!(
            matches!(&result, Err(RepoError::ManagedColumn(c)) if c == "deleted_at"),
            "{result:?}"
        );
    }
    let updated = repo.update(row.id, timed(None)).await.unwrap();
    assert_eq!((updated.id, updated.name.as_str()), (row.id, "b"));
    let copy = notes::ActiveModel {
        id: NotSet,
        name: Set("copy".to_string()),
        ..updated.clone().into_active_model()
    };
    assert_eq!(repo.insert(copy).await.unwrap().deleted_at, None);

    let named = columns(json!({"name": "c"}));
    let am = repo.patch(None, &named).await.unwrap();
    repo.insert(am).await.unwrap();
    let timed = columns(json!({"name": "d", "deleted_at": null}));
    let refused = repo.patch(None, &timed).await;
    assert_eq!(error_code(refused, "deleted_at"), "read_only");
}

#[tokio::test]
async fn the_json_and_the_schema_have_the_time() {
    let (_db, ctx) = setup().await;
    let repo = ctx.repo::<Notes>();
    repo.insert(note("kept")).await.unwrap();
    let gone = repo.insert(note("old")).await.unwrap().id;
    repo.delete(gone).await.unwrap();

    let rows = repo.find().with_deleted().all().await.unwrap();
    let json = repo.to_json(&rows).await.unwrap();
    assert_eq!(json[0]["deleted_at"], Value::Null);
    assert!(json[0].as_object().unwrap().contains_key("deleted_at"));
    assert_eq!(json[1]["deleted_at"], json!(rows[1].deleted_at.unwrap()));

    let schema = repo.schema().await.unwrap();
    assert_eq!(
        field(&schema.fields, "deleted_at"),
        managed("deleted_at").nullable()
    );
}

macro_rules! other_time_types {
    ($($test:ident: $table:literal, $time:ty;)*) => {$(
        mod $test {
            use super::*;

            mod rows {
                use sea_orm::entity::prelude::*;
                use serde::{Deserialize, Serialize};

                #[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
                #[sea_orm(table_name = $table)]
                pub struct Model {
                    #[sea_orm(primary_key)]
                    pub id: i64,
                    pub deleted_at: Option<$time>,
                }

                #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
                pub enum Relation {}

                impl ActiveModelBehavior for ActiveModel {}
            }

            #[tokio::test]
            async fn is_deleted_and_restored() {
                let db = db().await;
                create_table(&db, rows::Entity).await;
                let mut r = Registry::new();
                r.add(crate::common::PlainDome::<rows::Entity>::new())
                    .soft_deleted_at(rows::Column::DeletedAt);
                r.verify();
                let ctx = system_context(&db, r);
                let repo = ctx.repo::<crate::common::PlainDome<rows::Entity>>();

                let id = repo.insert(rows::ActiveModel::default()).await.unwrap().id;
                repo.delete(id).await.unwrap();
                assert_eq!(repo.find().count().await.unwrap(), 0);
                let deleted = repo.find().only_deleted().first().await.unwrap();
                assert!(deleted.unwrap().deleted_at.is_some());
                assert_eq!(repo.restore(id).await.unwrap().deleted_at, None);
                assert_eq!(repo.find().count().await.unwrap(), 1);
            }
        }
    )*};
}

other_time_types! {
    naive_date_time: "naive_times", DateTime;
    date_time_with_time_zone: "zoned_times", DateTimeWithTimeZone;
}

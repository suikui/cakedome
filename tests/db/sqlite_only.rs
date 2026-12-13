//! Tests that only hold on SQLite; the row-lock DBs are in `db_pg/row_lock.rs`.

use cakedome::association::HasManyOf;
use cakedome::policy::{EntityPolicy, TablePolicy};
use cakedome::registry::RepoConfig;
use cakedome::repo::{DefaultRepo, Repo, RepoError};
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::ConnectionTrait;

use crate::backend::FileDb;
use crate::common::registry;
use crate::entities::customers;
use crate::support::{context, identity, insert_customer, raw_customer};

type Customers = DefaultRepo<customers::Entity>;

const ALL: &[&str] = &["entity.customers.*"];

fn full_registry() -> cakedome::registry::Registry {
    let mut r = registry();
    r.add(Customers::new());
    r
}

fn rename(id: i64, name: &str) -> customers::ActiveModel {
    customers::ActiveModel {
        id: Unchanged(id),
        name: Set(name.to_string()),
        ..Default::default()
    }
}

/// SQLite has no row locks, so `FOR UPDATE` is dropped from the optimistic-lock read. The
/// later save cannot see uncommitted values and passes the `modified` check, but fails with a DB
/// error when it cannot take the write lock (MySQL waits for the first commit and returns `Conflict`).
#[tokio::test]
async fn a_save_racing_an_uncommitted_save_fails_without_overwriting_it() {
    let file = FileDb::new().await;
    let db = &file.db;
    let row = insert_customer(db, "row", true).await;
    let ctx = context(db, identity(ALL), full_registry());

    let first = ctx.begin().await.unwrap();
    first
        .repo::<Customers>()
        .save_if_unmodified(rename(row.id, "first"), row.modified)
        .await
        .unwrap();
    let second = ctx.begin().await.unwrap();
    let res = second
        .repo::<Customers>()
        .save_if_unmodified(rename(row.id, "second"), row.modified)
        .await;
    assert!(matches!(res, Err(RepoError::Db(_))), "{res:?}");
    second.rollback().await.unwrap();
    first.commit().await.unwrap();

    let name = raw_customer(db, row.id).await.map(|c| c.name);
    assert_eq!(name.as_deref(), Some("first"));
}

#[tokio::test]
async fn begin_with_is_an_error_on_sqlite_and_begin_still_works() {
    let db = crate::support::db().await;
    let ctx = context(&db, identity(ALL), full_registry());

    let with_level = ctx
        .begin_with(sea_orm::IsolationLevel::RepeatableRead)
        .await;
    let plain = ctx.begin().await.unwrap();
    plain.commit().await.unwrap();

    assert!(with_level.is_err());
}

/// A table whose two text columns compare differently: `folded` ignores case, `exact` does not.
mod collated_pairs {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "collated_pairs")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(10))")]
        pub folded: String,
        #[sea_orm(column_type = "String(StringLen::N(10))")]
        pub exact: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

struct PairsRepo;

impl PairsRepo {
    /// Parent `folded` (NOCASE) to child `exact` (BINARY).
    const FOLDED_TO_EXACT: HasManyOf<Self, PairsRepo, String> =
        HasManyOf::new("folded_to_exact", collated_pairs::Column::Exact)
            .binding_key(collated_pairs::Column::Folded);
    /// Parent `exact` (BINARY) to child `folded` (NOCASE).
    const EXACT_TO_FOLDED: HasManyOf<Self, PairsRepo, String> =
        HasManyOf::new("exact_to_folded", collated_pairs::Column::Folded)
            .binding_key(collated_pairs::Column::Exact);
}

impl Repo for PairsRepo {
    type Entity = collated_pairs::Entity;

    fn initialize(
        e: RepoConfig<'_, collated_pairs::Entity>,
    ) -> RepoConfig<'_, collated_pairs::Entity> {
        e.association(Self::FOLDED_TO_EXACT)
            .association(Self::EXACT_TO_FOLDED)
    }
}

impl TablePolicy for PairsRepo {}
impl EntityPolicy for PairsRepo {}

/// SQLite compares two columns with the collation of the left one, so the aggregates must put the
/// parent column on the left as `has` does. (MySQL and PostgreSQL refuse to compare columns of
/// different collations.)
#[tokio::test]
async fn aggregates_compare_with_the_parent_column_collation_as_has_does() {
    let db = crate::support::db().await;
    db.execute_unprepared(
        "CREATE TABLE collated_pairs (id INTEGER PRIMARY KEY AUTOINCREMENT, \
         folded TEXT NOT NULL COLLATE NOCASE, exact TEXT NOT NULL COLLATE BINARY)",
    )
    .await
    .unwrap();
    db.execute_unprepared("INSERT INTO collated_pairs (folded, exact) VALUES ('A', 'a')")
        .await
        .unwrap();
    let mut r = registry();
    r.add(PairsRepo);
    r.verify();
    let ctx = context(&db, identity(&["entity.collated_pairs.*"]), r);
    let repo = || ctx.repo::<PairsRepo>();

    let rows = repo()
        .find()
        .with_count(PairsRepo::FOLDED_TO_EXACT)
        .with_exists(PairsRepo::FOLDED_TO_EXACT)
        .with_count(PairsRepo::EXACT_TO_FOLDED)
        .with_exists(PairsRepo::EXACT_TO_FOLDED)
        .all()
        .await
        .unwrap();
    let folded_has = repo().find().has(PairsRepo::FOLDED_TO_EXACT).count().await;
    let exact_has = repo().find().has(PairsRepo::EXACT_TO_FOLDED).count().await;

    assert_eq!(folded_has.unwrap(), 1);
    assert_eq!(exact_has.unwrap(), 0);
    assert_eq!(rows[0].count(PairsRepo::FOLDED_TO_EXACT), Ok(1));
    assert_eq!(rows[0].exists(PairsRepo::FOLDED_TO_EXACT), Ok(true));
    assert_eq!(rows[0].count(PairsRepo::EXACT_TO_FOLDED), Ok(0));
    assert_eq!(rows[0].exists(PairsRepo::EXACT_TO_FOLDED), Ok(false));
}

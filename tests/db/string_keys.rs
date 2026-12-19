//! String primary and association keys. A row belongs to a key only when the two are equal in Rust,
//! so `Registry::verify_keys` refuses a DB whose key columns compare or store strings another way.

use crate::common::Conventions;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};

use cakedome::Context;
use cakedome::association::{Association, BelongsToOf, HasManyOf, ManyToManyOf};
use cakedome::context::Connection;
use cakedome::key::RowId;
use cakedome::marshal::WriteMode;
use cakedome::patch::{PatchError, Patching};
use cakedome::policy::{AuthzMark, ColumnAccess, EntityPolicy, TablePolicy};
use cakedome::registry::{Registry, RepoConfig, VerifyKeysError};
use cakedome::repo::{Child, DefaultRepo, Repo, RepoError};
use cakedome::schema::Schema;
use sea_orm::ActiveValue::{NotSet, Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait,
    QueryFilter, QueryOrder,
};
use serde_json::{Value, json};

use crate::common::registry;
use crate::entities::customers;
use crate::support::{Log, TestDb, context, db, identity, insert_customer};

mod regions {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "sk_regions")]
    pub struct Model {
        #[sea_orm(
            primary_key,
            auto_increment = false,
            column_type = "String(StringLen::N(10))"
        )]
        pub id: String,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod shops {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "sk_shops")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(10))", nullable)]
        pub region_id: Option<String>,
        #[sea_orm(column_type = "String(StringLen::N(10))", nullable)]
        pub language_code: Option<String>,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// Rows with a string primary key under a parent with an integer one.
mod seals {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "sk_seals")]
    pub struct Model {
        #[sea_orm(
            primary_key,
            auto_increment = false,
            column_type = "String(StringLen::N(10))"
        )]
        pub code: String,
        pub shop_id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub body: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod languages {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "sk_languages")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(10))", unique)]
        pub code: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod region_languages {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "sk_region_languages")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(10))")]
        pub region_id: String,
        #[sea_orm(column_type = "String(StringLen::N(10))")]
        pub language_code: String,
        #[sea_orm(column_type = "String(StringLen::N(50))", nullable)]
        pub note: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// A table in another schema, whose name is only known when the test runs.
mod qualified {
    use sea_orm::entity::prelude::*;

    #[derive(Copy, Clone, Default, Debug, DeriveEntity)]
    pub struct Entity;

    impl EntityName for Entity {
        fn schema_name(&self) -> Option<&str> {
            super::OTHER_SCHEMA.get().map(String::as_str)
        }

        fn table_name(&self) -> &'static str {
            "sk_qualified"
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq, DeriveModel, DeriveActiveModel)]
    pub struct Model {
        pub id: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveColumn)]
    pub enum Column {
        Id,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DerivePrimaryKey)]
    pub enum PrimaryKey {
        Id,
    }

    impl PrimaryKeyTrait for PrimaryKey {
        type ValueType = String;

        fn auto_increment() -> bool {
            false
        }
    }

    impl ColumnTrait for Column {
        type EntityName = Entity;

        fn def(&self) -> ColumnDef {
            ColumnType::String(StringLen::N(10)).def()
        }
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

static OTHER_SCHEMA: OnceLock<String> = OnceLock::new();

type Languages = DefaultRepo<languages::Entity>;
type Links = DefaultRepo<region_languages::Entity>;
type Customers = DefaultRepo<customers::Entity>;

struct Regions {
    log: Log,
}

impl Regions {
    const SHOPS: HasManyOf<Self, Shops> = HasManyOf::new("shops", shops::Column::RegionId);
    const LANGUAGES: ManyToManyOf<Self, Links, Languages, String, String> = ManyToManyOf::new(
        "languages",
        region_languages::Column::RegionId,
        region_languages::Column::LanguageCode,
    )
    .target_binding_key::<String>(languages::Column::Code);
}

#[async_trait]
impl Repo for Regions {
    type Entity = regions::Entity;

    fn initialize(e: RepoConfig<'_, regions::Entity>) -> RepoConfig<'_, regions::Entity> {
        e.conventions()
            .association(Self::SHOPS)
            .association(Self::LANGUAGES)
    }

    async fn after_save_commit(
        &self,
        ctx: &Context,
        model: &regions::Model,
        _mode: WriteMode,
    ) -> Result<(), RepoError> {
        let read = ctx.repo::<Self>().get(model.id.clone()).await;
        self.log.push(format!("commit:{}", read.is_ok()));
        Ok(())
    }
}

impl TablePolicy for Regions {}
impl EntityPolicy for Regions {}

struct Shops;

impl Shops {
    const REGION: BelongsToOf<Self, Regions> = BelongsToOf::new("region", shops::Column::RegionId);
    const LANGUAGE: BelongsToOf<Self, Languages, String> =
        BelongsToOf::new("language", shops::Column::LanguageCode)
            .binding_key(languages::Column::Code);
    const SEALS: HasManyOf<Self, Seals> = HasManyOf::new("seals", seals::Column::ShopId);
}

impl Repo for Shops {
    type Entity = shops::Entity;

    fn initialize(e: RepoConfig<'_, shops::Entity>) -> RepoConfig<'_, shops::Entity> {
        e.conventions()
            .association(Self::REGION)
            .association(Self::LANGUAGE)
            .association(Self::SEALS)
    }
}

impl TablePolicy for Shops {}
impl EntityPolicy for Shops {}

/// Assigns its own keys.
struct Seals;

static SEAL_NUMBER: AtomicU32 = AtomicU32::new(1);

impl Repo for Seals {
    type Entity = seals::Entity;

    fn new_key(&self) -> Option<String> {
        Some(format!(
            "new-{}",
            SEAL_NUMBER.fetch_add(1, Ordering::SeqCst)
        ))
    }
}

impl TablePolicy for Seals {}
impl EntityPolicy for Seals {}

/// Assigns its own keys and does not let the request choose them.
struct NumberedRegions(&'static str);

impl Repo for NumberedRegions {
    type Entity = regions::Entity;

    fn new_key(&self) -> Option<String> {
        Some(self.0.to_string())
    }
}

#[async_trait]
impl TablePolicy for NumberedRegions {
    async fn columns(&self, _ctx: &Context) -> Result<ColumnAccess<regions::Entity>, RepoError> {
        Ok(ColumnAccess::all().read_only(regions::Column::Id))
    }
}

impl EntityPolicy for NumberedRegions {}

/// Keys that a collation or a padding rule may treat as equal.
const KEYS: [&str; 7] = ["JP", "jp", "JP ", "\u{e9}", "e\u{301}", "001", "1"];

/// How the entities declare their key columns; only key columns have this length.
const DECLARED: &str = "varchar(10)";

/// A definition of a key column that compares and stores strings as Rust does.
fn exact(backend: DbBackend) -> &'static str {
    match backend {
        DbBackend::MySql => "varchar(10) COLLATE utf8mb4_0900_bin",
        _ => DECLARED,
    }
}

fn create_sql<E: EntityTrait>(backend: DbBackend, entity: E, definition: &str) -> String {
    backend
        .build(&sea_orm::Schema::new(backend).create_table_from_entity(entity))
        .sql
        .replace(DECLARED, definition)
}

async fn create<E: EntityTrait>(db: &DatabaseConnection, entity: E, definition: &str) {
    let sql = create_sql(db.get_database_backend(), entity, definition);
    db.execute_unprepared(&sql).await.unwrap();
}

async fn recreate<E: EntityTrait>(db: &DatabaseConnection, entity: E, definition: &str) {
    db.execute_unprepared(&format!("DROP TABLE {}", entity.table_name()))
        .await
        .unwrap();
    create(db, entity, definition).await;
}

async fn string_key_db() -> TestDb {
    let db = db().await;
    let definition = exact(db.get_database_backend());
    create(&db, regions::Entity, definition).await;
    create(&db, shops::Entity, definition).await;
    create(&db, seals::Entity, definition).await;
    create(&db, languages::Entity, definition).await;
    create(&db, region_languages::Entity, definition).await;
    db
}

fn string_registry(log: &Log) -> Registry {
    let mut r = registry();
    r.add(Languages::new()).conventions();
    r.add(Links::new()).conventions();
    r.add(Seals).conventions();
    r.add(Shops);
    r.add(Regions { log: log.clone() });
    r.add(Customers::new()).conventions();
    r.verify();
    r
}

async fn verified(db: &DatabaseConnection, registry: Registry) -> Context {
    let connection = registry.verify_keys(db).await.unwrap();
    Context::new(
        identity(&["*"]),
        connection,
        AuthzMark::default(),
        Arc::new(registry),
    )
}

async fn setup() -> (TestDb, Context) {
    let db = string_key_db().await;
    let ctx = verified(&db, string_registry(&Log::default())).await;
    (db, ctx)
}

fn region(id: &str) -> regions::ActiveModel {
    regions::ActiveModel {
        id: Set(id.to_string()),
        name: Set(format!("region {id}")),
    }
}

async fn insert_region(db: &DatabaseConnection, id: &str) -> regions::Model {
    region(id).insert(db).await.unwrap()
}

async fn insert_shop(db: &DatabaseConnection, region_id: &str, name: &str) -> shops::Model {
    shops::ActiveModel {
        region_id: Set(Some(region_id.to_string())),
        language_code: Set(None),
        name: Set(name.to_string()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn insert_seal(db: &DatabaseConnection, code: &str, shop_id: i64) -> seals::Model {
    seals::ActiveModel {
        code: Set(code.to_string()),
        shop_id: Set(shop_id),
        body: Set(format!("seal {code}")),
    }
    .insert(db)
    .await
    .unwrap()
}

async fn insert_language(db: &DatabaseConnection, code: &str) -> languages::Model {
    languages::ActiveModel {
        code: Set(code.to_string()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn insert_link(
    db: &DatabaseConnection,
    region_id: &str,
    language_code: &str,
) -> region_languages::Model {
    region_languages::ActiveModel {
        region_id: Set(region_id.to_string()),
        language_code: Set(language_code.to_string()),
        note: Set(Some(format!("{region_id}/{language_code}"))),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn all_shops(db: &DatabaseConnection) -> Vec<shops::Model> {
    shops::Entity::find()
        .order_by_asc(shops::Column::Id)
        .all(db)
        .await
        .unwrap()
}

async fn all_links(db: &DatabaseConnection) -> Vec<region_languages::Model> {
    region_languages::Entity::find()
        .order_by_asc(region_languages::Column::Id)
        .all(db)
        .await
        .unwrap()
}

async fn seal_rows(db: &DatabaseConnection, shop_id: i64) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = seals::Entity::find()
        .filter(seals::Column::ShopId.eq(shop_id))
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|s| (s.code, s.body))
        .collect();
    rows.sort();
    rows
}

async fn region_ids(db: &DatabaseConnection) -> Vec<String> {
    let mut ids: Vec<String> = regions::Entity::find()
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect();
    ids.sort();
    ids
}

fn sorted(keys: &[&str]) -> Vec<String> {
    let mut keys: Vec<String> = keys.iter().map(|k| k.to_string()).collect();
    keys.sort();
    keys
}

fn codes(errors: &cakedome::marshal::FieldErrors) -> Vec<(String, &'static str)> {
    errors
        .0
        .iter()
        .flat_map(|(key, list)| list.iter().map(move |e| (key.clone(), e.code)))
        .collect()
}

fn validation<T: std::fmt::Debug>(result: Result<T, RepoError>) -> Vec<(String, &'static str)> {
    match result {
        Err(RepoError::Validation(errors)) => codes(&errors),
        other => panic!("expected Validation: {other:?}"),
    }
}

fn invalid<T>(result: Result<T, PatchError>) -> Vec<(String, &'static str)> {
    match result {
        Err(PatchError::Invalid(errors)) => codes(&errors),
        other => panic!("expected Invalid: {:?}", other.err()),
    }
}

fn one(key: &str, code: &'static str) -> Vec<(String, &'static str)> {
    vec![(key.to_string(), code)]
}

async fn patch_region(
    ctx: &Context,
    id: Option<&str>,
    data: Value,
) -> Result<regions::Model, PatchError> {
    let repo = ctx.repo::<Regions>();
    let patch = repo
        .patch(id.map(str::to_string), &json!({"data": data}))
        .await?;
    repo.save_patch(patch).await
}

/// Records the writes made through connections cloned from `db` after this call.
fn record_writes(db: &mut DatabaseConnection) -> Log {
    let writes = Log::default();
    let seen = writes.clone();
    db.set_metric_callback(move |info| {
        let sql = &info.statement.sql;
        if ["INSERT", "UPDATE", "DELETE"]
            .iter()
            .any(|verb| sql.starts_with(verb))
        {
            seen.push(sql.clone());
        }
    });
    writes
}

// ---- rows ----

#[tokio::test]
async fn update_matches_the_exact_string_key_and_rolls_back_with_its_parent() {
    let db = string_key_db().await;
    let log = Log::default();
    let ctx = verified(&db, string_registry(&log)).await;
    let original = insert_region(&db, "JP").await;
    let other = insert_region(&db, "jp").await;
    let changes = || regions::ActiveModel {
        id: NotSet,
        name: Set("changed".into()),
    };
    let tx = ctx.begin().await.unwrap();
    let row = tx
        .repo::<Regions>()
        .update("JP".into(), changes())
        .await
        .unwrap();
    assert_eq!(row.name, "changed");
    tx.rollback().await.unwrap();
    assert!(log.take().is_empty());

    let repo = ctx.repo::<Regions>();
    assert_eq!(repo.get("JP".into()).await.unwrap(), original);
    assert!(matches!(
        repo.update("JP".into(), region("jp")).await,
        Err(RepoError::ManagedColumn(c)) if c == "id"
    ));
    assert_eq!(repo.update("JP".into(), changes()).await.unwrap(), row);
    assert_eq!(repo.get("jp".into()).await.unwrap(), other);
    assert_eq!(log.take(), ["commit:true"]);
}

#[tokio::test]
async fn keys_that_differ_only_in_case_spaces_or_normalization_are_separate_rows() {
    let (db, ctx) = setup().await;
    let repo = ctx.repo::<Regions>();
    for key in KEYS {
        repo.insert(region(key)).await.unwrap();
    }

    for key in KEYS {
        let read = repo.get(key.to_string()).await.unwrap();
        assert_eq!(
            (read.id.as_str(), read.name),
            (key, format!("region {key}"))
        );
    }
    assert!(matches!(
        repo.get("Jp".to_string()).await,
        Err(RepoError::NotFound)
    ));
    assert_eq!(
        validation(repo.insert(region("jp")).await),
        one("id", "unique")
    );

    let renamed = regions::ActiveModel {
        id: Unchanged("jp".to_string()),
        name: Set("renamed".to_string()),
    };
    repo.save(renamed).await.unwrap();
    assert_eq!(repo.get("JP".to_string()).await.unwrap().name, "region JP");
    repo.delete("JP ".to_string()).await.unwrap();
    assert_eq!(
        region_ids(&db).await,
        sorted(&["JP", "jp", "\u{e9}", "e\u{301}", "001", "1"])
    );
}

#[tokio::test]
async fn pages_by_a_string_key_return_every_row_once() {
    let (db, ctx) = setup().await;
    for key in KEYS {
        insert_region(&db, key).await;
    }

    let mut pages = ctx.repo::<Regions>().find().chunk_by_id(3).unwrap();
    let mut read = Vec::new();
    while let Some(rows) = pages.next_page().await.unwrap() {
        read.extend(rows.into_iter().map(|r| r.id.clone()));
    }

    read.sort();
    assert_eq!(read, sorted(&KEYS));
}

#[tokio::test]
async fn a_missing_key_is_required_unless_the_repo_assigns_one() {
    let (_db, ctx) = setup().await;
    let without_id = regions::ActiveModel {
        id: NotSet,
        name: Set("no id".to_string()),
    };

    for result in [
        ctx.repo::<Regions>().insert(without_id.clone()).await,
        ctx.repo::<Regions>().save(without_id).await,
    ] {
        assert_eq!(validation(result), one("id", "required"));
    }
    let shop = ctx
        .repo::<Shops>()
        .save(shops::ActiveModel {
            name: Set("shop".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let seal = ctx
        .repo::<Seals>()
        .save(seals::ActiveModel {
            code: NotSet,
            shop_id: Set(shop.id),
            body: Set("body".to_string()),
        })
        .await
        .unwrap();
    assert!(seal.code.starts_with("new-"));
}

#[tokio::test]
async fn an_empty_string_is_not_a_key_even_on_a_typed_write() {
    let (db, ctx) = setup().await;
    let repo = ctx.repo::<Regions>();
    assert_eq!(
        validation(repo.insert(region("")).await),
        one("id", "required")
    );
    assert_eq!(
        validation(repo.save(region("")).await),
        one("id", "required")
    );
    let language = languages::ActiveModel {
        code: Set(String::new()),
        ..Default::default()
    };
    assert_eq!(
        validation(ctx.repo::<Languages>().save(language).await),
        one("code", "required")
    );

    let shops = ctx.repo::<Shops>();
    let shop = shops::ActiveModel {
        region_id: Set(Some(String::new())),
        name: Set(String::new()),
        ..Default::default()
    };
    assert_eq!(
        validation(shops.save(shop.clone()).await),
        one("region_id", "required")
    );
    assert_eq!(
        validation(ctx.repo::<Shops>().unchecked().save(shop.clone()).await),
        one("region_id", "required")
    );
    assert!(all_shops(&db).await.is_empty());
    assert!(region_ids(&db).await.is_empty());

    // An absent reference and an empty non-key string are both valid.
    let saved = shops
        .save(shops::ActiveModel {
            region_id: Set(None),
            ..shop
        })
        .await
        .unwrap();
    assert_eq!(saved.region_id, None);
    assert_eq!(saved.name, "");
}

#[tokio::test]
async fn a_key_longer_than_its_column_is_refused_before_writing() {
    let (db, ctx) = setup().await;
    insert_region(&db, "JP").await;
    let widest = "日本日本日本日本日本";
    ctx.repo::<Regions>().insert(region(widest)).await.unwrap();

    // Databases cut spaces that do not fit without an error, which would store the key "JP".
    let padded = format!("JP{}", " ".repeat(9));
    assert_eq!(
        validation(ctx.repo::<Regions>().insert(region(&padded)).await),
        one("id", "max_length")
    );
    assert_eq!(
        validation(ctx.repo::<Regions>().save(region(&padded)).await),
        one("id", "max_length")
    );
    let new_shop = shops::ActiveModel {
        language_code: Set(Some(padded.clone())),
        name: Set("shop".to_string()),
        ..Default::default()
    };
    assert_eq!(
        validation(ctx.repo::<Shops>().save(new_shop).await),
        one("language_code", "max_length")
    );
    let shop = insert_shop(&db, "JP", "shop").await;
    let moved = shops::ActiveModel {
        id: Unchanged(shop.id),
        region_id: Set(Some(padded)),
        ..Default::default()
    };
    assert_eq!(
        validation(ctx.repo::<Shops>().save(moved.clone()).await),
        one("region_id", "max_length")
    );
    assert_eq!(
        validation(ctx.repo::<Shops>().unchecked().save(moved).await),
        one("region_id", "max_length")
    );

    assert_eq!(region_ids(&db).await, sorted(&["JP", widest]));
    assert_eq!(all_shops(&db).await, [shop]);
}

// ---- associations ----

#[tokio::test]
async fn children_and_targets_follow_the_exact_key() {
    let (db, ctx) = setup().await;
    for key in KEYS {
        insert_region(&db, key).await;
        insert_shop(&db, key, &format!("shop {key}")).await;
    }
    insert_shop(&db, "Jp", "no region").await;
    let stored = all_shops(&db).await;
    let lower = stored.iter().find(|s| s.name == "shop jp").unwrap();

    let regions = ctx
        .repo::<Regions>()
        .find()
        .contain(Regions::SHOPS)
        .with_count(Regions::SHOPS)
        .all()
        .await
        .unwrap();
    assert_eq!(regions.len(), KEYS.len());
    for region in &regions {
        let names: Vec<&str> = region
            .related(Regions::SHOPS)
            .unwrap()
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(names, [format!("shop {}", region.id)]);
        assert_eq!(region.count(Regions::SHOPS).unwrap(), 1, "{:?}", region.id);
    }

    let shops = ctx
        .repo::<Shops>()
        .find()
        .contain(Shops::REGION)
        .all()
        .await
        .unwrap();
    for shop in &shops {
        let target = shop.related(Shops::REGION).unwrap().map(|r| r.id.clone());
        let expected = shop.region_id.clone().filter(|id| id != "Jp");
        assert_eq!(target, expected, "{}", shop.name);
    }

    let matching = ctx
        .repo::<Regions>()
        .find()
        .has_where(Regions::SHOPS, shops::Column::Id.eq(lower.id))
        .all()
        .await
        .unwrap();
    assert_eq!(
        matching.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        ["jp"]
    );

    let loaded = ctx
        .repo::<Regions>()
        .load(&matching, Regions::SHOPS)
        .await
        .unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded["jp"][0].name, "shop jp");
}

#[tokio::test]
async fn a_binding_key_column_follows_the_exact_key() {
    let (db, ctx) = setup().await;
    let lower = insert_language(&db, "ja").await;
    insert_language(&db, "JA").await;
    let shop = insert_shop(&db, "JP", "shop").await;
    let repo = ctx.repo::<Shops>().unchecked();
    let speaking = |code: &str| shops::ActiveModel {
        id: Unchanged(shop.id),
        language_code: Set(Some(code.to_string())),
        ..Default::default()
    };

    repo.save(speaking("ja")).await.unwrap();
    let read = repo.find().contain(Shops::LANGUAGE).all().await.unwrap();
    let target = read[0].related(Shops::LANGUAGE).unwrap().unwrap();
    assert_eq!(target.id, lower.id);

    let checked = ctx.repo::<Shops>();
    assert_eq!(
        validation(checked.save(speaking("Ja")).await),
        one("language_code", "invalid_ref")
    );
}

#[tokio::test]
async fn unchanged_children_are_not_written_and_delete_all_removes_only_the_own_ones() {
    let mut db = string_key_db().await;
    insert_region(&db, "JP").await;
    insert_region(&db, "jp").await;
    let a = insert_shop(&db, "JP", "a").await;
    let b = insert_shop(&db, "JP", "b").await;
    let other = insert_shop(&db, "jp", "other").await;
    let writes = record_writes(&mut db);
    let ctx = verified(&db, string_registry(&Log::default())).await;
    let before = all_shops(&db).await;
    let shops_of = ctx
        .repo::<Regions>()
        .has_many(Regions::SHOPS, "JP".to_string());
    let named = |name: &str| shops::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    };

    shops_of
        .append(vec![
            Child::Update(a.id, named("a")),
            Child::Update(b.id, named("b")),
        ])
        .await
        .unwrap();
    assert_eq!(writes.take(), Vec::<String>::new());
    assert_eq!(all_shops(&db).await, before);

    // The same row of another region is not a child of this one.
    let stolen = shops_of
        .append(vec![Child::Update(other.id, named("x"))])
        .await;
    assert_eq!(validation(stolen), one("shops.0.id", "not_found"));
    assert_eq!(all_shops(&db).await, before);

    shops_of.delete_all().await.unwrap();
    assert_eq!(all_shops(&db).await, [other]);
}

#[tokio::test]
async fn many_to_many_rows_follow_the_exact_keys_on_both_sides() {
    let (db, ctx) = setup().await;
    let parent = insert_region(&db, "JP").await;
    insert_region(&db, "jp").await;
    let lower = insert_language(&db, "ja").await;
    let upper = insert_language(&db, "JA").await;
    let first = insert_link(&db, "JP", "ja").await;
    let second = insert_link(&db, "JP", "JA").await;
    let other = insert_link(&db, "jp", "ja").await;
    let repo = ctx.repo::<Regions>();

    let loaded = repo
        .load(std::slice::from_ref(&parent), Regions::LANGUAGES)
        .await
        .unwrap();
    let mut read: Vec<&str> = loaded["JP"].iter().map(|l| l.code.as_str()).collect();
    read.sort();
    assert_eq!(read, ["JA", "ja"]);

    // The join rows keep their id and note.
    let languages = repo.belongs_to_many(Regions::LANGUAGES, "JP".to_string());
    languages.sync(vec![lower.id, upper.id]).await.unwrap();
    languages.attach(vec![upper.id]).await.unwrap();
    assert_eq!(
        all_links(&db).await,
        [first.clone(), second.clone(), other.clone()]
    );

    languages.detach(vec![upper.id]).await.unwrap();
    assert_eq!(all_links(&db).await, [first.clone(), other.clone()]);

    languages.sync(vec![upper.id]).await.unwrap();
    let links = all_links(&db).await;
    assert_eq!(links.len(), 2);
    assert!(links.contains(&other));
    assert!(
        links
            .iter()
            .any(|l| l.region_id == "JP" && l.language_code == "JA")
    );

    let res = repo.delete("JP".to_string()).await;
    assert!(
        matches!(&res, Err(RepoError::Restricted(name)) if name == "languages"),
        "{res:?}"
    );
    let mut deletion = repo.begin_delete("JP".to_string()).await.unwrap();
    deletion
        .belongs_to_many(Regions::LANGUAGES)
        .detach_all()
        .await
        .unwrap();
    deletion.finish().await.unwrap();
    assert_eq!(all_links(&db).await, [other]);
}

#[tokio::test]
async fn deleting_a_parent_is_restricted_and_deletes_only_the_children_of_its_exact_key() {
    let (db, ctx) = setup().await;
    for key in KEYS {
        insert_region(&db, key).await;
        insert_shop(&db, key, key).await;
    }
    insert_region(&db, "Jp").await;
    let regions = ctx.repo::<Regions>();

    let res = regions.delete("JP".to_string()).await;
    assert!(
        matches!(&res, Err(RepoError::Restricted(name)) if name == "shops"),
        "{res:?}"
    );
    regions.delete("Jp".to_string()).await.unwrap();
    let mut deletion = regions.begin_delete("JP".to_string()).await.unwrap();
    deletion
        .has_many(Regions::SHOPS)
        .delete_all()
        .await
        .unwrap();
    deletion.finish().await.unwrap();

    let mut left: Vec<String> = all_shops(&db).await.into_iter().map(|s| s.name).collect();
    left.sort();
    assert_eq!(left, sorted(&KEYS[1..]));
}

#[tokio::test]
async fn children_with_a_string_key_are_found_by_the_exact_key() {
    let (db, ctx) = setup().await;
    let shop = insert_shop(&db, "JP", "shop").await;
    for code in ["A", "a", "A "] {
        insert_seal(&db, code, shop.id).await;
    }
    let seals_of = ctx.repo::<Shops>().has_many(Shops::SEALS, shop.id);

    seals_of
        .update(
            "a".to_string(),
            seals::ActiveModel {
                body: Set("edited".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    seals_of.delete("A".to_string()).await.unwrap();

    assert_eq!(
        seal_rows(&db, shop.id).await,
        [
            ("A ".to_string(), "seal A ".to_string()),
            ("a".to_string(), "edited".to_string())
        ]
    );
}

#[tokio::test]
async fn the_key_of_a_new_child_comes_from_the_repo() {
    let (db, ctx) = setup().await;
    let shop = insert_shop(&db, "JP", "shop").await;
    insert_seal(&db, "A", shop.id).await;
    let seals_of = ctx.repo::<Shops>().has_many(Shops::SEALS, shop.id);
    let body = |text: &str| seals::ActiveModel {
        body: Set(text.to_string()),
        ..Default::default()
    };

    let res = seals_of.update("B".to_string(), body("b")).await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    seals_of.insert(body("b")).await.unwrap();

    let rows = seal_rows(&db, shop.id).await;
    assert_eq!(rows.len(), 2);
    assert!(rows[1].0.starts_with("new-"));
    assert_eq!(rows[1].1, "b");
}

// ---- request bodies and the schema ----

#[tokio::test]
async fn the_key_is_read_from_the_body_only_when_adding() {
    let (db, ctx) = setup().await;

    let saved = patch_region(&ctx, None, json!({"id": "001", "name": "n"}))
        .await
        .unwrap();
    assert_eq!(saved.id, "001");

    let name = "n";
    for (data, expected) in [
        (json!({"id": "001", "name": name}), one("id", "unique")),
        (json!({"name": name}), one("id", "required")),
        (json!({"id": null, "name": name}), one("id", "required")),
        (json!({"id": "", "name": name}), one("id", "required")),
        (json!({"id": 1, "name": name}), one("id", "type")),
        (
            json!({"id": "12345678901", "name": name}),
            one("id", "max_length"),
        ),
    ] {
        assert_eq!(
            invalid(patch_region(&ctx, None, data.clone()).await),
            expected,
            "{data}"
        );
    }
    assert_eq!(
        invalid(patch_region(&ctx, Some("001"), json!({"id": "002"})).await),
        one("id", "read_only")
    );
    assert_eq!(region_ids(&db).await, ["001"]);
}

#[tokio::test]
async fn generated_string_keys_are_checked_before_the_insert() {
    let db = string_key_db().await;
    for (key, code) in [("", "required"), ("1234567890 ", "max_length")] {
        let mut r = registry();
        r.add(NumberedRegions(key)).conventions();
        r.verify();
        let ctx = verified(&db, r).await;
        let row = regions::ActiveModel {
            id: NotSet,
            name: Set("region".to_string()),
        };
        assert_eq!(
            validation(ctx.repo::<NumberedRegions>().save(row).await),
            one("id", code)
        );
    }
    assert!(region_ids(&db).await.is_empty());
}

#[tokio::test]
async fn a_repo_that_assigns_its_keys_can_refuse_them_from_the_body() {
    let db = string_key_db().await;
    let mut r = registry();
    r.add(NumberedRegions("R-1")).conventions();
    r.verify();
    let ctx = verified(&db, r).await;
    let repo = ctx.repo::<NumberedRegions>();

    let sent = json!({"data": {"id": "JP", "name": "n"}});
    assert_eq!(
        invalid(repo.patch(None, &sent).await),
        one("id", "read_only")
    );
    let patch = repo
        .patch(None, &json!({"data": {"name": "n"}}))
        .await
        .unwrap();
    assert_eq!(repo.save_patch(patch).await.unwrap().id, "R-1");
    let duplicate = repo
        .patch(None, &json!({"data": {"name": "another"}}))
        .await
        .unwrap();
    assert_eq!(
        invalid(repo.save_patch(duplicate).await),
        one("id", "unique")
    );
    assert_eq!(region_ids(&db).await, ["R-1"]);

    let schema = repo.new_schema().build().await.unwrap();
    assert_eq!(key_field(&to_json(&schema), "id")["readOnly"], true);
}

fn to_json(schema: &Schema) -> Value {
    serde_json::to_value(schema).unwrap()
}

fn key_field(schema: &Value, name: &str) -> Value {
    schema["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == name)
        .unwrap()
        .clone()
}

#[tokio::test]
async fn the_key_can_be_entered_only_in_the_schema_of_a_new_row() {
    let (_db, ctx) = setup().await;
    let field = |required: bool| {
        json!({"name": "id", "type": "string", "label": "id", "required": required,
               "nullable": false, "readOnly": !required, "maxLength": 10})
    };

    let repo = ctx.repo::<Regions>();
    let existing = to_json(&repo.schema().build().await.unwrap());
    let adding = to_json(&repo.new_schema().build().await.unwrap());
    assert_eq!(existing["entity"]["key"], "string");
    assert_eq!(key_field(&existing, "id"), field(false));
    assert_eq!(key_field(&adding, "id"), field(true));

    let shops = ctx.repo::<Shops>();
    let nested = to_json(
        &shops
            .new_schema()
            .contain(Shops::SEALS)
            .build()
            .await
            .unwrap(),
    );
    let code = key_field(&nested["relations"][0]["schema"], "code");
    assert_eq!(code["readOnly"], true);
    assert_eq!(code["required"], false);
}

// ---- verified connections ----

#[tokio::test]
async fn a_verified_connection_is_kept_by_transactions_and_commit_hooks() {
    let db = string_key_db().await;
    let log = Log::default();
    let ctx = verified(&db, string_registry(&log)).await;

    let tx = ctx.begin().await.unwrap();
    tx.repo::<Regions>().insert(region("JP")).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(log.take(), ["commit:true"]);
}

#[tokio::test]
async fn an_unverified_connection_refuses_every_read_and_write() {
    let db = string_key_db().await;
    let parent = insert_region(&db, "JP").await;
    let shop = insert_shop(&db, "JP", "shop").await;
    let language = insert_language(&db, "ja").await;
    let customer = insert_customer(&db, "c", true).await;
    let ctx = context(&db, identity(&["*"]), string_registry(&Log::default()));
    let repo = ctx.repo::<Regions>();
    let id = || "JP".to_string();

    let mut results: Vec<(&str, Result<(), RepoError>)> = vec![
        ("get", repo.get(id()).await.map(drop)),
        ("get_detail", repo.get_detail(id()).await.map(drop)),
        ("find", repo.find().all().await.map(drop)),
        ("count", repo.find().count().await.map(drop)),
        ("insert", repo.insert(region("KR")).await.map(drop)),
        ("save", repo.save(region("JP")).await.map(drop)),
        ("update", repo.update(id(), region("JP")).await.map(drop)),
        ("touch", repo.touch(id()).await.map(drop)),
        ("delete", repo.delete(id()).await),
        ("purge", repo.purge(id()).await),
        ("unchecked", repo.unchecked().get(id()).await.map(drop)),
    ];
    let repo = ctx.repo::<Regions>();
    results.push((
        "load",
        repo.load(std::slice::from_ref(&parent), Regions::SHOPS)
            .await
            .map(drop),
    ));
    results.push((
        "has_many",
        repo.has_many(Regions::SHOPS, id()).delete_all().await,
    ));
    results.push((
        "attach",
        repo.belongs_to_many(Regions::LANGUAGES, id())
            .attach(vec![language.id])
            .await,
    ));
    results.push((
        "detach",
        repo.belongs_to_many(Regions::LANGUAGES, id())
            .detach(vec![language.id])
            .await,
    ));
    results.push((
        "sync",
        repo.belongs_to_many(Regions::LANGUAGES, id())
            .sync(vec![])
            .await,
    ));
    results.push(("edit_relations", repo.edit_relations(id()).await.map(drop)));
    results.push(("begin_delete", repo.begin_delete(id()).await.map(drop)));
    results.push((
        "an integer key of the same registry",
        ctx.repo::<Customers>().get(customer.id).await.map(drop),
    ));
    let key = RowId::from(id());
    results.push((
        "check_parent_delete of a hasMany",
        Regions::SHOPS.check_parent_delete(&ctx, &key, false).await,
    ));
    results.push((
        "check_parent_delete of a manyToMany",
        Regions::LANGUAGES
            .check_parent_delete(&ctx, &key, false)
            .await,
    ));
    let body = json!({"data": {"shops": []}});
    let patched = match repo.patch(Some(id()), &body).await {
        Err(PatchError::Repo(error)) => Err(error),
        Err(other) => panic!("patch: {other:?}"),
        Ok(_) => Ok(()),
    };
    results.push(("patch", patched));

    for (operation, result) in results {
        assert!(
            matches!(result, Err(RepoError::UnverifiedKeys)),
            "{operation}: {result:?}"
        );
    }
    assert_eq!(region_ids(&db).await, ["JP"]);
    assert_eq!(all_shops(&db).await, [shop]);
}

#[tokio::test]
async fn a_connection_verified_by_another_registry_is_unverified() {
    let db = string_key_db().await;
    insert_region(&db, "JP").await;
    let connection = string_registry(&Log::default())
        .verify_keys(&db)
        .await
        .unwrap();
    let ctx = Context::new(
        identity(&["*"]),
        connection,
        AuthzMark::default(),
        Arc::new(string_registry(&Log::default())),
    );

    assert!(matches!(
        ctx.repo::<Regions>().get("JP".to_string()).await,
        Err(RepoError::UnverifiedKeys)
    ));
}

#[tokio::test]
async fn a_registry_without_string_keys_is_verified_without_a_query() {
    let mut db = db().await;
    let customer = insert_customer(&db, "c", true).await;
    let queries = Log::default();
    let seen = queries.clone();
    db.set_metric_callback(move |info| seen.push(info.statement.sql.clone()));
    let mut r = registry();
    r.add(Customers::new()).conventions();
    r.verify();

    let connection: Connection = r.verify_keys(&db).await.unwrap();

    assert_eq!(queries.take(), Vec::<String>::new());
    assert_eq!(
        connection.db().get_database_backend(),
        db.get_database_backend()
    );
    // A plain connection works as well.
    let ctx = context(&db, identity(&["*"]), r);
    ctx.repo::<Customers>().get(customer.id).await.unwrap();
}

// ---- column definitions ----

/// Definitions of a key column that do not compare or store strings as Rust does, with a part of
/// the reason reported.
fn inexact(backend: DbBackend) -> &'static [(&'static str, &'static str)] {
    match backend {
        DbBackend::MySql => &[
            (
                "varchar(10) COLLATE utf8mb4_0900_ai_ci",
                "utf8mb4_0900_ai_ci",
            ),
            (
                "varchar(10) COLLATE utf8mb4_0900_as_cs",
                "utf8mb4_0900_as_cs",
            ),
            ("varchar(10) COLLATE utf8mb4_bin", "utf8mb4_bin"),
            (
                "varchar(10) CHARACTER SET latin1 COLLATE latin1_bin",
                "latin1_bin",
            ),
            ("char(10) COLLATE utf8mb4_0900_bin", "type char"),
            ("varchar(9) COLLATE utf8mb4_0900_bin", "9 characters"),
        ],
        DbBackend::Postgres => &[
            ("varchar(10) COLLATE sk_ignore_case", "sk_ignore_case"),
            ("char(10)", "type bpchar"),
            ("varchar(9)", "9 characters"),
        ],
        _ => &[
            ("varchar(10) COLLATE NOCASE", "BINARY"),
            ("varchar(10) COLLATE RTRIM", "BINARY"),
            ("string", "type string"),
            ("integer", "type integer"),
        ],
    }
}

async fn create_collations(db: &DatabaseConnection) {
    if db.get_database_backend() == DbBackend::Postgres {
        db.execute_unprepared(
            "CREATE COLLATION sk_ignore_case \
             (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
        )
        .await
        .unwrap();
    }
}

/// The refused columns as `table.column`, sorted, with their reasons.
async fn refused(db: &DatabaseConnection) -> Vec<(String, String)> {
    match string_registry(&Log::default()).verify_keys(db).await {
        Ok(_) => Vec::new(),
        Err(VerifyKeysError::Columns(problems)) => {
            let mut out: Vec<(String, String)> = problems
                .into_iter()
                .map(|p| (format!("{}.{}", p.table, p.column), p.reason))
                .collect();
            out.sort();
            out
        }
        Err(other) => panic!("expected Columns: {other:?}"),
    }
}

fn names(problems: &[(String, String)]) -> Vec<&str> {
    problems.iter().map(|(name, _)| name.as_str()).collect()
}

#[tokio::test]
async fn a_column_that_does_not_compare_as_rust_does_is_refused_with_its_reason() {
    let db = string_key_db().await;
    create_collations(&db).await;
    assert!(refused(&db).await.is_empty());

    for (definition, reason) in inexact(db.get_database_backend()) {
        recreate(&db, regions::Entity, definition).await;
        let problems = refused(&db).await;
        assert_eq!(names(&problems), ["sk_regions.id"], "{definition}");
        assert!(
            problems[0].1.contains(reason),
            "{definition}: {}",
            problems[0].1
        );
    }
}

#[tokio::test]
async fn every_column_that_takes_part_in_a_string_key_is_checked() {
    let db = string_key_db().await;
    create_collations(&db).await;
    let backend = db.get_database_backend();
    let (bad, good) = (inexact(backend)[0].0, exact(backend));

    recreate(&db, shops::Entity, bad).await;
    assert_eq!(
        names(&refused(&db).await),
        ["sk_shops.language_code", "sk_shops.region_id"]
    );
    recreate(&db, shops::Entity, good).await;

    recreate(&db, seals::Entity, bad).await;
    assert_eq!(names(&refused(&db).await), ["sk_seals.code"]);
    recreate(&db, seals::Entity, good).await;

    recreate(&db, languages::Entity, bad).await;
    assert_eq!(names(&refused(&db).await), ["sk_languages.code"]);
    recreate(&db, languages::Entity, good).await;

    recreate(&db, region_languages::Entity, bad).await;
    assert_eq!(
        names(&refused(&db).await),
        [
            "sk_region_languages.language_code",
            "sk_region_languages.region_id"
        ]
    );

    // All problems are reported together, also for a table that does not exist.
    recreate(&db, languages::Entity, bad).await;
    db.execute_unprepared("DROP TABLE sk_seals").await.unwrap();
    assert_eq!(
        names(&refused(&db).await),
        [
            "sk_languages.code",
            "sk_region_languages.language_code",
            "sk_region_languages.region_id",
            "sk_seals.code"
        ]
    );
}

#[tokio::test]
async fn joined_columns_must_be_comparable_with_each_other() {
    let db = string_key_db().await;
    if db.get_database_backend() != DbBackend::Postgres {
        return;
    }
    recreate(&db, regions::Entity, "varchar(10) COLLATE \"C\"").await;
    assert!(
        refused(&db).await.is_empty(),
        "the default collation compares with any"
    );

    recreate(&db, shops::Entity, "varchar(10) COLLATE \"en-x-icu\"").await;

    let problems = refused(&db).await;
    assert_eq!(names(&problems), ["sk_shops.region_id"]);
    assert!(problems[0].1.contains("sk_regions.id"), "{}", problems[0].1);
}

#[tokio::test]
async fn a_table_in_another_schema_is_checked_there() {
    let db = db().await;
    let backend = db.get_database_backend();
    let schema = format!("cakedome_test_{}", uuid::Uuid::now_v7().simple());
    let create_schema = match backend {
        DbBackend::MySql => {
            format!("CREATE DATABASE {schema} CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_ci")
        }
        DbBackend::Sqlite => format!("ATTACH DATABASE ':memory:' AS {schema}"),
        _ => format!("CREATE SCHEMA {schema}"),
    };
    db.execute_unprepared(&create_schema).await.unwrap();
    OTHER_SCHEMA.set(schema).unwrap();
    create(&db, qualified::Entity, exact(backend)).await;

    type Qualified = DefaultRepo<qualified::Entity>;
    let mut r = registry();
    r.add(Qualified::new()).conventions();
    r.verify();
    let ctx = verified(&db, r).await;
    let row = qualified::ActiveModel {
        id: Set("JP".to_string()),
    };
    ctx.repo::<Qualified>().insert(row).await.unwrap();

    assert_eq!(
        ctx.repo::<Qualified>()
            .get("JP".to_string())
            .await
            .unwrap()
            .id,
        "JP"
    );
    if backend == DbBackend::Sqlite {
        let schema = OTHER_SCHEMA.get().unwrap();
        db.execute_unprepared(&format!(
            "CREATE UNIQUE INDEX {schema}.folded ON sk_qualified(id COLLATE NOCASE)"
        ))
        .await
        .unwrap();
        let mut r = registry();
        r.add(Qualified::new()).conventions();
        r.verify();
        let Err(VerifyKeysError::Columns(problems)) = r.verify_keys(&db).await else {
            panic!("expected the unique index in the attached database to be refused");
        };
        assert_eq!(problems[0].table, format!("{schema}.sk_qualified"));
        assert!(problems[0].reason.contains("NOCASE"));
    }
}

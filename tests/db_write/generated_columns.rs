//! Entities as sea-orm-cli writes them: strings without a length, and `i8`, `i16` and `f32` columns.

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::policy::Action;
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, Set};
use serde_json::{Value, json};

use crate::common::columns;
use crate::support::{Log, create_table, db, system_context};

mod products {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "products")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub name: String,
        pub country_code: Option<String>,
        pub flag: i8,
        pub stock: Option<i16>,
        #[sea_orm(column_type = "Float", nullable)]
        pub weight: Option<f32>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod countries {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "generated_countries")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub code: String,
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// Records the name of every row it saves.
#[derive(Default)]
struct Products {
    saved: Log,
}

impl Products {
    const COUNTRY: BelongsToOf<Self, Countries> =
        BelongsToOf::new("country", products::Column::CountryCode);
}

#[async_trait]
impl Dome for Products {
    type Entity = products::Entity;

    fn initialize(e: DomeConfig<'_, products::Entity>) -> DomeConfig<'_, products::Entity> {
        e.association(Self::COUNTRY)
            .default(products::Column::Flag, json!(1))
            .default(products::Column::Stock, json!(-32768))
            .default(products::Column::Weight, json!(0.5))
    }

    async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(true)
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut products::ActiveModel,
        _mode: WriteMode,
        _before: Option<&products::Model>,
    ) -> Result<(), RepoError> {
        self.saved.push(am.name.try_as_ref().unwrap());
        Ok(())
    }
}

struct Countries;

impl Countries {
    const PRODUCTS: HasManyOf<Self, Products> =
        HasManyOf::new("products", products::Column::CountryCode);
}

#[async_trait]
impl Dome for Countries {
    type Entity = countries::Entity;

    fn initialize(e: DomeConfig<'_, countries::Entity>) -> DomeConfig<'_, countries::Entity> {
        e.association(Self::PRODUCTS)
    }

    async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(true)
    }
}

async fn setup(db: &DatabaseConnection) -> (Context, Log) {
    create_table(db, products::Entity).await;
    if db.get_database_backend() == DbBackend::Postgres {
        // PostgreSQL has no TINYINT, and SQLx reads and writes an i8 as this type.
        db.execute_unprepared(
            "ALTER TABLE products DROP COLUMN flag, ADD COLUMN flag \"char\" NOT NULL",
        )
        .await
        .unwrap();
    }
    create_table(db, countries::Entity).await;
    let saved = Log::default();
    let mut r = Registry::new();
    r.add(Products {
        saved: saved.clone(),
    });
    r.add(Countries);
    r.verify();
    (system_context(db, r), saved)
}

fn country(code: &str) -> countries::ActiveModel {
    countries::ActiveModel {
        code: Set(code.to_string()),
        name: Set(format!("name of {code}")),
    }
}

fn codes<T: std::fmt::Debug>(res: Result<T, RepoError>) -> Vec<(String, &'static str)> {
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
async fn a_row_is_saved_from_json_and_read_back_the_same() {
    let db = db().await;
    let (ctx, _) = setup(&db).await;
    let repo = ctx.repo::<Products>();
    let mut input = json!({
        "name": "Pen", "country_code": null, "flag": -128, "stock": 32767, "weight": 0.1,
    });

    let am = repo.patch(None, &columns(input.clone())).await.unwrap();
    assert_eq!(am.weight, Set(Some(0.1)));
    let id = repo.insert(am).await.unwrap().id;

    let row = repo.get(id).await.unwrap();
    assert_eq!((row.flag, row.stock), (i8::MIN, Some(i16::MAX)));
    assert_eq!(row.weight, Some(0.1));
    let mut json = repo.to_json_one(&row.into()).await.unwrap();
    assert_eq!(json.as_object_mut().unwrap().remove("id"), Some(json!(id)));
    input["weight"] = json!(0.1_f32);
    assert_eq!(json, input);
}

#[tokio::test]
async fn defaults_fill_the_columns_an_insert_leaves_out() {
    let db = db().await;
    let (ctx, _) = setup(&db).await;
    let am = products::ActiveModel {
        name: Set("Pen".to_string()),
        ..Default::default()
    };

    let row = ctx.repo::<Products>().insert(am).await.unwrap();

    assert_eq!((row.flag, row.stock), (1, Some(i16::MIN)));
    assert_eq!(row.weight, Some(0.5));
}

#[tokio::test]
async fn an_update_with_equal_values_writes_nothing() {
    let db = db().await;
    let (ctx, saved) = setup(&db).await;
    let repo = ctx.repo::<Products>();
    let values = || products::ActiveModel {
        name: Set("Pen".to_string()),
        flag: Set(3),
        stock: Set(Some(4)),
        weight: Set(Some(0.1)),
        ..Default::default()
    };
    let row = repo.insert(values()).await.unwrap();
    assert_eq!(saved.take(), ["Pen"]);

    assert_eq!(repo.update(row.id, values()).await.unwrap(), row);
    assert!(saved.take().is_empty());

    let lighter = products::ActiveModel {
        weight: Set(Some(0.05)),
        ..Default::default()
    };
    let row = repo.update(row.id, lighter).await.unwrap();
    assert_eq!(row.weight, Some(0.05));
    assert_eq!(saved.take(), ["Pen"]);
}

#[tokio::test]
async fn a_string_without_a_length_can_be_a_key() {
    let db = db().await;
    let (ctx, _) = setup(&db).await;
    let countries = ctx.repo::<Countries>();
    let am = countries
        .patch(None, &columns(json!({"code": "JP", "name": "Japan"})))
        .await
        .unwrap();
    countries.insert(am).await.unwrap();
    let taken = countries.insert(country("JP")).await;
    assert_eq!(codes(taken), [("code".to_string(), "unique")]);

    let pen = |code: &str| products::ActiveModel {
        name: Set("Pen".to_string()),
        country_code: Set(Some(code.to_string())),
        ..Default::default()
    };
    let products = ctx.repo::<Products>();
    products.insert(pen("JP")).await.unwrap();
    let missing = products.insert(pen("XX")).await;
    assert_eq!(
        codes(missing),
        [("country_code".to_string(), "invalid_ref")]
    );

    let rows = countries
        .find()
        .contain(Countries::PRODUCTS.with(Products::COUNTRY))
        .all()
        .await
        .unwrap();
    let products = rows[0].related(Countries::PRODUCTS).unwrap();
    assert_eq!(products.len(), 1);
    let owner = products[0].related(Products::COUNTRY).unwrap().unwrap();
    assert_eq!(owner.name, "Japan");
}

#[tokio::test]
async fn a_value_too_long_for_a_string_without_a_length_is_refused_by_the_database() {
    let db = db().await;
    let (ctx, _) = setup(&db).await;
    let backend = db.get_database_backend();
    db.execute_unprepared("DROP TABLE generated_countries")
        .await
        .unwrap();
    db.execute_unprepared(
        "CREATE TABLE generated_countries (code VARCHAR(5) NOT NULL PRIMARY KEY, name VARCHAR(5) NOT NULL)",
    )
    .await
    .unwrap();
    let repo = ctx.repo::<Countries>();

    let input = columns(json!({"code": "JP", "name": "日本日本日本"}));
    let am = repo.patch(None, &input).await.unwrap();
    let saved = repo.insert(am).await;

    match backend {
        // SQLite does not look at the length.
        DbBackend::Sqlite => assert_eq!(saved.unwrap().name, "日本日本日本"),
        _ => assert!(matches!(saved, Err(RepoError::Db(_))), "{saved:?}"),
    }
}

#[tokio::test]
async fn a_value_outside_the_type_is_refused() {
    let db = db().await;
    let (ctx, _) = setup(&db).await;
    let repo = ctx.repo::<Products>();
    let refused: [(&str, &[Value]); 3] = [
        (
            "flag",
            &[json!(128), json!(-129), json!(1.5), json!("1"), json!(true)],
        ),
        (
            "stock",
            &[json!(32_768), json!(-32_769), json!(1.5), json!("1")],
        ),
        (
            "weight",
            &[json!(3.5e38), json!(-3.5e38), json!("1"), json!(true)],
        ),
    ];

    for (column, values) in refused {
        for value in values {
            let input = columns(json!({ column: value }));
            let result = repo.patch(Some(1), &input).await;
            assert_eq!(
                codes(result),
                [(column.to_string(), "type")],
                "{column}: {value}"
            );
        }
    }
    for (column, value) in [("weight", json!(3)), ("weight", json!(1e-50))] {
        let input = columns(json!({ column: value }));
        repo.patch(Some(1), &input).await.unwrap();
    }
}

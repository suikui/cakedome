//! Rows saved from JSON and read back, by the serde of the Model.

use std::sync::{Arc, Mutex};

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::observer::{Change, ChangeObserver};
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use sea_orm::entity::prelude::*;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{DbBackend, FromJsonQueryResult, Set};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::backend::runs_on;
use crate::common::{PlainDome, columns};
use crate::support::{create_table, db, system_context};

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::N(1))")]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    #[sea_orm(string_value = "L")]
    Low,
    #[sea_orm(string_value = "H")]
    High,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "i32", db_type = "Integer")]
pub enum State {
    #[sea_orm(num_value = 0)]
    Open,
    #[sea_orm(num_value = 1)]
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, FromJsonQueryResult)]
pub struct Size {
    pub width: u32,
}

mod jobs {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "jobs")]
    #[serde(rename_all = "camelCase")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub parent_id: Option<i64>,
        pub priority: Priority,
        pub state: State,
        #[sea_orm(column_type = "Json", nullable)]
        pub box_size: Option<Size>,
        #[sea_orm(default_value = 5)]
        pub weight: i32,
        #[serde(skip)]
        pub cost: Option<i32>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

struct Jobs;

impl Jobs {
    const PARENT: BelongsToOf<Self, Self> = BelongsToOf::new("parent", jobs::Column::ParentId);
    const CHILDREN: HasManyOf<Self, Self> = HasManyOf::new("children", jobs::Column::ParentId);
}

#[async_trait]
impl Dome for Jobs {
    type Entity = jobs::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, jobs::Entity>) -> DomeConfig<'_, jobs::Entity> {
        e.association(Self::PARENT)
            .association(Self::CHILDREN)
            .default(jobs::Column::State, json!("Open"))
            .unique([jobs::Column::ParentId, jobs::Column::Priority])
    }
}

/// Keeps the row after each change.
#[derive(Clone, Default)]
struct Rows(Arc<Mutex<Vec<Value>>>);

#[async_trait]
impl ChangeObserver for Rows {
    fn name(&self) -> &'static str {
        "rows"
    }

    async fn on_change(&self, _ctx: &Context, change: &Change<'_>) -> Result<(), RepoError> {
        self.0.lock().unwrap().push(json!(change.after));
        Ok(())
    }
}

async fn insert(ctx: &Context, row: Value) -> Result<jobs::Model, RepoError> {
    let repo = ctx.repo::<Jobs>();
    let am = repo.patch(None, &columns(row)).await?;
    repo.insert(am).await
}

/// The column with an error and its code.
fn refused<T: std::fmt::Debug>(result: Result<T, RepoError>) -> (String, &'static str) {
    match result {
        Err(RepoError::Validation(errors)) => {
            let (key, list) = errors.0.into_iter().next().unwrap();
            (key, list[0].code)
        }
        other => panic!("expected Validation: {other:?}"),
    }
}

#[tokio::test]
async fn a_row_is_saved_from_json_and_read_back_in_the_same_form() {
    let db = db().await;
    create_table(&db, jobs::Entity).await;
    let rows = Rows::default();
    let mut r = Registry::new();
    r.add(Jobs);
    r.observe(rows.clone());
    r.verify();
    let ctx = system_context(&db, r);
    let repo = ctx.repo::<Jobs>();

    let parent = insert(&ctx, json!({"priority": "high", "state": "Closed"}))
        .await
        .unwrap();
    assert_eq!(
        (parent.priority, parent.state, parent.weight),
        (Priority::High, State::Closed, 5),
        "the weight is the default in the database"
    );
    let child = json!({"parentId": parent.id, "priority": "low", "boxSize": {"width": 3}});
    let child = insert(&ctx, child).await.unwrap();
    assert_eq!(child.state, State::Open, "the default of the Dome");

    let mut read = repo.get(parent.id).await.unwrap();
    assert_eq!(read, parent);
    let expected_child = json!({
        "id": child.id,
        "parentId": parent.id,
        "priority": "low",
        "state": "Open",
        "boxSize": {"width": 3},
        "weight": 5,
    });
    let loaded = repo
        .find()
        .filter(jobs::Column::Id.eq(parent.id))
        .contain(Jobs::CHILDREN)
        .all()
        .await
        .unwrap();
    assert_eq!(
        json!(repo.to_json(&loaded).await.unwrap()),
        json!([{
            "id": parent.id,
            "parentId": null,
            "priority": "high",
            "state": "Closed",
            "boxSize": null,
            "weight": 5,
            "children": [expected_child],
        }])
    );
    assert_eq!(rows.0.lock().unwrap()[1], expected_child, "the observer");

    let change = columns(json!({"boxSize": {"width": 9}}));
    let change = repo.patch(Some(parent.id), &change).await.unwrap();
    read.box_size = Some(Size { width: 9 });
    assert_eq!(repo.update(parent.id, change).await.unwrap(), read);
}

#[tokio::test]
async fn errors_of_a_save_have_the_keys_of_the_json() {
    let db = db().await;
    create_table(&db, jobs::Entity).await;
    let mut r = Registry::new();
    r.add(Jobs);
    r.verify();
    let ctx = system_context(&db, r);

    let lost = insert(&ctx, json!({"priority": "low", "parentId": 99})).await;
    assert_eq!(refused(lost), ("parentId".to_string(), "invalid_ref"));
    let parent = insert(&ctx, json!({"priority": "low"})).await.unwrap();
    let child = || json!({"priority": "low", "parentId": parent.id});
    insert(&ctx, child()).await.unwrap();
    let twice = insert(&ctx, child()).await;
    assert_eq!(refused(twice), ("parentId".to_string(), "unique"));
}

mod boards {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "boards")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub states: Vec<State>,
        pub priorities: Option<Vec<Priority>>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// Types of PostgreSQL that SeaORM reads and writes as text.
mod hosts {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "hosts")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "Inet", select_as = "text", save_as = "inet")]
        pub address: String,
        #[sea_orm(
            column_type = "Interval(None, None)",
            select_as = "text",
            save_as = "interval",
            nullable
        )]
        pub lease: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

#[tokio::test]
async fn arrays_of_an_enum_are_saved_on_postgresql() {
    if !runs_on(&[DbBackend::Postgres]) {
        return;
    }
    let db = db().await;
    create_table(&db, boards::Entity).await;
    let mut r = Registry::new();
    r.add(PlainDome::<boards::Entity>::new());
    r.verify();
    let ctx = system_context(&db, r);
    let repo = ctx.repo::<PlainDome<boards::Entity>>();

    let board = json!({"states": ["Closed", "Open"], "priorities": ["high"]});
    let am = repo.patch(None, &columns(board)).await.unwrap();
    let row = repo.insert(am).await.unwrap();
    assert_eq!(
        repo.get(row.id).await.unwrap(),
        boards::Model {
            id: row.id,
            states: vec![State::Closed, State::Open],
            priorities: Some(vec![Priority::High]),
        }
    );

    let unknown = columns(json!({"states": ["Open", "Lost"]}));
    let unknown = repo.patch(Some(row.id), &unknown).await;
    assert_eq!(refused(unknown), ("states".to_string(), "invalid_choice"));
}

#[tokio::test]
async fn an_inet_and_an_interval_of_postgresql_are_saved_as_text() {
    if !runs_on(&[DbBackend::Postgres]) {
        return;
    }
    let db = db().await;
    create_table(&db, hosts::Entity).await;
    let mut r = Registry::new();
    r.add(PlainDome::<hosts::Entity>::new());
    r.verify();
    let ctx = system_context(&db, r);
    let repo = ctx.repo::<PlainDome<hosts::Entity>>();

    let host = json!({"address": "10.0.0.0/8", "lease": "1 day 02:00:00"});
    let am = repo.patch(None, &columns(host.clone())).await.unwrap();
    let row = repo.insert(am).await.unwrap();
    let mut json = repo.to_json_one(&row.clone().into()).await.unwrap();
    json.as_object_mut().unwrap().remove("id");
    assert_eq!(json, host);

    let change = columns(json!({"address": "192.168.0.0/16", "lease": null}));
    let change = repo.patch(Some(row.id), &change).await.unwrap();
    let was = hosts::Column::Address.eq("10.0.0.0/8");
    let row = repo.update_if(row.id, change, was).await.unwrap();
    assert_eq!(
        (row.address.as_str(), row.lease),
        ("192.168.0.0/16", None::<String>)
    );
}

#[tokio::test]
async fn the_code_uses_a_skipped_column_like_any_other() {
    let db = db().await;
    create_table(&db, jobs::Entity).await;
    let mut r = Registry::new();
    r.add(Jobs);
    r.verify();
    let ctx = system_context(&db, r);
    let repo = ctx.repo::<Jobs>();

    let mut am = repo
        .patch(None, &columns(json!({"priority": "low"})))
        .await
        .unwrap();
    am.cost = Set(Some(300));
    let row = repo.insert(am).await.unwrap();
    assert_eq!(row.cost, Some(300));
    let json = repo.to_json_one(&row.clone().into()).await.unwrap();
    assert!(json.get("cost").is_none());

    let change = columns(json!({"priority": "high"}));
    let change = repo.patch(Some(row.id), &change).await.unwrap();
    let row = repo.update(row.id, change).await.unwrap();
    assert_eq!((row.priority, row.cost), (Priority::High, Some(300)));
}

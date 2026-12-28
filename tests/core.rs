//! Defaults of the permission methods and Registry. No DB.

mod common;

use crate::common::Conventions;
use crate::common::{PlainDome, User};
use cakedome::dome::Dome;
use cakedome::marshal::WriteMode;
use cakedome::policy::Action;

mod widgets {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "widgets")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(100))")]
        pub name: String,
        pub created: DateTimeUtc,
        pub modified: DateTimeUtc,
        pub is_active: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod links {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "setting_links")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub widget_id: i64,
        pub created: DateTimeUtc,
        pub modified: DateTimeUtc,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

fn user(permissions: &[&str]) -> User {
    User::new(permissions)
}

#[test]
fn action_names() {
    assert_eq!(Action::View.as_str(), "view");
    assert_eq!(Action::Add.as_str(), "add");
    assert_eq!(Action::Edit.as_str(), "edit");
    assert_eq!(Action::Delete.as_str(), "delete");
}

#[tokio::test]
async fn default_row_access_and_column_access_allow_everything() {
    let p = PlainDome::<widgets::Entity>::new();
    let ctx = common::context(user(&[]));
    let rows = p.row_access(&ctx, Action::View).await.unwrap();
    assert!(rows.is_empty(), "default row_access adds no condition");
    let access = p.column_access(&ctx).await.unwrap();
    assert!(access.can_read(widgets::Column::Name));
    assert!(access.can_write(widgets::Column::Name));
}

#[tokio::test]
async fn default_hooks_allow_every_row() {
    use sea_orm::ActiveValue::NotSet;
    let p = PlainDome::<widgets::Entity>::new();
    let ctx = common::context(user(&[]));
    let now = chrono::Utc::now();
    let model = widgets::Model {
        id: 1,
        name: "a".into(),
        created: now,
        modified: now,
        is_active: true,
    };
    let mut am = widgets::ActiveModel {
        id: NotSet,
        name: NotSet,
        created: NotSet,
        modified: NotSet,
        is_active: NotSet,
    };
    p.before_save(&ctx, &mut am, WriteMode::Add, None)
        .await
        .unwrap();
    p.before_save(&ctx, &mut am, WriteMode::Edit, Some(&model))
        .await
        .unwrap();
    p.before_delete(&ctx, &model).await.unwrap();
}

#[test]
fn registry_knows_registered_entities_by_table_name() {
    let mut r = common::registry();
    r.add(PlainDome::<widgets::Entity>::new()).conventions();

    assert!(r.contains::<widgets::Entity>());
    assert!(!r.contains::<links::Entity>());
}

#[test]
#[should_panic(expected = "widgets")]
fn registering_the_same_entity_twice_panics() {
    let mut r = common::registry();
    r.add(PlainDome::<widgets::Entity>::new()).conventions();
    r.add(PlainDome::<widgets::Entity>::new()).conventions();
}

struct WidgetsDome;

impl cakedome::dome::Dome for WidgetsDome {
    type Entity = widgets::Entity;

    crate::common::can_by_user!();
}

#[test]
#[should_panic(expected = "widgets")]
fn registering_two_domes_for_the_same_entity_panics() {
    // Registering the same Entity twice panics even with a different Dome type.
    let mut r = common::registry();
    r.add(PlainDome::<widgets::Entity>::new()).conventions();
    r.add(WidgetsDome).conventions();
}

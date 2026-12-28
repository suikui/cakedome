//! Separating the Dome name from the table name. No DB.
//! Two DBs may share a table name; one Dome gets a distinct name so both can be registered.

mod common;

use crate::common::Conventions;
use crate::common::PlainDome;
use cakedome::association::{BelongsToOf, RelationInfo, RelationKind};
use cakedome::dome::Dome;
use cakedome::meta::Lifecycle;
use cakedome::registry::Registry;
use sea_orm::{DbBackend, EntityTrait, QueryTrait};

mod tenant_products {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "master_products")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub code: String,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        pub is_active: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// Same table name as the default-DB product and another `code` type.
mod common_products {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(schema_name = "common", table_name = "master_products")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub code: i32,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        pub is_active: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod items {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "items")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub title: String,
        pub common_product_id: Option<i64>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// Registered under a name different from its table name.
struct CommonProducts;

impl Dome for CommonProducts {
    type Entity = common_products::Entity;

    crate::common::can_by_user!();

    fn dome_name() -> &'static str {
        "common_master_products"
    }
}

type TenantProducts = PlainDome<tenant_products::Entity>;
type Items = PlainDome<items::Entity>;

const COMMON_PRODUCT: BelongsToOf<Items, CommonProducts> =
    BelongsToOf::new("common_product", items::Column::CommonProductId);

fn registry() -> Registry {
    let mut r = Registry::new();
    r.add(TenantProducts::new()).conventions();
    r.add(CommonProducts).conventions();
    r.add(Items::new())
        .conventions()
        .association(COMMON_PRODUCT);
    r
}

#[test]
fn name_defaults_to_the_table_name() {
    assert_eq!(<TenantProducts as Dome>::dome_name(), "master_products");
    assert_eq!(<Items as Dome>::dome_name(), "items");
    assert_eq!(
        <CommonProducts as Dome>::dome_name(),
        "common_master_products"
    );
}

#[test]
#[should_panic(expected = "a Dome with the same name is registered twice: master_products")]
fn registering_two_domes_with_the_same_name_panics() {
    let mut r = common::registry();
    r.add(TenantProducts::new()).conventions();
    r.add(PlainDome::<common_products::Entity>::new())
        .conventions();
}

#[test]
#[should_panic(expected = "an Entity is registered twice: master_products")]
fn registering_an_entity_twice_panics() {
    let mut r = common::registry();
    r.add(TenantProducts::new()).conventions();
    r.add(TenantProducts::new()).conventions();
}

#[test]
fn association_target_uses_the_dome_name() {
    let r = registry();
    let infos: Vec<RelationInfo> = r
        .meta_of::<items::Entity>()
        .unwrap()
        .relations
        .iter()
        .map(|a| a.info())
        .collect();
    assert_eq!(
        infos,
        [RelationInfo {
            name: "common_product",
            kind: RelationKind::BelongsTo,
            target: "common_master_products",
            through: None,
            foreign_key: "common_product_id",
            target_foreign_key: None,
            binding_key: None,
            target_binding_key: None,
            filtered: false,
            finder: false,
            sort: Vec::new(),
        }]
    );
}

#[test]
fn shared_settings_still_see_the_table_name() {
    // The test conventions depend on the table name (master_*), not the Dome name.
    let r = registry();
    let meta = r.meta_of::<common_products::Entity>().unwrap();
    assert_eq!(meta.lifecycle, Lifecycle::HardDelete);
    assert_eq!(meta.uniques, vec![vec!["code"]]);
}

#[test]
fn sql_uses_the_table_name_and_schema() {
    let common = common_products::Entity::find()
        .build(DbBackend::MySql)
        .to_string();
    assert!(
        common.contains("FROM `common`.`master_products`"),
        "common product has a DB name: {common}"
    );
    let tenant = tenant_products::Entity::find()
        .build(DbBackend::MySql)
        .to_string();
    assert!(
        tenant.contains("FROM `master_products`"),
        "default-DB product has no DB name: {tenant}"
    );
}

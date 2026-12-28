//! The Rust types of the columns that registration accepts. No DB.

mod common;

use crate::common::Conventions;
use crate::common::PlainDome;
use cakedome::registry::Registry;

mod offset_created {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "offset_created")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub created: DateTimeWithTimeZone,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod setting_wide_seq {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "setting_wide_seq")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub seq: i64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod all_kinds {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "all_kinds")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        #[sea_orm(column_type = "Text", nullable)]
        pub note: Option<String>,
        pub quantity: i32,
        pub total: Option<i64>,
        pub token: Uuid,
        pub flag: bool,
        pub on_day: Option<Date>,
        pub at: Option<DateTimeUtc>,
        pub is_active: bool,
        pub created: DateTimeUtc,
        pub modified: DateTimeUtc,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

fn registry() -> Registry {
    Registry::new()
}

#[test]
fn a_datetime_with_an_offset_registers_also_as_the_creation_time() {
    let mut r = registry();
    r.add(PlainDome::<offset_created::Entity>::new())
        .conventions();
    r.verify();
    let meta = r.meta_of::<offset_created::Entity>().unwrap();
    assert_eq!(meta.created_column, Some("created"));
}

#[test]
fn an_i64_order_column_registers() {
    let mut r = registry();
    r.add(PlainDome::<setting_wide_seq::Entity>::new())
        .conventions();
    r.verify();
    let meta = r.meta_of::<setting_wide_seq::Entity>().unwrap();
    assert_eq!(meta.order_column, Some("seq"));
}

#[test]
fn an_entity_with_the_common_types_registers() {
    let mut r = registry();
    r.add(PlainDome::<all_kinds::Entity>::new()).conventions();
    r.verify();
}

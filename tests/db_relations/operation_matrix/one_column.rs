//! The tables have a primary key of one column, which the database gives to a new row.

use sea_orm::ActiveValue::Set;
use sea_orm::{ColumnTrait, Condition};
use serde_json::{Value, json};

use crate::support::past;

// The other kind of key has the same cells.
#[allow(clippy::duplicate_mod)]
#[path = "cells.rs"]
mod cells;

pub mod things {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "things")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        /// What the parts and the links point at.
        pub code: Option<i64>,
        pub owner_id: Option<i64>,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        pub is_active: bool,
        pub created: DateTimeUtc,
        pub modified: DateTimeUtc,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod parts {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "parts")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub thing_code: Option<i64>,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        pub is_active: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod links {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "links")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub thing_code: i64,
        pub tag_id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))", nullable)]
        pub note: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// In the name of the rows that no operation is about.
const DECOY: &str = "decoy";

fn thing(id: i64) -> i64 {
    id
}

fn part(id: i64) -> i64 {
    id
}

fn the_thing(id: i64) -> Condition {
    Condition::all().add(things::Column::Id.eq(id))
}

fn seeded_thing(id: i64) -> things::Model {
    things::Model {
        id,
        code: None,
        owner_id: None,
        name: "thing".to_string(),
        is_active: true,
        created: past(),
        modified: past(),
    }
}

/// The database gives the key.
fn new_thing(_id: i64) -> things::ActiveModel {
    things::ActiveModel::default()
}

fn thing_input(_id: i64) -> Value {
    json!({})
}

fn seeded_part(id: i64) -> parts::ActiveModel {
    parts::ActiveModel {
        id: Set(id),
        thing_code: Set(Some(id)),
        name: Set("part".to_string()),
        is_active: Set(true),
    }
}

fn new_part(_id: i64) -> parts::ActiveModel {
    parts::ActiveModel::default()
}

fn link(id: i64) -> links::ActiveModel {
    links::ActiveModel {
        id: Set(id),
        thing_code: Set(id),
        tag_id: Set(id),
        note: Set(None),
    }
}

/// None: no two rows have a part of the key in common.
fn decoys(_ids: impl Iterator<Item = i64>) -> (Vec<things::ActiveModel>, Vec<parts::ActiveModel>) {
    (Vec::new(), Vec::new())
}

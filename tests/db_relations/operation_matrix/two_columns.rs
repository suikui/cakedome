//! The tables have a primary key of two columns, which the caller gives.

use sea_orm::ActiveValue::Set;
use sea_orm::{ActiveModelTrait, ColumnTrait, Condition};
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
        #[sea_orm(primary_key, auto_increment = false)]
        pub group_id: i32,
        #[sea_orm(primary_key, auto_increment = false)]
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
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: i64,
        #[sea_orm(primary_key, auto_increment = false)]
        pub line: i32,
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
        #[sea_orm(primary_key, auto_increment = false)]
        pub thing_code: i64,
        #[sea_orm(primary_key, auto_increment = false)]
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
const GROUP: i32 = 1;
const OTHER_GROUP: i32 = 2;
const LINE: i32 = 1;
const OTHER_LINE: i32 = 2;

fn thing(id: i64) -> (i32, i64) {
    (GROUP, id)
}

fn part(id: i64) -> (i64, i32) {
    (id, LINE)
}

fn the_thing(id: i64) -> Condition {
    Condition::all()
        .add(things::Column::GroupId.eq(GROUP))
        .add(things::Column::Id.eq(id))
}

fn seeded_thing(id: i64) -> things::Model {
    things::Model {
        group_id: GROUP,
        id,
        code: None,
        owner_id: None,
        name: "thing".to_string(),
        is_active: true,
        created: past(),
        modified: past(),
    }
}

fn new_thing(id: i64) -> things::ActiveModel {
    things::ActiveModel {
        group_id: Set(GROUP),
        id: Set(id),
        ..Default::default()
    }
}

fn thing_input(id: i64) -> Value {
    json!({"group_id": GROUP, "id": id})
}

fn seeded_part(id: i64) -> parts::ActiveModel {
    parts::ActiveModel {
        id: Set(id),
        line: Set(LINE),
        thing_code: Set(Some(id)),
        name: Set("part".to_string()),
        is_active: Set(true),
    }
}

fn new_part(id: i64) -> parts::ActiveModel {
    parts::ActiveModel {
        id: Set(id),
        line: Set(LINE),
        ..Default::default()
    }
}

fn link(id: i64) -> links::ActiveModel {
    links::ActiveModel {
        thing_code: Set(id),
        tag_id: Set(id),
        note: Set(None),
    }
}

/// Rows that share one column of their key with those of the cells.
fn decoys(ids: impl Iterator<Item = i64>) -> (Vec<things::ActiveModel>, Vec<parts::ActiveModel>) {
    ids.map(|id| {
        let thing = things::Model {
            group_id: OTHER_GROUP,
            name: DECOY.to_string(),
            ..seeded_thing(id)
        };
        let part = parts::ActiveModel {
            line: Set(OTHER_LINE),
            thing_code: Set(None),
            name: Set(DECOY.to_string()),
            ..seeded_part(id)
        };
        (things::ActiveModel::from(thing).reset_all(), part)
    })
    .unzip()
}

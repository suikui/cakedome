//! Datetime columns without an offset: their kind, Rust type and JSON. No DB.

mod common;

use cakedome::dome::VirtualField;
use cakedome::meta::FieldKind;
use cakedome::registry::Registry;
use chrono::NaiveDateTime;
use sea_orm::ActiveValue::Set;
use serde_json::{Value, json};

use crate::common::PlainDome;

mod events {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "events")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub at: Option<DateTime>,
        #[sea_orm(column_type = "Timestamp")]
        pub stamped: DateTimeUtc,
        pub zoned: DateTimeUtc,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod utc_in_datetime {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "utc_in_datetime")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "DateTime")]
        pub at: DateTimeUtc,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

type Events = PlainDome<events::Entity>;

fn at(input: Value) -> Result<Option<NaiveDateTime>, &'static str> {
    let registry = common::registry_of::<events::Entity>();
    match common::patch::<Events>(registry, Some(1), json!({"at": input})) {
        Ok(am) => match am.at {
            Set(at) => Ok(at),
            other => panic!("not set: {other:?}"),
        },
        Err(errors) => Err(errors.0["at"][0].code),
    }
}

fn time(text: &str) -> NaiveDateTime {
    text.parse().unwrap()
}

#[test]
fn the_kind_follows_the_column_type() {
    let kinds: Vec<(&str, &str)> = common::fields::<events::Entity>()
        .iter()
        .map(|field| (field.name, field.kind.as_str()))
        .collect();
    assert_eq!(
        kinds,
        [
            ("id", "big_integer"),
            ("at", "naive_datetime"),
            ("stamped", "datetime"),
            ("zoned", "datetime"),
        ]
    );
    let field = &common::fields::<events::Entity>()[1];
    assert_eq!(field.kind, FieldKind::NaiveDateTime);
}

#[test]
#[should_panic(expected = "utc_in_datetime.at")]
fn a_utc_time_in_a_datetime_column_panics_on_registration() {
    common::registry_of::<utc_in_datetime::Entity>();
}

#[test]
fn json_has_no_offset() {
    let expected = Some(time("2026-10-17T01:02:03.123456"));
    assert_eq!(at(json!("2026-10-17T01:02:03.123456")), Ok(expected));
    assert_eq!(at(json!("2026-10-17T01:02:03.123456789")), Ok(expected));
    let whole = Some(time("2026-10-17T01:02:03"));
    assert_eq!(at(json!("2026-10-17T01:02:03")), Ok(whole));
    assert_eq!(at(Value::Null), Ok(None));

    for refused in [
        json!("2026-10-17T01:02:03Z"),
        json!("2026-10-17T01:02:03+09:00"),
        json!("2026-10-17T01:02:03-09:00"),
        json!("2026-10-17T01:02"),
        json!("2026-10-17"),
        json!("2026-02-30T01:02:03"),
        json!("2026-10-17T23:59:60"),
        json!("0000-10-17T01:02:03"),
        json!("-0001-10-17T01:02:03"),
        json!("+10000-10-17T01:02:03"),
        json!(1_760_000_000),
    ] {
        assert_eq!(at(refused.clone()), Err("type"), "{refused}");
    }
}

#[test]
fn the_years_1_and_9999_are_accepted() {
    for text in ["0001-01-01T00:00:00", "9999-12-31T23:59:59.999999"] {
        assert_eq!(at(json!(text)), Ok(Some(time(text))));
    }
}

#[test]
fn a_row_shows_microseconds_without_an_offset() {
    let row = events::Model {
        id: 1,
        at: Some(time("2026-10-17T01:02:03")),
        stamped: chrono::DateTime::UNIX_EPOCH,
        zoned: chrono::DateTime::UNIX_EPOCH,
    };
    let registry = common::registry_of::<events::Entity>();
    let json = common::row_json::<Events>(registry, row);
    assert_eq!(json["at"], json!("2026-10-17T01:02:03.000000"));
    assert_eq!(json["stamped"], json!("1970-01-01T00:00:00.000000Z"));
}

#[test]
fn a_virtual_field_can_be_a_naive_datetime() {
    const NEXT_DAY: VirtualField<events::Entity, Option<NaiveDateTime>> =
        VirtualField::new("next_day");
    let mut r = Registry::new();
    r.add(Events::new()).virtual_field(NEXT_DAY, |v| {
        v.value(|_ctx, row| {
            let next = row.at.map(|at| at + chrono::Duration::days(1));
            Box::pin(async move { Ok(next) })
        })
    });
    let row = events::Model {
        id: 1,
        at: Some(time("2026-10-17T01:02:03")),
        stamped: chrono::DateTime::UNIX_EPOCH,
        zoned: chrono::DateTime::UNIX_EPOCH,
    };
    let json = common::row_json::<Events>(r, row);
    assert_eq!(json["next_day"], json!("2026-10-18T01:02:03.000000"));
}

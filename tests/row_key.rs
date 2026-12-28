//! Key types: `RowKey` of a row, `ColumnKey` of one column and the type-erased `RowId`. No DB.

mod common;

use crate::common::PlainDome;
use std::collections::HashSet;

use cakedome::key::{ColumnKey, Key, KeyKind, RowId, RowKey};
use serde_json::json;

mod widgets {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "widgets")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

#[test]
fn i64_kind_is_big_integer() {
    assert_eq!(<i64 as ColumnKey>::KIND, KeyKind::BigInteger);
}

#[test]
fn dome_key_type_is_the_entity_primary_key_type() {
    let id: Key<PlainDome<widgets::Entity>> = 5_i64;
    assert_eq!(id, 5);
}

#[test]
fn i64_does_not_generate_values() {
    assert_eq!(<i64 as RowKey>::generate(), None);
}

#[test]
fn i64_round_trips_through_row_id() {
    assert_eq!(12_i64.into_row_id(), RowId::Int(12));
    assert_eq!(i64::from_row_id(&RowId::Int(5)), Some(5));
    assert_eq!(
        i64::from_row_id(&RowId::Uuid(uuid::Uuid::from_u128(5))),
        None
    );
}

#[test]
fn unsigned_integers_are_keys_of_their_own() {
    assert_eq!(<u64 as ColumnKey>::KIND, KeyKind::BigUnsigned);
    assert_eq!(<u32 as ColumnKey>::KIND, KeyKind::Unsigned);
    assert_eq!(KeyKind::BigUnsigned.as_str(), "big_unsigned");
    assert_eq!(KeyKind::Unsigned.as_str(), "unsigned");
    assert_eq!(<u64 as RowKey>::generate(), None);
    assert_eq!(<u32 as RowKey>::generate(), None);

    let big = RowId::from(u64::MAX);
    assert_eq!(big, RowId::Uint(u64::MAX));
    assert_eq!(u64::MAX.into_row_id(), big);
    assert_eq!(u64::from_row_id(&big), Some(u64::MAX));
    assert_eq!(big.to_string(), "18446744073709551615");
    assert_eq!(big.to_json(), json!(u64::MAX));
    assert_eq!(big.to_value().unwrap(), sea_orm::Value::from(u64::MAX));

    let id = RowId::from(12_u32);
    assert_eq!(id, RowId::Uint32(12));
    assert_eq!(12_u32.into_row_id(), id);
    assert_eq!(u32::from_row_id(&id), Some(12));
    assert_eq!(id.to_string(), "12");
    assert_eq!(id.to_json(), json!(12));
    assert_eq!(id.to_value().unwrap(), sea_orm::Value::from(12_u32));

    assert_eq!(u64::from_row_id(&id), None);
    assert_eq!(u32::from_row_id(&RowId::Uint(12)), None);
    assert_eq!(i32::from_row_id(&id), None);
    assert_eq!(i64::from_row_id(&RowId::Uint(12)), None);
}

#[test]
fn i32_is_a_key_of_its_own() {
    assert_eq!(<i32 as ColumnKey>::KIND, KeyKind::Integer);
    assert_eq!(KeyKind::Integer.as_str(), "integer");
    assert_eq!(<i32 as RowKey>::generate(), None);

    let id = RowId::from(12_i32);
    assert_eq!(id, RowId::Int32(12));
    assert_eq!(12_i32.into_row_id(), id);
    assert_eq!(i32::from_row_id(&id), Some(12));
    assert_eq!(i64::from_row_id(&id), None);
    assert_eq!(i32::from_row_id(&RowId::Int(12)), None);
    assert_ne!(id, RowId::Int(12));

    assert_eq!(id.to_string(), "12");
    assert_eq!(id.to_json(), json!(12));
    assert_eq!(id.to_value().unwrap(), sea_orm::Value::from(12_i32));
}

#[test]
fn string_kind_is_string() {
    assert_eq!(<String as ColumnKey>::KIND, KeyKind::String);
    assert_eq!(KeyKind::String.as_str(), "string");
}

#[test]
fn string_does_not_generate_values() {
    assert_eq!(<String as RowKey>::generate(), None);
}

#[test]
fn string_round_trips_through_row_id() {
    assert_eq!("JP".to_string().into_row_id(), RowId::Str("JP".to_string()));
    assert_eq!(
        String::from_row_id(&RowId::Str("JP".to_string())),
        Some("JP".to_string())
    );
    assert_eq!(String::from_row_id(&RowId::Int(1)), None);
    assert_eq!(i64::from_row_id(&RowId::Str("5".to_string())), None);
    assert_eq!(RowId::from("JP".to_string()), RowId::Str("JP".to_string()));
    assert_eq!(
        RowId::Str("JP".to_string()).to_value(),
        Some(sea_orm::Value::from("JP".to_string()))
    );
}

#[test]
fn row_id_is_built_from_i64() {
    assert_eq!(RowId::from(3_i64), RowId::Int(3));
}

#[test]
fn row_id_to_string() {
    // Used in change history and logs: UUIDs are lowercase and hyphenated.
    assert_eq!(RowId::Int(12).to_string(), "12");
    assert_eq!(RowId::Str("JP ".to_string()).to_string(), "JP ");
    let uuid = uuid::Uuid::parse_str("0192F5C4-7A1B-7C3D-8E4F-0123456789AB").unwrap();
    assert_eq!(
        RowId::Uuid(uuid).to_string(),
        "0192f5c4-7a1b-7c3d-8e4f-0123456789ab"
    );
}

#[test]
fn row_id_to_json() {
    assert_eq!(RowId::Int(12).to_json(), json!(12));
    assert_eq!(RowId::Str("12".to_string()).to_json(), json!("12"));
    let uuid = uuid::Uuid::from_u128(1);
    assert_eq!(
        RowId::Uuid(uuid).to_json(),
        json!("00000000-0000-0000-0000-000000000001")
    );
}

#[test]
fn row_id_works_as_a_set_key() {
    let ids: HashSet<RowId> = [
        RowId::Int(1),
        RowId::Int(1),
        RowId::Uuid(uuid::Uuid::from_u128(1)),
        RowId::Str("1".to_string()),
        RowId::Str("1 ".to_string()),
    ]
    .into_iter()
    .collect();
    assert_eq!(ids.len(), 4);
}

#[test]
fn a_key_of_several_columns_round_trips_through_row_id() {
    let key = (12_i64, "ja".to_string());
    let id = RowId::Composite(vec![RowId::Int(12), RowId::Str("ja".to_string())]);
    assert_eq!(key.clone().into_row_id(), id);
    assert_eq!(<(i64, String)>::from_row_id(&id), Some(key));
    assert_eq!(<(String, i64)>::from_row_id(&id), None);
    assert_eq!(<(i64, String, i64)>::from_row_id(&id), None);
    assert_eq!(i64::from_row_id(&id), None);
    assert_eq!(<(i64, String)>::from_row_id(&RowId::Int(12)), None);
    assert_eq!(<(i64, uuid::Uuid) as RowKey>::generate(), None);

    assert_eq!(id.to_string(), "12,ja");
    assert_eq!(id.to_json(), json!([12, "ja"]));
    assert_eq!(id.to_value(), None, "no column holds it");
    let three = (1_i32, 2_u32, 3_u64).into_row_id();
    assert_eq!(
        three,
        RowId::Composite(vec![RowId::Int32(1), RowId::Uint32(2), RowId::Uint(3)])
    );
}

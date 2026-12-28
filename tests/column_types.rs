//! The JSON and the input errors of unsigned integers, times, bytes, enums, arrays and datetimes
//! with an offset. No DB.

mod common;

use cakedome::marshal::{FieldError, FieldErrors};
use chrono::{DateTime, NaiveDate, NaiveTime};
use sea_orm::ActiveValue::Set;
use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::common::{PlainDome, registry_of};

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "Enum", db_type = "Enum", enum_name = "status")]
pub enum Status {
    #[sea_orm(string_value = "draft")]
    Draft,
    #[sea_orm(string_value = "on sale")]
    OnSale,
}

/// The same type of the DB, written with `rs_type = "String"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "String", db_type = "Enum", enum_name = "status")]
pub enum TextStatus {
    #[sea_orm(string_value = "draft")]
    Draft,
    #[sea_orm(string_value = "on sale")]
    OnSale,
}

mod singles {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    use super::{Status, TextStatus};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "singles")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub tiny: Option<u8>,
        pub small: Option<u16>,
        pub medium: Option<u32>,
        pub big: Option<u64>,
        pub time: Option<Time>,
        pub bytes: Option<Vec<u8>>,
        #[sea_orm(column_type = "Binary(4)", nullable)]
        pub fixed: Option<Vec<u8>>,
        #[sea_orm(column_type = "VarBinary(StringLen::N(4))", nullable)]
        pub short: Option<Vec<u8>>,
        #[sea_orm(column_type = "Binary(255)", nullable)]
        pub generated_blob: Option<Vec<u8>>,
        #[sea_orm(column_type = "Blob", nullable)]
        pub blob: Option<Vec<u8>>,
        #[sea_orm(column_type = "custom(\"tinyblob\")", nullable)]
        pub tiny_blob: Option<Vec<u8>>,
        #[sea_orm(column_type = "custom(\"LONGBLOB\")", nullable)]
        pub long_blob: Option<Vec<u8>>,
        pub status: Option<Status>,
        pub text_status: Option<TextStatus>,
        pub at: Option<DateTimeWithTimeZone>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod arrays {
    use sea_orm::entity::prelude::*;
    use sea_orm::sea_query::RcOrArc;
    use serde::{Deserialize, Serialize};

    use super::{Status, TextStatus};

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "arrays")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub tags: Vec<String>,
        #[sea_orm(
            column_type = "Array(RcOrArc::new(ColumnType::String(StringLen::N(3))))",
            nullable
        )]
        pub codes: Option<Vec<String>>,
        pub numbers: Option<Vec<i32>>,
        pub prices: Option<Vec<Decimal>>,
        #[sea_orm(
            column_type = "Array(RcOrArc::new(ColumnType::Decimal(Some((5, 2)))))",
            nullable
        )]
        pub exact_prices: Option<Vec<Decimal>>,
        pub days: Option<Vec<Date>>,
        pub times: Option<Vec<Time>>,
        pub at: Option<Vec<DateTimeUtc>>,
        pub offsets: Option<Vec<DateTimeWithTimeZone>>,
        pub hashes: Option<Vec<Vec<u8>>>,
        pub documents: Option<Vec<Json>>,
        pub history: Option<Vec<Status>>,
        pub text_history: Option<Vec<TextStatus>>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

fn edit(row: Value) -> Result<singles::ActiveModel, FieldErrors> {
    common::patch::<PlainDome<singles::Entity>>(registry_of::<singles::Entity>(), Some(1), row)
}

fn edit_array(row: Value) -> Result<arrays::ActiveModel, FieldErrors> {
    common::patch::<PlainDome<arrays::Entity>>(registry_of::<arrays::Entity>(), Some(1), row)
}

fn json_of(row: singles::Model) -> Value {
    common::row_json::<PlainDome<singles::Entity>>(registry_of::<singles::Entity>(), row)
}

/// The only error of `result`, which is on `column`.
fn error_of<T: std::fmt::Debug>(result: Result<T, FieldErrors>, column: &str) -> FieldError {
    let errors = result.expect_err("validation fails").0;
    assert_eq!(errors.keys().collect::<Vec<_>>(), [column]);
    match errors[column].as_slice() {
        [error] => error.clone(),
        other => panic!("not one error: {other:?}"),
    }
}

fn assert_type_errors(column: &str, values: &[Value]) {
    for value in values {
        let error = error_of(edit(json!({ column: value })), column);
        assert_eq!(error.code, "type", "{column}: {value}");
    }
}

fn empty() -> singles::Model {
    singles::Model {
        id: 1,
        tiny: None,
        small: None,
        medium: None,
        big: None,
        time: None,
        bytes: None,
        fixed: None,
        short: None,
        generated_blob: None,
        blob: None,
        tiny_blob: None,
        long_blob: None,
        status: None,
        text_status: None,
        at: None,
    }
}

fn time(text: &str) -> NaiveTime {
    text.parse().unwrap()
}

#[test]
fn null_is_written_and_read_as_null() {
    let Value::Object(mut nulls) = json_of(empty()) else {
        panic!("not an object");
    };
    nulls.remove("id");
    assert_eq!(nulls.len(), 15);
    assert!(nulls.values().all(Value::is_null), "{nulls:?}");

    let am = edit(Value::Object(nulls)).unwrap();
    assert_eq!((am.tiny, am.small), (Set(None), Set(None)));
    assert_eq!((am.medium, am.big), (Set(None), Set(None)));
    assert_eq!((am.time, am.bytes), (Set(None), Set(None)));
    assert_eq!((am.status, am.text_status), (Set(None), Set(None)));
    assert_eq!(am.at, Set(None));

    let am = edit_array(json!({"codes": null, "history": null, "text_history": null})).unwrap();
    assert_eq!(am.codes, Set(None));
    assert_eq!((am.history, am.text_history), (Set(None), Set(None)));
    let error = error_of(edit_array(json!({"tags": null})), "tags");
    assert_eq!(error.code, "required");
}

#[test]
fn unsigned_integers_are_numbers_within_their_range() {
    let max = json!({
        "tiny": u8::MAX, "small": u16::MAX, "medium": u32::MAX, "big": u64::MAX,
    });
    let am = edit(max.clone()).unwrap();
    assert_eq!((am.tiny, am.small), (Set(Some(255)), Set(Some(65_535))));
    assert_eq!(am.medium, Set(Some(u32::MAX)));
    assert_eq!(am.big, Set(Some(u64::MAX)));
    let json = json_of(singles::Model {
        tiny: Some(u8::MAX),
        small: Some(u16::MAX),
        medium: Some(u32::MAX),
        big: Some(u64::MAX),
        ..empty()
    });
    for name in ["tiny", "small", "medium", "big"] {
        assert_eq!(json[name], max[name], "{name}");
        assert_type_errors(name, &[json!(-1), json!(1.5), json!("1"), json!(true)]);
    }
    assert_type_errors("tiny", &[json!(256)]);
    assert_type_errors("small", &[json!(65_536)]);
    assert_type_errors("medium", &[json!(4_294_967_296_u64)]);
    assert_type_errors("big", &[json!(1.8446744073709552e19)]);
}

#[test]
fn a_time_is_written_with_the_fraction_it_has() {
    for (value, text) in [
        ("09:30:00", "09:30:00"),
        ("00:00:00", "00:00:00"),
        ("09:30:00.5", "09:30:00.500"),
        ("23:59:59.000120", "23:59:59.000120"),
    ] {
        let json = json_of(singles::Model {
            time: Some(time(value)),
            ..empty()
        });
        assert_eq!(json["time"], json!(text));
        let am = edit(json!({ "time": text })).unwrap();
        assert_eq!(am.time, Set(Some(time(value))), "{text} is read back");
    }
}

#[test]
fn a_time_is_read_without_seconds_and_cut_to_microseconds() {
    for (input, value) in [
        ("09:30", "09:30:00"),
        ("00:00", "00:00:00"),
        ("09:30:15.1234567", "09:30:15.123456"),
    ] {
        let am = edit(json!({ "time": input })).unwrap();
        assert_eq!(am.time, Set(Some(time(value))), "{input}");
    }
    let refused = [
        "",
        "0930",
        "09",
        "24:00",
        "09:60",
        "09:30:60",
        "23:59:60",
        "09:30Z",
        "09:30:00+09:00",
        "2026-10-17T09:30:00",
        "09:30 AM",
    ];
    assert_type_errors("time", &refused.map(|text| json!(text)));
    assert_type_errors("time", &[json!(930), json!(true), json!(["09:30"])]);
}

#[test]
fn bytes_are_an_array_of_numbers() {
    for value in [vec![], vec![0, 255]] {
        let json = json_of(singles::Model {
            bytes: Some(value.clone()),
            ..empty()
        });
        assert_eq!(json["bytes"], json!(value));
        let am = edit(json!({ "bytes": value })).unwrap();
        assert_eq!(am.bytes, Set(Some(value)));
    }
    assert_type_errors("bytes", &[json!("AA=="), json!(1)]);
    let error = error_of(edit(json!({"bytes": [0, 256]})), "bytes");
    assert_eq!((error.code, &error.params["index"]), ("type", &json!(1)));
}

#[test]
fn bytes_have_the_limit_of_their_column() {
    let edit = |column: &str, bytes: usize| edit(json!({ column: vec![0; bytes] }));
    for (column, max) in [("fixed", 4), ("short", 4), ("tiny_blob", 255)] {
        edit(column, max).unwrap();
        let error = error_of(edit(column, max + 1), column);
        assert_eq!(error.code, "max_length", "{column}");
        assert_eq!(
            Value::Object(error.params),
            json!({"max": max, "unit": "bytes"})
        );
        assert_eq!(error.message, format!("Must be at most {max} bytes"));
    }
    // sea-orm-cli writes a BLOB as `Binary(255)`.
    for column in ["bytes", "generated_blob", "blob", "long_blob"] {
        edit(column, 65_536).unwrap();
    }
}

#[test]
fn an_enum_has_the_name_that_serde_gives_it() {
    let json = json_of(singles::Model {
        status: Some(Status::OnSale),
        text_status: Some(TextStatus::Draft),
        ..empty()
    });
    assert_eq!(json["status"], json!("OnSale"));
    assert_eq!(json["text_status"], json!("Draft"));

    let am = edit(json!({"status": "OnSale", "text_status": "OnSale"})).unwrap();
    assert_eq!(am.status, Set(Some(Status::OnSale)));
    assert_eq!(am.text_status, Set(Some(TextStatus::OnSale)));
}

#[test]
fn another_value_is_not_a_choice_of_an_enum() {
    for column in ["status", "text_status"] {
        for value in [
            json!(""),
            json!("draft"),
            json!("on sale"),
            json!("Draft "),
            json!("\0"),
            json!(0),
            json!(true),
            json!(["Draft"]),
        ] {
            let error = error_of(edit(json!({ column: value })), column);
            assert_eq!(error.code, "invalid_choice", "{column}: {value}");
            assert_eq!(
                Value::Object(error.params),
                json!({"choices": ["Draft", "OnSale"]})
            );
            assert_eq!(error.message, "This value is not one of the choices");
        }
    }
}

#[test]
fn a_datetime_with_an_offset_is_read_as_utc() {
    let at = |text: &str| DateTime::parse_from_rfc3339(text).unwrap();
    let json = json_of(singles::Model {
        at: Some(at("2026-10-17T10:02:03.123456+09:00")),
        ..empty()
    });
    assert_eq!(json["at"], json!("2026-10-17T10:02:03.123456+09:00"));

    let am = edit(json!({"at": "2026-10-17T10:02:03.1234567+09:00"})).unwrap();
    let value = am.at.unwrap().unwrap();
    assert_eq!(value, at("2026-10-17T01:02:03.123456Z"));
    assert_eq!(value.offset().local_minus_utc(), 0, "kept in UTC");

    let refused = ["2026-10-17T10:02:03", "0000-01-01T00:00:00Z", "2026-10-17"];
    assert_type_errors("at", &refused.map(|text| json!(text)));
}

#[test]
fn an_array_has_the_json_of_its_elements() {
    let day = |d| NaiveDate::from_ymd_opt(2026, 10, d).unwrap();
    let at = DateTime::parse_from_rfc3339("2026-10-17T10:00:00+09:00").unwrap();
    let row = arrays::Model {
        id: 1,
        tags: vec!["a".to_string(), "b,\"c".to_string()],
        codes: Some(vec![]),
        numbers: Some(vec![i32::MIN, 0]),
        // As read from a NUMERIC(10, 2)[], whose digits the entity does not have.
        prices: Some(vec![Decimal::new(1250, 2), Decimal::new(3, 0)]),
        exact_prices: Some(vec![Decimal::new(125, 1)]),
        days: Some(vec![day(17), day(1)]),
        times: Some(vec![time("09:30:00")]),
        at: Some(vec![at.to_utc()]),
        offsets: Some(vec![at]),
        hashes: Some(vec![vec![0], vec![]]),
        documents: Some(vec![json!({"a": 1}), json!([])]),
        history: Some(vec![Status::Draft, Status::OnSale]),
        text_history: Some(vec![TextStatus::Draft]),
    };
    let json = json!({
        "id": 1,
        "tags": ["a", "b,\"c"],
        "codes": [],
        "numbers": [-2147483648, 0],
        "prices": ["12.50", "3"],
        "exact_prices": ["12.5"],
        "days": ["2026-10-17", "2026-10-01"],
        "times": ["09:30:00"],
        "at": ["2026-10-17T01:00:00Z"],
        "offsets": ["2026-10-17T10:00:00+09:00"],
        "hashes": [[0], []],
        "documents": [{"a": 1}, []],
        "history": ["Draft", "OnSale"],
        "text_history": ["Draft"],
    });

    let written =
        common::row_json::<PlainDome<arrays::Entity>>(registry_of::<arrays::Entity>(), row.clone());
    assert_eq!(written, json);

    let mut input = json;
    input.as_object_mut().unwrap().remove("id");
    let am = edit_array(input).unwrap();
    assert_eq!(am.tags, Set(row.tags));
    assert_eq!(am.codes, Set(row.codes));
    assert_eq!(am.numbers, Set(row.numbers));
    assert_eq!(am.prices, Set(row.prices));
    assert_eq!(am.exact_prices, Set(row.exact_prices));
    assert_eq!((am.days, am.times), (Set(row.days), Set(row.times)));
    assert_eq!((am.at, am.offsets), (Set(row.at), Set(row.offsets)));
    assert_eq!(am.hashes, Set(row.hashes));
    assert_eq!(am.documents, Set(row.documents));
    assert_eq!(am.history, Set(row.history));
    assert_eq!(am.text_history, Set(row.text_history));
}

#[test]
fn an_error_of_an_element_has_its_position() {
    for (column, value, code, params) in [
        ("tags", json!(["a", 1, 2]), "type", json!({"index": 1})),
        ("tags", json!([null]), "type", json!({"index": 0})),
        ("tags", json!(["a", "b\0"]), "type", json!({"index": 1})),
        ("tags", json!([["a"]]), "type", json!({"index": 0})),
        (
            "codes",
            json!(["abc", "日本語", "abcd"]),
            "max_length",
            json!({"index": 2, "max": 3, "unit": "chars"}),
        ),
        (
            "numbers",
            json!([1, 2_147_483_648_i64]),
            "type",
            json!({"index": 1}),
        ),
        // A wrong type comes before a limit, also after it in the array.
        (
            "codes",
            json!(["abc", "abcd", 5]),
            "type",
            json!({"index": 2}),
        ),
        ("prices", json!(["1.234", "x"]), "type", json!({"index": 1})),
        (
            "exact_prices",
            json!(["1.234"]),
            "decimal_places",
            json!({"index": 0, "scale": 2}),
        ),
        ("days", json!(["2026-02-30"]), "type", json!({"index": 0})),
        (
            "history",
            json!(["Draft", "sold"]),
            "invalid_choice",
            json!({"index": 1, "choices": ["Draft", "OnSale"]}),
        ),
    ] {
        let mut error = error_of(edit_array(json!({ column: value })), column);
        assert_eq!(error.code, code, "{column}: {value}");
        error.params.remove("detail");
        assert_eq!(Value::Object(error.params), params, "{column}: {value}");
    }
    for value in [json!("a"), json!({}), json!(1)] {
        let error = error_of(edit_array(json!({ "tags": value })), "tags");
        assert_eq!(error.code, "type");
        assert!(!error.params.contains_key("index"), "{value}");
    }
}

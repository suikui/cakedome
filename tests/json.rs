//! The JSON of a row and the input of `Repo::patch`, which the serde of the Model decides. No DB.

mod common;

use cakedome::dome::{Dome, DomeConfig, DomeEntity, VirtualField, VirtualFuture};
use cakedome::marshal::FieldErrors;
use cakedome::registry::Registry;
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::FromJsonQueryResult;
use sea_orm::entity::prelude::*;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

use crate::common::{PlainDome, panic_message};

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::N(1))")]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[sea_orm(string_value = "D")]
    Draft,
    #[sea_orm(string_value = "S")]
    Shipped,
}

/// Neither the 0 of an integer nor an empty string is a choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "i32", db_type = "Integer")]
pub enum Rank {
    #[sea_orm(num_value = 1)]
    Low,
    #[sea_orm(num_value = 2)]
    High,
}

/// Here the 0 is a choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "i32", db_type = "Integer")]
pub enum State {
    #[sea_orm(num_value = 0)]
    Open,
    #[sea_orm(num_value = 1)]
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, FromJsonQueryResult)]
pub struct Address {
    pub city: String,
    pub rank: Rank,
    pub since: Date,
    pub note: Option<String>,
}

mod orders {
    use super::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "orders")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(5))")]
        pub number: String,
        pub status: Status,
        pub rank: Rank,
        #[sea_orm(column_type = "Json")]
        pub address: Address,
        #[sea_orm(column_type = "Decimal(Some((10, 2)))")]
        pub total: Decimal,
        #[sea_orm(column_type = "custom(\"MEDIUMINT\")")]
        pub weight: i32,
        #[sea_orm(default_value = 0)]
        pub views: i32,
        #[sea_orm(column_type = "Inet", nullable)]
        pub host: Option<String>,
        pub due: Option<Date>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod arrays {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "arrays")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub numbers: Vec<i32>,
        pub states: Vec<State>,
        pub ranks: Option<Vec<Rank>>,
        #[sea_orm(column_type = "Array(RcOrArc::new(ColumnType::String(StringLen::N(3))))")]
        pub codes: Vec<String>,
        pub days: Vec<Date>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod limits {
    use super::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "limits")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "Decimal(Some((10, 2)))")]
        pub amount: Decimal,
        /// A decimal without digits, as sea-orm-cli can write.
        pub open: Decimal,
        #[sea_orm(column_type = "Decimal(Some((2, 2)))")]
        pub rate: Decimal,
        pub single: f32,
        pub day: Date,
        pub time: Time,
        pub at: DateTimeUtc,
        pub local: DateTime,
        pub offset: DateTimeWithTimeZone,
        pub zoned: DateTimeLocal,
        #[sea_orm(column_type = "VarBinary(StringLen::N(3))")]
        pub bytes: Vec<u8>,
        pub json: Json,
        /// NULL is allowed in the table, but the Rust type cannot hold it.
        #[sea_orm(nullable)]
        pub text: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// The JSON has other names than the columns, and not all of them.
mod people {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "people")]
    #[serde(rename_all = "camelCase")]
    pub struct Model {
        #[sea_orm(primary_key)]
        #[serde(skip_deserializing)]
        pub id: i64,
        pub first_name: String,
        #[serde(rename = "surname")]
        pub last_name: String,
        #[serde(skip)]
        pub password_hash: String,
        #[serde(skip_serializing)]
        pub pin_code: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        pub nick_name: Option<String>,
        /// Not a column.
        #[sea_orm(ignore)]
        pub age: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// A Japanese postal code, which none of the samples of cakedome is.
fn postal_code<'de, D: Deserializer<'de>>(json: D) -> Result<String, D::Error> {
    let code = String::deserialize(json)?;
    match code.split_once('-') {
        Some((area, town)) if area.len() == 3 && town.len() == 4 => Ok(code),
        _ => Err(serde::de::Error::custom("use the form 100-0001")),
    }
}

mod shops {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "shops")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub name: String,
        #[serde(deserialize_with = "postal_code")]
        pub postal_code: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// A document that reads what it writes, unless the note is empty.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, FromJsonQueryResult)]
pub struct Memo {
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// Memos in one text, which is not the form they are saved in.
fn memos_in_a_text<'de, D: Deserializer<'de>>(json: D) -> Result<Vec<Memo>, D::Error> {
    let text = String::deserialize(json)?;
    let memo = |line: &str| {
        let (title, note) = line.split_once(':')?;
        Some(Memo {
            title: title.to_string(),
            note: note.to_string(),
        })
    };
    let memos: Option<Vec<Memo>> = text.lines().map(memo).collect();
    memos.ok_or_else(|| serde::de::Error::custom("use the form title:note"))
}

mod boards {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "boards")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "Json")]
        pub memos: Vec<Memo>,
        #[sea_orm(column_type = "Json")]
        #[serde(deserialize_with = "memos_in_a_text")]
        pub imported: Vec<Memo>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// A column that is not in the JSON, and another with an alias like its name.
mod logins {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "logins")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[serde(skip)]
        pub user_name: String,
        #[serde(alias = "username")]
        pub login: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// Names that serde and SeaORM change in different ways: SeaORM drops a `_` at an end.
macro_rules! underscored {
    ($name:ident, $style:literal, $(#[$attribute:meta])* $field:ident) => {
        mod $name {
            use super::*;

            #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
            #[sea_orm(table_name = "underscored")]
            #[serde(rename_all = $style)]
            pub struct Model {
                #[sea_orm(primary_key)]
                pub id: i64,
                pub plain_name: i32,
                $(#[$attribute])*
                pub $field: i32,
            }

            #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
            pub enum Relation {}

            impl ActiveModelBehavior for ActiveModel {}
        }
    };
}

underscored!(snake_start, "snake_case", _version);
underscored!(snake_end, "snake_case", kind_);
underscored!(kebab_start, "kebab-case", _version);
underscored!(upper_snake_start, "SCREAMING_SNAKE_CASE", _version);
underscored!(
    only_written,
    "snake_case",
    #[serde(skip_deserializing)]
    _version
);
underscored!(
    only_read,
    "snake_case",
    #[serde(skip_serializing)]
    _version
);
underscored!(
    aliased,
    "snake_case",
    #[serde(alias = "version")]
    _version
);
underscored!(camel_start, "camelCase", _version);
underscored!(
    skipped,
    "snake_case",
    #[serde(skip)]
    _version
);
underscored!(
    named,
    "snake_case",
    #[serde(rename = "_version")]
    _version
);

mod renamed_out {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "renamed_out")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[serde(rename(serialize = "title"))]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod same_key {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "same_key")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[serde(skip)]
        pub name: String,
        #[serde(rename = "name")]
        pub secret_name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod join_data {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "join_data")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[serde(rename = "_joinData")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// Read through another struct, so that the value of one column can come from the others.
macro_rules! converted {
    ($name:ident, $attribute:meta, $convert:item) => {
        mod $name {
            use super::*;

            #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
            #[sea_orm(table_name = "periods")]
            #[$attribute]
            pub struct Model {
                #[sea_orm(primary_key)]
                pub id: i64,
                pub starts: i32,
                pub ends: i32,
                pub days: i32,
            }

            #[derive(Deserialize)]
            pub struct Raw {
                id: i64,
                starts: i32,
                ends: i32,
                #[serde(rename = "days")]
                _days: i32,
            }

            impl Raw {
                fn into_model(self) -> Model {
                    Model {
                        id: self.id,
                        starts: self.starts,
                        ends: self.ends,
                        days: self.ends - self.starts,
                    }
                }
            }

            $convert

            #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
            pub enum Relation {}

            impl ActiveModelBehavior for ActiveModel {}
        }
    };
}

converted!(
    converted,
    serde(from = "Raw"),
    impl From<Raw> for Model {
        fn from(raw: Raw) -> Self {
            raw.into_model()
        }
    }
);
converted!(
    converted_if_valid,
    serde(try_from = "Raw"),
    impl TryFrom<Raw> for Model {
        type Error = String;

        fn try_from(raw: Raw) -> Result<Self, String> {
            if raw.ends - raw.starts > 365 {
                return Err("too long".to_string());
            }
            Ok(raw.into_model())
        }
    }
);

mod flattened {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "flattened")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "Json")]
        #[serde(flatten)]
        pub address: Address,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

fn registry_with<E: DomeEntity>(
    configure: impl FnOnce(DomeConfig<'_, E>) -> DomeConfig<'_, E>,
) -> Registry {
    let mut r = Registry::new();
    configure(r.add(PlainDome::<E>::new()));
    r
}

fn plain<E: DomeEntity>() -> Registry {
    registry_with::<E>(|e| e)
}

fn edit<E: DomeEntity<PrimaryKey: PrimaryKeyTrait<ValueType = i64>>>(
    input: Value,
) -> Result<E::ActiveModel, FieldErrors> {
    common::patch::<PlainDome<E>>(plain::<E>(), Some(1), input)
}

fn add<E: DomeEntity>(registry: Registry, input: Value) -> Result<E::ActiveModel, FieldErrors> {
    common::patch::<PlainDome<E>>(registry, None, input)
}

/// The errors as an API returns them, without the messages.
fn errors_of<T: std::fmt::Debug>(result: Result<T, FieldErrors>) -> Value {
    let mut errors = json!(result.unwrap_err());
    for list in errors.as_object_mut().unwrap().values_mut() {
        for error in list.as_array_mut().unwrap() {
            let message = error.as_object_mut().unwrap().remove("message");
            assert!(message.is_some_and(|m| !m.as_str().unwrap().is_empty()));
        }
    }
    errors
}

/// The code of the only error of each value of `column`.
fn assert_codes<E: DomeEntity<PrimaryKey: PrimaryKeyTrait<ValueType = i64>>>(
    column: &str,
    code: &str,
    values: &[Value],
) {
    for value in values {
        let errors = errors_of(edit::<E>(json!({ column: value })));
        assert_eq!(errors[column][0]["code"], code, "{column}: {value}");
    }
}

fn order() -> orders::Model {
    orders::Model {
        id: 1,
        number: "A-1".to_string(),
        status: Status::Shipped,
        rank: Rank::High,
        address: Address {
            city: "Tokyo".to_string(),
            rank: Rank::Low,
            since: "2026-01-02".parse().unwrap(),
            note: None,
        },
        total: "12.5".parse().unwrap(),
        weight: 3,
        views: 0,
        host: Some("10.0.0.1".to_string()),
        due: None,
    }
}

fn order_json() -> Value {
    json!({
        "id": 1,
        "number": "A-1",
        "status": "shipped",
        "rank": "High",
        "address": {"city": "Tokyo", "rank": "Low", "since": "2026-01-02", "note": null},
        "total": "12.5",
        "weight": 3,
        "views": 0,
        "host": "10.0.0.1",
        "due": null,
    })
}

#[test]
fn a_row_has_the_json_of_its_model_and_is_read_back_from_it() {
    let json = common::row_json::<PlainDome<orders::Entity>>(plain::<orders::Entity>(), order());
    assert_eq!(json, order_json());

    let mut input = order_json();
    input.as_object_mut().unwrap().remove("id");
    let am = edit::<orders::Entity>(input).unwrap();

    let row = order();
    assert_eq!(
        am,
        orders::ActiveModel {
            id: Set(row.id),
            number: Set(row.number),
            status: Set(row.status),
            rank: Set(row.rank),
            address: Set(row.address),
            total: Set(row.total),
            weight: Set(row.weight),
            views: Set(row.views),
            host: Set(row.host),
            due: Set(None),
        }
    );
}

#[test]
fn an_edit_sets_only_the_columns_in_the_input() {
    let am = edit::<orders::Entity>(json!({"status": "draft", "host": null})).unwrap();

    assert_eq!(
        am,
        orders::ActiveModel {
            id: Set(1),
            status: Set(Status::Draft),
            host: Set(None),
            ..Default::default()
        }
    );
}

#[test]
fn every_column_with_an_error_is_reported_at_once() {
    let input = json!({
        "id": 3,
        "nope": 1,
        "number": "A-12345",
        "status": "lost",
        "rank": 2,
        "address": {"city": "Tokyo"},
        "total": "1.234",
        "weight": "3",
        "views": null,
        "due": "2026-13-01",
        "host": "10.0.0.2",
    });

    assert_eq!(
        errors_of(edit::<orders::Entity>(input)),
        json!({
            "id": [{"code": "read_only"}],
            "nope": [{"code": "unknown"}],
            "number": [{"code": "max_length", "params": {"max": 5, "unit": "chars"}}],
            "status": [{"code": "invalid_choice", "params": {"choices": ["draft", "shipped"]}}],
            "rank": [{"code": "invalid_choice", "params": {"choices": ["Low", "High"]}}],
            "address": [{"code": "type", "params": {"detail": "missing field `rank`"}}],
            "total": [{"code": "decimal_places", "params": {"scale": 2}}],
            "weight": [{
                "code": "type",
                "params": {"detail": "invalid type: string \"3\", expected i32"},
            }],
            "views": [{"code": "required"}],
            "due": [{"code": "type", "params": {"detail": "input is out of range"}}],
        })
    );
}

#[test]
fn an_add_requires_the_columns_that_have_no_other_value() {
    let errors = errors_of(add::<orders::Entity>(plain::<orders::Entity>(), json!({})));

    let required: Vec<&String> = errors.as_object().unwrap().keys().collect();
    assert_eq!(
        required,
        ["address", "number", "rank", "status", "total", "weight"],
        "`views` has a default in the database"
    );
}

#[test]
fn the_error_of_an_element_has_its_position() {
    let input = json!({
        "numbers": [1, "2"],
        "states": ["Open", "Closed", 2],
        "ranks": ["Low", "None"],
        "codes": ["abc", "abcd"],
        "days": ["2026-01-01", "0000-01-01"],
    });

    let errors = errors_of(edit::<arrays::Entity>(input));

    let states = json!(["Open", "Closed"]);
    assert_eq!(
        errors,
        json!({
            "numbers": [{
                "code": "type",
                "params": {"detail": "invalid type: string \"2\", expected i32", "index": 1},
            }],
            "states": [{"code": "invalid_choice", "params": {"choices": states, "index": 2}}],
            "ranks": [{"code": "invalid_choice", "params": {"choices": ["Low", "High"], "index": 1}}],
            "codes": [{"code": "max_length", "params": {"max": 3, "unit": "chars", "index": 1}}],
            "days": [{"code": "type", "params": {"index": 1}}],
        })
    );

    let am = edit::<arrays::Entity>(json!({"states": ["Closed", "Open"], "ranks": null})).unwrap();
    assert_eq!(am.states, Set(vec![State::Closed, State::Open]));
    assert_eq!(am.ranks, Set(None));
    assert_eq!(am.numbers, NotSet);
}

#[test]
fn null_is_required_where_the_table_or_the_rust_type_has_no_null() {
    assert_codes::<limits::Entity>("amount", "required", &[json!(null)]);
    assert_codes::<limits::Entity>("text", "required", &[json!(null)]);
    // The Rust type of a JSON column would take it.
    assert_codes::<limits::Entity>("json", "required", &[json!(null)]);
}

#[test]
fn an_add_requires_a_column_whose_rust_type_has_no_null() {
    let errors = errors_of(add::<limits::Entity>(plain::<limits::Entity>(), json!({})));
    assert_eq!(errors["text"], json!([{"code": "required"}]));
}

#[test]
fn values_that_a_database_refuses_or_changes_are_refused() {
    let long = "0.1234567890123456789012345678901";
    assert_codes::<limits::Entity>("amount", "decimal_places", &[json!("1.234"), json!(1.234)]);
    assert_codes::<limits::Entity>("amount", "max_digits", &[json!("123456789")]);
    assert_codes::<limits::Entity>("rate", "max_digits", &[json!("1"), json!("-1.25")]);
    assert_codes::<limits::Entity>("open", "type", &[json!(long)]);
    assert_codes::<limits::Entity>("single", "type", &[json!(1e39)]);
    assert_codes::<limits::Entity>("day", "type", &[json!("0000-12-31"), json!("+10000-01-01")]);
    assert_codes::<limits::Entity>("time", "type", &[json!("23:59:60"), json!("24:00:00")]);
    let ends = [
        json!("2026-01-01T23:59:60Z"),
        json!("0001-01-01T00:00:00+01:00"),
    ];
    assert_codes::<limits::Entity>("at", "type", &ends);
    assert_codes::<limits::Entity>("offset", "type", &ends);
    assert_codes::<limits::Entity>("zoned", "type", &ends);
    assert_codes::<limits::Entity>("local", "type", &[json!("2026-01-01T23:59:60")]);
    assert_codes::<limits::Entity>("bytes", "max_length", &[json!([1, 2, 3, 4])]);
    assert_codes::<limits::Entity>("text", "type", &[json!("a\0")]);
    assert_codes::<limits::Entity>("json", "type", &[json!({"a": ["\0"]}), json!({"\0": 1})]);
}

#[test]
fn values_are_cut_to_what_a_column_keeps() {
    let am = edit::<limits::Entity>(json!({
        "amount": "1.2300",
        "open": "1.2300",
        "rate": "0.250",
        "time": "10:20:30.1234567",
        "at": "2026-01-02T03:04:05.1234567+09:00",
        "local": "2026-01-02T03:04:05.1234567",
        "offset": "2026-01-02T03:04:05.1234567Z",
        "zoned": "2026-01-02T03:04:05.1234567Z",
        "json": 5,
    }))
    .unwrap();

    assert_eq!(am.amount.unwrap().to_string(), "1.23");
    assert_eq!(am.open.unwrap().to_string(), "1.2300");
    assert_eq!(am.rate.unwrap().to_string(), "0.25");
    assert_eq!(am.time.unwrap().to_string(), "10:20:30.123456");
    assert_eq!(
        am.at.unwrap().to_rfc3339(),
        "2026-01-01T18:04:05.123456+00:00"
    );
    assert_eq!(am.local.unwrap().to_string(), "2026-01-02 03:04:05.123456");
    assert_eq!(
        am.offset.unwrap().to_rfc3339(),
        "2026-01-02T03:04:05.123456+00:00"
    );
    assert_eq!(
        am.zoned.unwrap().to_utc().to_rfc3339(),
        "2026-01-02T03:04:05.123456+00:00"
    );
    assert_eq!(am.json, Set(json!(5)));
}

fn person() -> people::Model {
    people::Model {
        id: 1,
        first_name: "Aki".to_string(),
        last_name: "Sato".to_string(),
        password_hash: "hash".to_string(),
        pin_code: "1234".to_string(),
        nick_name: None,
        age: 30,
    }
}

#[test]
fn the_names_of_serde_are_the_keys_of_the_json() {
    type People = PlainDome<people::Entity>;
    let registry = plain::<people::Entity>();
    registry.verify();
    let json = common::row_json::<People>(registry, person());
    assert_eq!(
        json,
        json!({"id": 1, "firstName": "Aki", "surname": "Sato"}),
        "neither a skipped column nor a field that is no column"
    );

    let input = json!({"firstName": "Ken", "pinCode": "5678", "nickName": "K"});
    let am = edit::<people::Entity>(input).unwrap();
    assert_eq!(
        am,
        people::ActiveModel {
            id: Set(1),
            first_name: Set("Ken".to_string()),
            pin_code: Set("5678".to_string()),
            nick_name: Set(Some("K".to_string())),
            ..Default::default()
        }
    );

    let input = json!({"first_name": "Ken", "surname": 1, "passwordHash": "x", "age": 5});
    let errors = errors_of(edit::<people::Entity>(input));
    let codes: Vec<(&String, &Value)> = errors
        .as_object()
        .unwrap()
        .iter()
        .map(|(key, list)| (key, &list[0]["code"]))
        .collect();
    assert_eq!(
        codes,
        [
            (&"age".to_string(), &json!("unknown")),
            (&"first_name".to_string(), &json!("unknown")),
            (&"passwordHash".to_string(), &json!("read_only")),
            (&"surname".to_string(), &json!("type")),
        ]
    );

    let errors = errors_of(add::<people::Entity>(plain::<people::Entity>(), json!({})));
    let required: Vec<&String> = errors.as_object().unwrap().keys().collect();
    assert_eq!(
        required,
        ["firstName", "pinCode", "surname"],
        "not `password_hash`, which no input can give"
    );
}

#[test]
fn a_hidden_column_is_hidden_by_its_column() {
    let r = || registry_with::<people::Entity>(|e| e.hidden(people::Column::LastName));
    let json = common::row_json::<PlainDome<people::Entity>>(r(), person());
    assert_eq!(json, json!({"id": 1, "firstName": "Aki"}));

    let input = json!({"surname": "Abe"});
    let refused = common::patch::<PlainDome<people::Entity>>(r(), Some(1), input);
    assert_eq!(
        errors_of(refused),
        json!({"surname": [{"code": "unknown"}]})
    );
}

#[test]
fn a_column_whose_deserialize_refuses_every_sample_needs_an_example() {
    let r = plain::<shops::Entity>();
    assert_eq!(
        panic_message(|| r.verify()),
        "shops.postal_code: no sample passes the Deserialize of this column; give a value that does with DomeConfig::json_example"
    );

    let with_example = |example: &str| {
        registry_with::<shops::Entity>(|e| {
            e.json_example(shops::Column::PostalCode, json!(example))
        })
    };
    let r = with_example("1000001");
    assert_eq!(
        panic_message(|| r.verify()),
        "shops.postal_code: the json_example does not pass the Deserialize of this column: use the form 100-0001"
    );

    let r = || {
        let r = with_example("100-0001");
        r.verify();
        r
    };
    let edit = |input| common::patch::<PlainDome<shops::Entity>>(r(), Some(1), input);
    let am = edit(json!({"name": "North"})).unwrap();
    assert_eq!(am.postal_code, NotSet, "the example is not saved");
    let am = edit(json!({"postal_code": "060-0001"})).unwrap();
    assert_eq!(am.postal_code, Set("060-0001".to_string()));
    assert_eq!(
        errors_of(edit(json!({"postal_code": "0600001"}))),
        json!({"postal_code": [{
            "code": "type",
            "params": {"detail": "use the form 100-0001"},
        }]})
    );
}

#[test]
fn verify_refuses_a_model_whose_json_cakedome_cannot_follow() {
    let r = plain::<renamed_out::Entity>();
    assert_eq!(
        panic_message(|| r.verify()),
        "renamed_out: the Model is serialized with the key title, which is no column; use the same names to serialize and to deserialize"
    );
    let r = plain::<same_key::Entity>();
    assert_eq!(
        panic_message(|| r.verify()),
        "same_key: the columns name and secret_name have the same key name in JSON"
    );
    let r = plain::<join_data::Entity>();
    assert_eq!(
        panic_message(|| r.verify()),
        "join_data: the column name has the key _joinData in JSON, which is reserved for the join row of a many-to-many"
    );
    let r = plain::<flattened::Entity>();
    assert_eq!(
        panic_message(|| r.verify()),
        "flattened: the Model must be deserialized as a struct, without serde(flatten) or a conversion of the whole Model"
    );
    for r in [
        plain::<converted::Entity>(),
        plain::<converted_if_valid::Entity>(),
    ] {
        assert_eq!(
            panic_message(|| r.verify()),
            "periods: the Model must be deserialized as a struct, without serde(flatten) or a conversion of the whole Model"
        );
    }
}

#[test]
fn verify_refuses_a_column_that_serde_and_sea_orm_name_differently() {
    let message = |column: &str, key: &str, json_key: &str| {
        format!(
            "underscored: the Model has the key {key} in JSON for the column {column}, but its ColumnTrait::json_key is {json_key}; write #[serde(rename = \"{key}\")] on the field"
        )
    };
    for (r, column, key, json_key) in [
        (
            plain::<snake_start::Entity>(),
            "version",
            "_version",
            "version",
        ),
        (plain::<snake_end::Entity>(), "kind", "kind_", "kind"),
        (
            plain::<kebab_start::Entity>(),
            "version",
            "-version",
            "version",
        ),
        (
            plain::<upper_snake_start::Entity>(),
            "version",
            "_VERSION",
            "VERSION",
        ),
        (
            plain::<only_written::Entity>(),
            "version",
            "_version",
            "version",
        ),
        (
            plain::<only_read::Entity>(),
            "version",
            "_version",
            "version",
        ),
    ] {
        let expected = message(column, key, json_key);
        assert_eq!(panic_message(|| r.verify()), expected);
    }
}

/// SeaORM takes the alias for the name.
#[test]
fn verify_refuses_a_column_that_is_serialized_with_another_of_its_names() {
    let r = plain::<aliased::Entity>();
    assert_eq!(
        panic_message(|| r.verify()),
        "underscored: the Model is serialized with the key _version, which is no column; use the same names to serialize and to deserialize"
    );
}

#[test]
fn a_name_with_underscores_that_serde_and_sea_orm_agree_on_is_taken() {
    plain::<camel_start::Entity>().verify();
    plain::<skipped::Entity>().verify();
    plain::<logins::Entity>().verify();

    let r = plain::<named::Entity>();
    r.verify();
    let row = named::Model {
        id: 1,
        plain_name: 2,
        _version: 3,
    };
    let json = common::row_json::<PlainDome<named::Entity>>(r, row);
    assert_eq!(json, json!({"id": 1, "plain_name": 2, "_version": 3}));
    let am = edit::<named::Entity>(json!({"_version": 4})).unwrap();
    assert_eq!(am._version, Set(4));
}

#[test]
fn a_document_in_an_array_that_its_type_does_not_read_back_is_refused() {
    let memo = |note: &str| json!({"title": "a", "note": note});

    let errors = errors_of(edit::<boards::Entity>(
        json!({"memos": [memo("b"), memo("")]}),
    ));
    assert_eq!(
        errors,
        json!({"memos": [{"code": "type", "params": {"index": 1}}]})
    );

    // Another form than the one they are saved in does not make them unreadable.
    let am = edit::<boards::Entity>(json!({"memos": [memo("b")], "imported": "a:b"})).unwrap();
    assert_eq!(am.imported, am.memos);
}

#[test]
fn a_default_is_read_like_an_input() {
    let with = |default: Value| {
        registry_with::<orders::Entity>(|e| e.default(orders::Column::Status, default))
    };
    let r = with(json!("draft"));
    r.verify();
    let input = json!({
        "number": "A-1",
        "rank": "Low",
        "address": order_json()["address"],
        "total": 1,
        "weight": 1,
    });
    let am = add::<orders::Entity>(r, input).unwrap();
    assert_eq!(am.status, Set(Status::Draft));

    for (default, reason) in [
        (json!("D"), "This value is not one of the choices"),
        (json!(null), "This field is required"),
    ] {
        let r = with(default);
        assert_eq!(
            panic_message(|| r.verify()),
            format!("orders.status: the default is refused: {reason}")
        );
    }
}

#[test]
fn a_column_that_is_not_deserialized_takes_no_default() {
    let r =
        registry_with::<people::Entity>(|e| e.default(people::Column::PasswordHash, json!("none")));
    assert_eq!(
        panic_message(|| r.verify()),
        "people.password_hash: the Deserialize of the Model skips this column, so it takes no default"
    );
}

#[test]
fn a_virtual_field_is_not_named_like_the_json_of_a_column() {
    const SURNAME: VirtualField<people::Entity, i32> = VirtualField::new("surname");
    let message = panic_message(|| {
        registry_with::<people::Entity>(|e| {
            e.virtual_field(SURNAME, |f| f.value(|_, _| Box::pin(async { Ok(1) })))
        });
    });
    assert_eq!(
        message,
        "people: virtual field name surname is the same as a column name"
    );
}

#[test]
fn without_verify_an_input_of_such_a_model_is_a_usage_error() {
    let ctx = cakedome::Context::new(
        sea_orm::DatabaseConnection::default(),
        std::sync::Arc::new(plain::<shops::Entity>()),
    )
    .with_extension(common::User::system());
    let repo = ctx.repo::<PlainDome<shops::Entity>>();

    let result = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(repo.patch(None, &common::columns(json!({}))));

    match result {
        Err(cakedome::repo::RepoError::Usage(message)) => {
            assert!(
                message.starts_with("shops.postal_code: no sample"),
                "{message}"
            )
        }
        other => panic!("expected Usage: {other:?}"),
    }
}

#[test]
fn the_schema_has_the_names_of_the_json() {
    let ctx = cakedome::Context::new(
        sea_orm::DatabaseConnection::default(),
        std::sync::Arc::new(plain::<people::Entity>()),
    )
    .with_extension(common::User::system());
    let repo = ctx.repo::<PlainDome<people::Entity>>();

    let schema = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(repo.schema())
        .unwrap();

    let fields: Vec<(&str, bool)> = schema
        .fields
        .iter()
        .map(|f| (f.name.as_str(), f.insertable))
        .collect();
    assert_eq!(
        fields,
        [
            ("id", false),
            ("firstName", true),
            ("surname", true),
            ("passwordHash", false),
            ("pinCode", true),
            ("nickName", true),
        ]
    );
    assert_eq!(schema.entity.primary_key, ["id"]);
}

struct Orders;

impl Orders {
    const NEXT: VirtualField<orders::Entity, Option<Status>> = VirtualField::new("next");
    const HALF: VirtualField<orders::Entity, Decimal> = VirtualField::new("half");
}

fn next<'a>(
    _ctx: &'a cakedome::Context,
    row: &'a orders::Model,
) -> VirtualFuture<'a, Option<Status>> {
    Box::pin(async move { Ok((row.status == Status::Draft).then_some(Status::Shipped)) })
}

impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.virtual_field(Self::NEXT, |f| f.value(next))
            .virtual_field(Self::HALF, |f| {
                f.value(|_, row| {
                    Box::pin(async move { Ok((row.total / Decimal::from(2)).normalize()) })
                })
            })
    }
}

#[test]
fn a_virtual_field_has_the_json_of_its_type() {
    let r = || {
        let mut r = Registry::new();
        r.add(Orders);
        r.verify();
        r
    };
    let json = common::row_json::<Orders>(r(), order());
    assert_eq!(
        (&json["next"], &json["half"]),
        (&json!(null), &json!("6.25"))
    );

    let draft = orders::Model {
        status: Status::Draft,
        ..order()
    };
    assert_eq!(common::row_json::<Orders>(r(), draft)["next"], "shipped");
}

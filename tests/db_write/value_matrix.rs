//! Values at the limits of every column type, through `patch`, an insert and an update. `patch`
//! either refuses a value, or the database saves it and reads it back as it was given: what `patch`
//! takes never fails to save, and never changes without an error.
//!
//! A new column type, or a new limit of one, goes in here with the values on both sides of it.

use cakedome::dome::DomeEntity;
use cakedome::repo::{Repo, RepoError};
use sea_orm::prelude::Decimal;
use sea_orm::{
    ActiveModelBehavior, ActiveModelTrait, ConnectionTrait, DatabaseConnection, DbBackend,
    DeriveValueType, EntityTrait, FromJsonQueryResult, IdenStatic, Iterable, PaginatorTrait,
    PrimaryKeyTrait, Set,
};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

use crate::backend::runs_on;
use crate::common::{PlainDome, columns, panic_message, registry};
use crate::support::{create_table, db, goes_on, system_context};

/// An Entity with one column `v` besides the key.
macro_rules! table_of {
    ($name:ident, $type:ty $(, $column_type:literal)?) => {
        mod $name {
            use sea_orm::entity::prelude::*;
            use serde::{Deserialize, Serialize};

            #[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
            #[sea_orm(table_name = "value_cells")]
            pub struct Model {
                #[sea_orm(primary_key)]
                pub id: i64,
                $(#[sea_orm(column_type = $column_type)])?
                pub v: $type,
            }

            #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
            pub enum Relation {}

            impl ActiveModelBehavior for ActiveModel {}
        }
    };
}

table_of!(int8, i8);
table_of!(int16, i16);
table_of!(int32, i32);
table_of!(int64, i64);
table_of!(uint8, u8);
table_of!(uint16, u16);
table_of!(uint32, u32);
table_of!(uint64, u64);
table_of!(float32, f32);
table_of!(float64, f64);
table_of!(decimal, Decimal);
table_of!(decimal_10_2, Decimal, "Decimal(Some((10, 2)))");
table_of!(decimal_5_0, Decimal, "Decimal(Some((5, 0)))");
table_of!(decimal_38_10, Decimal, "Decimal(Some((38, 10)))");
table_of!(decimal_28_28, Decimal, "Decimal(Some((28, 28)))");
table_of!(decimal_2_4, Decimal, "Decimal(Some((2, 4)))");
table_of!(money_10_2, Decimal, "Money(Some((10, 2)))");
table_of!(varchar_5, String, "String(StringLen::N(5))");
table_of!(char_5, String, "Char(Some(5))");
table_of!(text, String, "Text");
table_of!(date, Date);
table_of!(time, Time);
table_of!(datetime, DateTime);
table_of!(datetime_utc, DateTimeUtc);
table_of!(datetime_offset, DateTimeWithTimeZone);
table_of!(timestamp, DateTimeUtc, "Timestamp");
table_of!(uuid, Uuid);
table_of!(json_text, Json);
table_of!(json_binary, Json, "JsonBinary");
table_of!(binary_4, Vec<u8>, "Binary(4)");
table_of!(varbinary_4, Vec<u8>, "VarBinary(StringLen::N(4))");
table_of!(blob, Vec<u8>, "Blob");
table_of!(
    json_array,
    Vec<Json>,
    "Array(RcOrArc::new(ColumnType::JsonBinary))"
);
table_of!(place, super::Place, "Json");
table_of!(places, Vec<super::Place>, "Json");
table_of!(memo, super::Memo, "Json");
table_of!(memos, Vec<super::Memo>, "Json");
table_of!(memos_or_null, Option<Vec<super::Memo>>, "Json");
table_of!(tree, super::Tree, "Json");
table_of!(trees, Vec<super::Tree>, "Json");
table_of!(sku, super::Sku);
table_of!(sku_or_null, Option<super::Sku>);
table_of!(checked_sku, super::CheckedSku);
table_of!(checked_sku_or_null, Option<super::CheckedSku>);

/// JSON holds no `f32` that is infinite, and serde writes one as null.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, FromJsonQueryResult)]
pub struct Place {
    lat: f32,
    #[serde(alias = "lon")]
    lng: f32,
    #[serde(deserialize_with = "zero_is_none")]
    height: Option<f32>,
}

fn zero_is_none<'de, D: Deserializer<'de>>(json: D) -> Result<Option<f32>, D::Error> {
    let height = Option::<f32>::deserialize(json)?;
    Ok(height.filter(|height| *height != 0.0))
}

/// Does not read what it writes for an empty `note`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, FromJsonQueryResult)]
pub struct Memo {
    title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    note: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, FromJsonQueryResult)]
pub struct Tree {
    v: Value,
}

/// A string of the application, which starts with `SKU-`. Only `FromStr` checks that, with which SeaORM
/// reads the column.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, DeriveValueType)]
#[sea_orm(value_type = "String")]
pub struct Sku(String);

/// The same, checked by `Deserialize` too.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, DeriveValueType)]
#[sea_orm(value_type = "String")]
#[serde(try_from = "String", into = "String")]
pub struct CheckedSku(String);

macro_rules! sku {
    ($type:ident) => {
        impl std::fmt::Display for $type {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl std::str::FromStr for $type {
            type Err = NoSku;

            fn from_str(text: &str) -> Result<Self, NoSku> {
                let is_sku = text.starts_with("SKU-");
                is_sku.then(|| Self(text.to_string())).ok_or(NoSku)
            }
        }
    };
}

sku!(Sku);
sku!(CheckedSku);

#[derive(Debug, thiserror::Error)]
#[error("it does not start with SKU-")]
pub struct NoSku;

impl TryFrom<String> for CheckedSku {
    type Error = NoSku;

    fn try_from(text: String) -> Result<Self, NoSku> {
        text.parse()
    }
}

impl From<CheckedSku> for String {
    fn from(sku: CheckedSku) -> Self {
        sku.0
    }
}

struct Cell {
    input: Value,
    /// The JSON read back, or the code of the error of `patch`.
    want: Result<Value, &'static str>,
}

/// Read back as given.
fn kept<T: Into<Value>>(inputs: impl IntoIterator<Item = T>) -> Vec<Cell> {
    let cell = |input: Value| Cell {
        want: Ok(input.clone()),
        input,
    };
    inputs.into_iter().map(|input| cell(input.into())).collect()
}

/// Read back in another form of the same value, or cut as the rustdoc of `patch` says.
fn read_as<const N: usize>(pairs: [(&str, &str); N]) -> Vec<Cell> {
    let cell = |(input, read)| Cell {
        input: json!(input),
        want: Ok(json!(read)),
    };
    pairs.into_iter().map(cell).collect()
}

fn refused<T: Into<Value>>(code: &'static str, inputs: impl IntoIterator<Item = T>) -> Vec<Cell> {
    let cell = |input: T| Cell {
        input: input.into(),
        want: Err(code),
    };
    inputs.into_iter().map(cell).collect()
}

/// A number that `json!` would not write in this form.
fn number(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

/// Checks every cell in a table of `E`, and names all that differ. `mysql` is the type of the column
/// where the one that SeaORM creates on MySQL keeps less. `same` brings the forms in which the
/// databases return one value to one form.
async fn check<E>(entity: E, mysql: Option<&str>, same: fn(&Value) -> Value, cells: Vec<Vec<Cell>>)
where
    E: DomeEntity<PrimaryKey: PrimaryKeyTrait<ValueType = i64>>,
{
    check_with(None, entity, mysql, same, cells).await;
}

/// `example` is a value for a column that takes none of the samples of cakedome.
async fn check_with<E>(
    example: Option<Value>,
    entity: E,
    mysql: Option<&str>,
    same: fn(&Value) -> Value,
    cells: Vec<Vec<Cell>>,
) where
    E: DomeEntity<PrimaryKey: PrimaryKeyTrait<ValueType = i64>>,
{
    let db = db().await;
    match mysql {
        Some(column_type) if db.get_database_backend() == DbBackend::MySql => {
            let sql = format!(
                "CREATE TABLE value_cells (id BIGINT AUTO_INCREMENT PRIMARY KEY, v {column_type} NOT NULL)"
            );
            db.execute_unprepared(&sql).await.unwrap();
        }
        _ => create_table(&db, entity).await,
    }
    let mut r = registry();
    let config = r.add(PlainDome::<E>::new());
    if let Some(example) = example {
        let column = E::Column::iter().find(|column| column.as_str() == "v");
        config.json_example(column.unwrap(), example);
    }
    r.verify();
    let ctx = system_context(&db, r);
    let repo = ctx.repo::<PlainDome<E>>();

    let mut wrong = Vec::new();
    let mut last = None;
    for Cell { input, want } in cells.into_iter().flatten() {
        let want = want.map(|json| same(&json)).map_err(str::to_string);
        let added = save(&repo, None, &input).await;
        let id = added.as_ref().ok().map(|(id, _)| *id);
        let mut got = vec![("insert", added)];
        // Over the value of the cell before.
        if let Some(last) = last {
            got.push(("update", save(&repo, Some(last), &input).await));
        }
        for (operation, got) in got {
            let got = got.map(|(_, json)| same(&json));
            if got != want {
                wrong.push(format!(
                    "{operation} {}: {}, not {}",
                    short(&input),
                    short(&got),
                    short(&want)
                ));
            }
        }
        last = id.or(last);
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// Saves `input` and reads the row again. `Err` is the code of the error of `patch`, or the text of
/// any other error.
async fn save<E>(
    repo: &Repo<'_, PlainDome<E>>,
    id: Option<i64>,
    input: &Value,
) -> Result<(i64, Value), String>
where
    E: DomeEntity<PrimaryKey: PrimaryKeyTrait<ValueType = i64>>,
{
    let am = match repo.patch(id, &columns(json!({"v": input}))).await {
        Err(RepoError::Validation(errors)) => return Err(errors.0["v"][0].code.to_string()),
        am => am.map_err(|e| e.to_string())?,
    };
    let saved = match id {
        Some(id) => repo.update(id, am).await,
        None => repo.insert(am).await,
    };
    let saved = saved.map_err(|e| format!("not saved: {e}"))?;
    let saved = repo.to_json_one(&saved.into()).await.unwrap();
    let id = saved["id"].as_i64().unwrap();
    let read = repo.get(id).await.map_err(|e| format!("not read: {e}"))?;
    let read = repo.to_json_one(&read.into()).await.unwrap();
    assert_eq!(saved, read, "the save returns the row as it is read");
    Ok((id, read["v"].clone()))
}

fn short(value: &impl std::fmt::Debug) -> String {
    let text = format!("{value:?}");
    match text.char_indices().nth(200) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

fn as_it_is(json: &Value) -> Value {
    json.clone()
}

/// Without the zeros at the end, which the databases add or leave out.
fn as_decimal(json: &Value) -> Value {
    let text = json
        .as_str()
        .map_or_else(|| json.to_string(), str::to_string);
    match Decimal::from_str_exact(&text) {
        Ok(number) => json!(number.normalize().to_string()),
        Err(_) => json.clone(),
    }
}

fn as_f64(json: &Value) -> Value {
    json!(json.as_f64())
}

/// The nearest `f32`, which is what the column holds.
fn as_f32(json: &Value) -> Value {
    json!(json.as_f64().map(|number| number as f32))
}

/// A `CHAR(n)` is padded with spaces on PostgreSQL, and loses them on MySQL.
fn without_end_spaces(json: &Value) -> Value {
    json!(json.as_str().map(|text| text.trim_end_matches(' ')))
}

/// A `BINARY(n)` is padded with zeros on MySQL.
fn without_end_zeros(json: &Value) -> Value {
    let mut bytes = json.as_array().unwrap().clone();
    while bytes.last() == Some(&json!(0)) {
        bytes.pop();
    }
    json!(bytes)
}

fn on_mysql() -> bool {
    runs_on(&[DbBackend::MySql])
}

#[tokio::test]
async fn integers() {
    macro_rules! check_integer {
        ($entity:expr, $type:ty) => {
            let below = i128::from(<$type>::MIN) - 1;
            let above = i128::from(<$type>::MAX) + 1;
            let outside = [below, above].map(|n| number(&n.to_string()));
            check(
                $entity,
                None,
                as_it_is,
                vec![
                    kept([json!(<$type>::MIN), json!(<$type>::MAX), json!(0), json!(1)]),
                    refused("type", outside),
                    refused("type", [json!(1.0), json!(1.5), json!(1e300)]),
                    refused("type", [json!("1"), json!(true), json!([1])]),
                    refused("required", [json!(null)]),
                ],
            )
            .await;
        };
    }
    check_integer!(int16::Entity, i16);
    check_integer!(int32::Entity, i32);
    check_integer!(int64::Entity, i64);
    // PostgreSQL has no integer of one byte.
    if runs_on(&[DbBackend::Sqlite, DbBackend::MySql]) {
        check_integer!(int8::Entity, i8);
        check_integer!(uint8::Entity, u8);
        check_integer!(uint16::Entity, u16);
        check_integer!(uint32::Entity, u32);
    }
    if on_mysql() {
        check_integer!(uint64::Entity, u64);
    }
}

#[tokio::test]
async fn floats() {
    let common = || {
        kept(
            [
                "0",
                "-0.0",
                "0.1",
                "-1.5",
                "16777217",
                "1e-45",
                "3.4028234663852886e38",
            ]
            .map(number),
        )
    };
    let large = || ["3.4028236e38", "-3.5e38", "1.7976931348623157e308"].map(number);
    check(
        float32::Entity,
        None,
        as_f32,
        vec![
            common(),
            refused("type", large()),
            refused("type", [json!("1"), json!(true)]),
        ],
    )
    .await;
    check(
        float64::Entity,
        None,
        as_f64,
        vec![
            common(),
            kept(large()),
            kept(["5e-324", "2.2250738585072014e-308", "9007199254740993"].map(number)),
            refused("type", [json!("1"), json!(true)]),
        ],
    )
    .await;
}

/// Decimals that no column takes: not a number, or with more digits than `Decimal` holds.
fn no_decimals() -> Vec<Cell> {
    let mut cells = refused("type", ["", " 1", "1 ", "NaN", "0x10", "１"]);
    cells.extend(refused(
        "type",
        [
            "79228162514264337593543950336",
            "1.00000000000000000000000000001",
            "100.0000000000000000000000000001",
            "0.00000000000000000000000000001",
            "0.1e-28",
            "0.001e-26",
            "-0.1E-28",
            "1.5e-28",
            "1.0000000000000000000000000001e-1",
            "1e-29",
        ],
    ));
    cells.extend(refused("type", [number("1e300"), json!(true)]));
    cells
}

#[tokio::test]
async fn decimals() {
    let cells_10_2 = || {
        vec![
            kept(["0", "0.01", "-0.01", "99999999.99", "-99999999.99", "0.00"]),
            kept(["0.1", "99999999.99", "12345678.9", "1"].map(number)),
            read_as([
                ("-0", "0"),
                ("+1", "1"),
                (".5", "0.5"),
                ("5.", "5"),
                ("1e3", "1000"),
                ("1E+3", "1000"),
                ("1e7", "10000000"),
                ("1e-2", "0.01"),
                ("12.3e-1", "1.23"),
                ("0.10e-1", "0.01"),
                ("0.0e-28", "0"),
                ("1.00000000000000000000000000000", "1"),
            ]),
            refused("max_digits", ["100000000", "-100000000", "1e8", "1e28"]),
            refused(
                "decimal_places",
                ["0.001", "0.005", "99999999.995", "1e-3", "1e-28"],
            ),
            refused(
                "decimal_places",
                ["1.005", "0.30000000000000004"].map(number),
            ),
            no_decimals(),
        ]
    };
    check(decimal_10_2::Entity, None, as_decimal, cells_10_2()).await;
    // SeaORM does not read the `money` of PostgreSQL as a `Decimal`.
    if runs_on(&[DbBackend::Sqlite, DbBackend::MySql]) {
        check(money_10_2::Entity, None, as_decimal, cells_10_2()).await;
    }
    check(
        decimal_5_0::Entity,
        None,
        as_decimal,
        vec![
            kept(["99999", "-99999", "0"]),
            refused("max_digits", ["100000", "-100000"]),
            refused("decimal_places", ["0.5", "99999.4"]),
            no_decimals(),
        ],
    )
    .await;
    // SQLite keeps about 15 digits.
    if !runs_on(&[DbBackend::Postgres, DbBackend::MySql]) {
        return;
    }
    check(
        decimal_38_10::Entity,
        None,
        as_decimal,
        vec![
            kept([
                "9999999999999999999999999999",
                "999999999999999999.9999999999",
                "0.0000000001",
            ]),
            refused("max_digits", ["10000000000000000000000000000"]),
            refused("decimal_places", ["0.00000000001"]),
            no_decimals(),
        ],
    )
    .await;
    check(
        decimal_28_28::Entity,
        None,
        as_decimal,
        vec![
            kept([
                "0.9999999999999999999999999999",
                "-0.0000000000000000000000000001",
            ]),
            read_as([("1e-28", "0.0000000000000000000000000001")]),
            refused("max_digits", ["1", "-1"]),
            no_decimals(),
        ],
    )
    .await;
}

/// A `NUMERIC(2, 4)` holds two digits after two zeros. Only PostgreSQL has such columns.
#[tokio::test]
async fn a_decimal_with_a_larger_scale_than_precision() {
    if !runs_on(&[DbBackend::Postgres]) {
        return;
    }
    check(
        decimal_2_4::Entity,
        None,
        as_decimal,
        vec![
            kept(["0", "0.0001", "0.0099", "-0.0099"]),
            refused("type", ["0.01", "0.0100", "-0.01", "0.5", "1e-2"]),
            refused("decimal_places", ["0.00001"]),
            refused("max_digits", ["1"]),
            no_decimals(),
        ],
    )
    .await;
}

#[tokio::test]
async fn texts() {
    let short = || {
        vec![
            kept([
                "",
                "abcde",
                "日本語文字",
                "😀😀😀😀😀",
                "\\'\"%",
                "\n\t\r",
                "\u{1}\u{ffff}",
            ]),
            refused("type", ["\0", "a\0b"]),
            refused("type", [json!(1), json!(["a"])]),
        ]
    };
    let too_long = || refused("max_length", ["abcdef", "abcde ", "😀😀😀😀😀😀"]);
    let mut cells = short();
    cells.extend([kept([" ", "ab  "]), too_long()]);
    check(varchar_5::Entity, None, as_it_is, cells).await;
    let mut cells = short();
    cells.push(too_long());
    check(char_5::Entity, None, without_end_spaces, cells).await;

    let long = ["a".repeat(65_536), "日".repeat(21_846)];
    let mut cells = short();
    cells.push(kept(["a".repeat(65_535), "日".repeat(21_845)]));
    cells.push(if on_mysql() {
        refused("max_length", long)
    } else {
        kept(long)
    });
    check(text::Entity, None, as_it_is, cells).await;
}

#[tokio::test]
async fn dates_and_times() {
    check(
        date::Entity,
        None,
        as_it_is,
        vec![
            kept(["0001-01-01", "9999-12-31", "1582-10-10", "2024-02-29"]),
            read_as([("2026-1-2", "2026-01-02"), ("+2026-01-02", "2026-01-02")]),
            refused(
                "type",
                ["0000-12-31", "-0001-01-01", "10000-01-01", "+10000-01-01"],
            ),
            refused("type", ["2023-02-29", "2026-10-17T00:00:00", ""]),
        ],
    )
    .await;
    check(
        time::Entity,
        Some("TIME(6)"),
        as_it_is,
        vec![
            kept(["00:00:00", "23:59:59", "23:59:59.999999"]),
            read_as([
                ("00:00", "00:00:00"),
                ("23:59:59.5", "23:59:59.500"),
                ("23:59:59.9999999", "23:59:59.999999"),
            ]),
            refused(
                "type",
                ["24:00:00", "23:59:60", "23:59:60.5", "-01:00:00", ""],
            ),
        ],
    )
    .await;
}

#[tokio::test]
async fn datetimes() {
    check(
        datetime::Entity,
        Some("DATETIME(6)"),
        as_it_is,
        vec![
            kept(["0001-01-01T00:00:00", "9999-12-31T23:59:59.999999"]),
            // Skipped by the clocks of some places in spring.
            kept(["2024-03-31T02:30:00"]),
            read_as([("9999-12-31T23:59:59.9999999", "9999-12-31T23:59:59.999999")]),
            refused("type", ["0000-12-31T23:59:59", "-0005-01-01T00:00:00"]),
            refused("type", ["2026-10-17T23:59:60", "2026-10-17T01:02:03Z", ""]),
        ],
    )
    .await;
    let with_an_offset = || {
        vec![
            kept(["0001-01-01T00:00:00Z", "9999-12-31T23:59:59.999999Z"]),
            read_as([
                ("0001-01-01T09:00:00+09:00", "0001-01-01T00:00:00Z"),
                ("0000-12-31T23:00:00-02:00", "0001-01-01T01:00:00Z"),
                ("+10000-01-01T00:00:00+14:00", "9999-12-31T10:00:00Z"),
                (
                    "9999-12-31T23:59:59.9999999Z",
                    "9999-12-31T23:59:59.999999Z",
                ),
            ]),
            refused(
                "type",
                ["0001-01-01T00:00:00+09:00", "9999-12-31T23:59:59-09:00"],
            ),
            refused("type", ["2026-10-17T23:59:60Z", "2026-10-17T01:02:03", ""]),
        ]
    };
    let datetime = Some("DATETIME(6)");
    check(datetime_utc::Entity, datetime, as_it_is, with_an_offset()).await;
    check(
        datetime_offset::Entity,
        datetime,
        as_it_is,
        with_an_offset(),
    )
    .await;
}

/// The type of MySQL that ends in 2038. One without a fraction rounds.
#[tokio::test]
async fn timestamps_of_mysql() {
    if !on_mysql() {
        return;
    }
    let outside = || {
        refused(
            "type",
            [
                "1970-01-01T00:00:00Z",
                "2038-01-19T03:14:08Z",
                "2038-01-19T03:14:07.5Z",
            ],
        )
    };
    let inside = || kept(["1970-01-01T00:00:01Z", "2038-01-19T03:14:07Z"]);
    let rounded = read_as([("2038-01-19T03:14:07.499999Z", "2038-01-19T03:14:07Z")]);
    let cells = vec![inside(), rounded, outside()];
    check(timestamp::Entity, Some("TIMESTAMP"), as_it_is, cells).await;
    let exact = kept(["2038-01-19T03:14:07.499999Z"]);
    let cells = vec![inside(), exact, outside()];
    check(timestamp::Entity, Some("TIMESTAMP(6)"), as_it_is, cells).await;
}

#[tokio::test]
async fn uuids() {
    let five = "00000000-0000-0000-0000-000000000005";
    check(
        uuid::Entity,
        None,
        as_it_is,
        vec![
            kept([
                "00000000-0000-0000-0000-000000000000",
                "ffffffff-ffff-ffff-ffff-ffffffffffff",
            ]),
            read_as([
                ("00000000000000000000000000000005", five),
                ("{00000000-0000-0000-0000-000000000005}", five),
                ("urn:uuid:00000000-0000-0000-0000-000000000005", five),
            ]),
            refused("type", ["", "5"]),
        ],
    )
    .await;
}

/// `depth` arrays in one another.
fn nested(depth: usize) -> Value {
    (0..depth).fold(json!(1), |inner, _| json!([inner]))
}

/// The same with objects.
fn nested_objects(depth: usize) -> Value {
    (0..depth).fold(json!(1), |inner, _| json!({"a": inner}))
}

#[tokio::test]
async fn documents() {
    let mysql = on_mysql();
    let cells = || {
        let key = |bytes: usize| json!([{"k".repeat(bytes): 1}]);
        vec![
            kept([
                json!({}),
                json!([]),
                json!(""),
                json!("日本😀"),
                json!(true),
            ]),
            kept([json!({"b": 1, "a": null}), json!({"": 1})]),
            kept([json!(u64::MAX), json!(i64::MIN), json!(0.1), json!(1e300)]),
            kept([json!(f64::MAX), json!(f64::MIN_POSITIVE)]),
            // MySQL can change the last digit.
            if mysql {
                vec![]
            } else {
                kept([json!(9335.0 / 7.0)])
            },
            kept([nested(100), nested_objects(100), key(65_535)]),
            refused("type", [nested(101), nested_objects(101), nested(200)]),
            refused("type", [json!("\0"), json!(["\0"]), json!({"a\0": 1})]),
            refused("required", [json!(null)]),
        ]
    };
    check(json_text::Entity, None, as_it_is, cells()).await;
    check(json_binary::Entity, None, as_it_is, cells()).await;
}

/// serde_json reads an object as something else if its first key is one of its own. PostgreSQL and MySQL
/// put shorter keys first, so a document read well before the save, and the row not any more after it.
#[tokio::test]
async fn documents_with_a_key_of_serde_json() {
    let mut documents = Vec::new();
    for private in [
        "$serde_json::private::RawValue",
        "$serde_json::private::Number",
    ] {
        for before in ["#", "# a note about the delivery of this order"] {
            let document = json!({before: 1, private: "x"});
            documents.push(json!([1, document]));
            documents.push(json!({"a": {"b": document}}));
            documents.push(document);
        }
        documents.push(json!({private: "x"}));
    }
    let like_one = [
        json!({"# a note about the delivery of this order": 1, "$serde_json::private::Raw": "x"}),
        json!({"a": "$serde_json::private::RawValue"}),
    ];

    let cells = || vec![kept(like_one.clone()), refused("type", documents.clone())];
    check(json_text::Entity, None, as_it_is, cells()).await;
    check(json_binary::Entity, None, as_it_is, cells()).await;

    let inside = |documents: &[Value]| -> Vec<Value> {
        documents.iter().map(|inner| json!({"v": inner})).collect()
    };
    let cells = vec![kept(inside(&like_one)), refused("type", inside(&documents))];
    check(tree::Entity, None, as_it_is, cells).await;

    if runs_on(&[DbBackend::Postgres]) {
        let second = |documents: &[Value]| -> Vec<Value> {
            documents.iter().map(|inner| json!([1, inner])).collect()
        };
        let cells = vec![kept(second(&like_one)), refused("type", second(&documents))];
        check(json_array::Entity, None, as_it_is, cells).await;
    }
}

/// `patch` leaves the length of a key to the database. Only MySQL has a limit, and refuses the row.
#[tokio::test]
async fn a_key_that_mysql_does_not_take() {
    let db = db().await;
    create_table(&db, json_binary::Entity).await;
    let mut r = registry();
    r.add(PlainDome::<json_binary::Entity>::new());
    r.verify();
    let ctx = system_context(&db, r);
    let repo = ctx.repo::<PlainDome<json_binary::Entity>>();

    let document = json!({"k".repeat(65_536): 1});
    let am = repo.patch(None, &columns(json!({"v": document}))).await;
    let saved = repo.insert(am.unwrap()).await;

    let rows = json_binary::Entity::find().all(&*db).await.unwrap();
    if on_mysql() {
        assert!(matches!(saved, Err(RepoError::Db(_))), "{:?}", saved.err());
        assert_eq!(rows.len(), 0);
    } else {
        assert_eq!(saved.unwrap().v, document);
        assert_eq!(rows.len(), 1);
    }
}

/// The array around the elements is a level of the document, unless it is one of the database.
#[tokio::test]
async fn the_depth_of_a_document_is_that_of_the_whole() {
    let tree = |inner: usize| json!({"v": nested(inner)});
    let cells = vec![kept([tree(99)]), refused("type", [tree(100)])];
    check(tree::Entity, None, as_it_is, cells).await;

    let cells = vec![
        kept([json!([]), json!([tree(1), tree(98)])]),
        refused("type", [json!([tree(99)]), json!([tree(1), tree(100)])]),
    ];
    check(trees::Entity, None, as_it_is, cells).await;

    if runs_on(&[DbBackend::Postgres]) {
        let cells = vec![
            kept([json!([]), json!([nested(1), nested_objects(100)])]),
            refused("type", [json!([nested(1), nested(101)])]),
        ];
        check(json_array::Entity, None, as_it_is, cells).await;
    }
}

/// The type of a document must read what it writes, on its own and in an array.
#[tokio::test]
async fn documents_that_their_type_does_not_read_back() {
    let good = json!({"title": "a", "note": "b"});
    let bad = json!({"title": "a", "note": ""});
    let lost = json!({"lat": 1, "lon": 1e39, "height": 1});
    let place = json!({"lat": 1.5, "lng": -2.5, "height": null});

    let cells = vec![kept([good.clone()]), refused("type", [bad.clone()])];
    check(memo::Entity, None, as_it_is, cells).await;

    let arrays = || {
        vec![
            kept([json!([]), json!([good, good])]),
            refused("type", [json!([bad]), json!([good, bad])]),
        ]
    };
    check(memos::Entity, None, as_it_is, arrays()).await;
    check(memos_or_null::Entity, None, as_it_is, arrays()).await;

    let cells = vec![
        kept([json!([place])]),
        refused("type", [json!([place, lost])]),
    ];
    check(places::Entity, None, as_it_is, cells).await;
}

/// The type of a string must read what it writes, also where only one of the two ways to read it checks
/// the text.
#[tokio::test]
async fn texts_that_their_type_does_not_read_back() {
    let cells = || {
        vec![
            kept(["SKU-1", "SKU-"]),
            refused("type", ["abc", "", "sku-1", " SKU-1"]),
            refused("type", [json!(1), json!(["SKU-1"])]),
        ]
    };
    let with_null = || {
        let mut cells = cells();
        cells.push(kept([json!(null), json!("SKU-2")]));
        cells
    };
    let without_null = || {
        let mut cells = cells();
        cells.push(refused("required", [json!(null)]));
        cells
    };
    check(sku::Entity, None, as_it_is, without_null()).await;
    check(sku_or_null::Entity, None, as_it_is, with_null()).await;
    check(checked_sku_or_null::Entity, None, as_it_is, with_null()).await;
    let example = Some(json!("SKU-0"));
    check_with(example, checked_sku::Entity, None, as_it_is, without_null()).await;
}

/// A default goes the way of the input.
#[tokio::test]
async fn a_default_that_its_type_does_not_read_back_is_refused() {
    let db = db().await;
    create_table(&db, sku_or_null::Entity).await;
    let with_default = |default: &str| {
        let mut r = registry();
        r.add(PlainDome::<sku_or_null::Entity>::new())
            .default(sku_or_null::Column::V, json!(default));
        r
    };
    let good = with_default("SKU-1");
    good.verify();
    let repo = system_context(&db, good);
    let repo = repo.repo::<PlainDome<sku_or_null::Entity>>();
    let row = repo.insert(Default::default()).await.unwrap();
    assert_eq!(row.v, Some(Sku("SKU-1".to_string())));

    let message = panic_message(|| with_default("abc").verify());
    assert!(
        message.starts_with("value_cells.v: the default is refused"),
        "{message}"
    );
    // Without `verify`, the insert tells it.
    let ctx = system_context(&db, with_default("abc"));
    let repo = ctx.repo::<PlainDome<sku_or_null::Entity>>();
    let refused = repo.insert(Default::default()).await;
    match refused {
        Err(RepoError::Validation(errors)) => assert_eq!(errors.0["v"][0].code, "type"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn documents_with_a_type_of_their_own() {
    let cells = vec![
        kept([
            json!({"lat": 1.5, "lng": -2.5, "height": 0.25}),
            json!({"lat": 0.0, "lng": 1e30f32, "height": null}),
        ]),
        vec![Cell {
            input: json!({"lat": 1.5, "lng": 1.5, "height": 0}),
            want: Ok(json!({"lat": 1.5, "lng": 1.5, "height": null})),
        }],
        refused(
            "type",
            [
                json!({"lat": 1e39, "lng": 1, "height": 1}),
                json!({"lat": 1, "lng": -1e39, "height": 1}),
                json!({"lat": 1, "lon": 1e39, "height": 1}),
                json!({"lat": 1, "lng": 1, "height": 1e39}),
                json!({"lat": "1", "lng": 1, "height": 1}),
            ],
        ),
    ];
    check(place::Entity, None, as_it_is, cells).await;
}

#[tokio::test]
async fn a_document_that_code_cannot_save_is_an_error() {
    let db = db().await;
    create_table(&db, place::Entity).await;
    let mut r = registry();
    r.add(PlainDome::<place::Entity>::new());
    let ctx = system_context(&db, r);
    let repo = ctx.repo::<PlainDome<place::Entity>>();
    let of = |lat| place::ActiveModel {
        v: Set(Place {
            lat,
            lng: 1.0,
            height: None,
        }),
        ..Default::default()
    };
    let row = repo.insert(of(1.0)).await.unwrap();

    for lat in [f32::NAN, f32::INFINITY] {
        let refused = repo.insert(of(lat)).await;
        assert!(matches!(refused, Err(RepoError::Db(_))), "{refused:?}");
        let refused = repo.update(row.id, of(lat)).await;
        assert!(matches!(refused, Err(RepoError::Db(_))), "{refused:?}");
    }
    assert_eq!(repo.get(row.id).await.unwrap(), row);
}

#[tokio::test]
async fn bytes() {
    let short = || {
        vec![
            kept([
                json!([]),
                json!([0, 255, 1, 7]),
                json!([255, 255, 255, 255]),
            ]),
            refused("max_length", [json!([1, 2, 3, 4, 5]), json!(vec![0; 5])]),
            refused("type", [json!([256]), json!([-1]), json!("abc")]),
        ]
    };
    check(binary_4::Entity, None, without_end_zeros, short()).await;
    check(varbinary_4::Entity, None, as_it_is, short()).await;
    let long = [json!(vec![7; 65_536])];
    let cells = vec![
        kept([json!([]), json!([0]), json!(vec![7; 65_535])]),
        if on_mysql() {
            refused("max_length", long)
        } else {
            kept(long)
        },
    ];
    check(blob::Entity, None, as_it_is, cells).await;
}

mod parsed {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Deserializer, Serialize};

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "parsed_numbers")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[serde(deserialize_with = "parse")]
        pub single: f32,
        #[serde(deserialize_with = "parse")]
        pub double: f64,
    }

    fn parse<'de, D, T>(json: D) -> Result<T, D::Error>
    where
        D: Deserializer<'de>,
        T: std::str::FromStr<Err: std::fmt::Display>,
    {
        let text = String::deserialize(json)?;
        text.parse().map_err(serde::de::Error::custom)
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// A `Deserialize` of the application can make numbers that JSON does not hold and that not every
/// database stores.
#[tokio::test]
async fn numbers_that_are_not_finite() {
    let db = db().await;
    create_table(&db, parsed::Entity).await;
    let mut r = registry();
    r.add(PlainDome::<parsed::Entity>::new());
    r.verify();
    let ctx = system_context(&db, r);
    let repo = ctx.repo::<PlainDome<parsed::Entity>>();
    let finite = columns(json!({"single": "1.5", "double": "-1e300"}));
    let am = repo.patch(None, &finite).await.unwrap();
    let row = repo.insert(am).await.unwrap();
    assert_eq!((row.single, row.double), (1.5, -1e300));
    for text in ["NaN", "inf", "-inf", "1e999", "-1e999"] {
        for id in [None, Some(row.id)] {
            let input = columns(json!({"single": text, "double": text}));
            let errors = match repo.patch(id, &input).await {
                Err(RepoError::Validation(errors)) => errors,
                other => panic!("{text}: {other:?}"),
            };
            for column in ["single", "double"] {
                assert_eq!(errors.0[column][0].code, "type", "{column} {text}");
            }
        }
    }
}

/// JSON of every shape, with the strings that some of the types read.
fn shapes() -> Vec<Value> {
    let numbers = ["0", "1", "-1", "1.0", "1.5", "1e300", "-1e300"].map(number);
    let large = ["-9223372036854775808", "18446744073709551616"].map(number);
    let strings = [
        "",
        " ",
        "a",
        "1",
        "true",
        "null",
        "[]",
        "{}",
        "\0",
        "2026-01-02",
        "03:04:05",
        "2026-01-02T03:04:05",
        "2026-01-02T03:04:05Z",
        "00000000-0000-0000-0000-000000000005",
        "SKU-1",
    ];
    let taken_by_some = [
        json!(null),
        json!([]),
        json!([1]),
        json!([{"title": "a", "note": "b"}]),
        json!({"title": "a", "note": "b"}),
        json!({"lat": 1, "lng": 1, "height": 1}),
        json!({"v": 1}),
    ];
    let strings = strings.map(Value::from);
    [numbers.as_slice(), &large, &strings, &taken_by_some]
        .concat()
        .into_iter()
        .chain(shapes_of_documents())
        .collect()
}

/// Only a json column takes these.
fn shapes_of_documents() -> [Value; 9] {
    [
        json!(true),
        json!(false),
        json!([null]),
        json!([1.5]),
        json!(["a"]),
        json!([[]]),
        json!([{}]),
        json!({}),
        json!({"a": null}),
    ]
}

/// Whatever is sent is refused by `patch`, or saved and read back: it neither panics nor reaches the
/// database to be refused there.
#[tokio::test]
async fn json_of_any_shape_is_refused_or_saved() {
    async fn check_shapes<E>(entity: E, name: &str, is_document: bool, wrong: &mut Vec<String>)
    where
        E: DomeEntity<PrimaryKey: PrimaryKeyTrait<ValueType = i64>>,
    {
        let db = db().await;
        create_table(&db, entity).await;
        let mut r = registry();
        r.add(PlainDome::<E>::new());
        r.verify();
        let ctx = system_context(&db, r);
        let repo = ctx.repo::<PlainDome<E>>();
        let documents = shapes_of_documents();
        let mut row = None;
        for input in shapes() {
            let added = save(&repo, None, &input).await;
            row = row.or(added.as_ref().ok().map(|(id, _)| *id));
            let mut got = vec![("insert", added)];
            if let Some(id) = row {
                got.push(("update", save(&repo, Some(id), &input).await));
            }
            for (operation, got) in got {
                let is_right = match &got {
                    Ok(_) => is_document || !documents.contains(&input),
                    Err(code) => [
                        "type",
                        "required",
                        "max_length",
                        "max_digits",
                        "decimal_places",
                    ]
                    .contains(&code.as_str()),
                };
                if !is_right {
                    wrong.push(format!("{name}, {operation} {input}: {}", short(&got)));
                }
            }
        }
        if row.is_none() {
            wrong.push(format!("{name} takes none of them"));
        }
    }
    let mut wrong = Vec::new();
    macro_rules! check_each {
        ($is_document:literal: $($table:ident),+ $(,)?) => {
            $(check_shapes($table::Entity, stringify!($table), $is_document, &mut wrong).await;)+
        };
    }

    check_each!(false: int16, int32, int64, float32, float64, decimal_10_2, decimal_5_0);
    check_each!(false: varchar_5, char_5, text, sku, sku_or_null);
    check_each!(false: date, time, datetime, datetime_utc, datetime_offset, uuid);
    check_each!(false: binary_4, varbinary_4, blob);
    check_each!(true: json_text, json_binary, place, places, memo, memos, memos_or_null);
    if runs_on(&[DbBackend::Postgres]) {
        check_each!(true: json_array);
    } else {
        check_each!(false: int8, uint8, uint16, uint32, money_10_2);
    }
    if on_mysql() {
        check_each!(false: uint64);
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// `patch` takes `rounded`, and what the database makes of it cannot be read.
async fn check_not_read_back<E>(db: &DatabaseConnection, saved: Value, rounded: Value)
where
    E: DomeEntity<PrimaryKey: PrimaryKeyTrait<ValueType = i64>, ActiveModel: ActiveModelBehavior>,
{
    let mut r = registry();
    r.add(PlainDome::<E>::new());
    let ctx = system_context(db, r);
    let repo = ctx.repo::<PlainDome<E>>();
    let (id, _) = save(&repo, None, &saved).await.unwrap();
    let count = async || E::find().count(db).await.unwrap();

    for id in [None, Some(id)] {
        let tx = ctx.begin().await.unwrap();
        let error = save(&tx.repo::<PlainDome<E>>(), id, &rounded).await;
        assert!(error.unwrap_err().starts_with("not saved"), "{id:?}");
        assert!(!goes_on(&tx).await, "{id:?}");
        assert!(tx.commit().await.is_err(), "{id:?}");
        assert_eq!(count().await, 1, "{id:?}");
        assert!(repo.find().all().await.is_ok(), "{id:?}");
    }

    // Without a transaction it stays.
    let error = save(&repo, None, &rounded).await;
    assert!(error.unwrap_err().starts_with("not saved"));
    assert_eq!(count().await, 2);
    assert!(repo.get(id).await.is_ok());
    let error = save(&repo, Some(id), &rounded).await;
    assert!(error.unwrap_err().starts_with("not saved"));
    let read = repo.get(id).await;
    assert!(matches!(read, Err(RepoError::Db(_))), "{read:?}");

    // SeaORM on the connection of the transaction: only the error that it returns tells.
    let (id, _) = save(&repo, None, &saved).await.unwrap();
    let before = count().await;
    for with_finish in [true, false] {
        for id in [None, Some(id)] {
            let case = format!("{id:?}, finish: {with_finish}");
            let tx = ctx.begin().await.unwrap();
            let in_tx = tx.repo::<PlainDome<E>>();
            save(&in_tx, None, &saved).await.unwrap();
            let am = in_tx.patch(id, &columns(json!({"v": rounded}))).await;
            let written = match id {
                None => am.unwrap().insert(&tx.conn()).await,
                Some(_) => am.unwrap().update(&tx.conn()).await,
            };
            assert!(written.is_err(), "{case}");
            assert!(goes_on(&tx).await, "{case}");
            let ended = if with_finish {
                tx.finish(written.map(drop)).await
            } else {
                tx.commit().await
            };
            assert_eq!(ended.is_err(), with_finish, "{case}");
            if with_finish {
                assert_eq!(count().await, before, "{case}");
                if let Some(id) = id {
                    assert!(repo.get(id).await.is_ok(), "{case}");
                }
            }
        }
    }
    assert_eq!(count().await, before + 3);
    let read = repo.get(id).await;
    assert!(matches!(read, Err(RepoError::Db(_))), "{read:?}");
}

/// The write succeeds, and only reading the row back fails. Such a row makes every list that has it
/// fail, so a transaction does not keep it.
#[tokio::test]
async fn a_row_that_cannot_be_read_back_is_not_committed() {
    let db = db().await;
    let key = match db.get_database_backend() {
        DbBackend::Postgres => "BIGSERIAL PRIMARY KEY",
        DbBackend::MySql => "BIGINT AUTO_INCREMENT PRIMARY KEY",
        _ => {
            create_table(&db, decimal::Entity).await;
            let rounded = json!("79228162514264337593543950335");
            return check_not_read_back::<decimal::Entity>(&db, json!("1.5"), rounded).await;
        }
    };
    let sql = format!("CREATE TABLE value_cells (id {key}, v TIME(0) NOT NULL)");
    db.execute_unprepared(&sql).await.unwrap();
    check_not_read_back::<time::Entity>(&db, json!("23:59:59"), json!("23:59:59.9")).await;
}

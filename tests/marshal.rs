//! FieldMeta, registration settings, JSON conversion, first-stage validation and Schema. No DB.

mod common;

use crate::common::Conventions;
use crate::common::PlainDome;
use cakedome::Context;
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::FieldErrors;
use cakedome::meta::FieldMeta;
use cakedome::policy::ColumnAccess;
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use chrono::{NaiveDate, TimeZone, Utc};
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::ColumnType;
use sea_orm::prelude::Decimal;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::StringLen;
use serde_json::{Value, json};

mod samples {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "samples")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(10))")]
        pub name: String,
        #[sea_orm(column_type = "String(StringLen::N(255))", nullable)]
        pub email: Option<String>,
        #[sea_orm(column_type = "Text", nullable)]
        pub note: Option<String>,
        pub credit_limit: Option<i32>,
        pub points: i64,
        pub active: bool,
        pub started_on: Option<Date>,
        pub happened_at: Option<DateTimeUtc>,
        #[sea_orm(column_type = "String(StringLen::N(100))", nullable)]
        pub secret: Option<String>,
        pub created: DateTimeUtc,
        pub modified: DateTimeUtc,
        pub is_active: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod memos {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "memos")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "custom(\"TINYTEXT\")")]
        pub short: String,
        #[sea_orm(column_type = "custom(\"longtext\")")]
        pub long: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod unsized_strings {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "unsized_strings")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub name: String,
        #[sea_orm(column_type = "String(StringLen::Max)")]
        pub longest: String,
        #[sea_orm(column_type = "Char(None)")]
        pub letter: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod small_numbers {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "small_numbers")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub tiny: i8,
        pub small: Option<i16>,
        pub rate: f32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod amounts {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "amounts")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "Decimal(Some((10, 2)))")]
        pub price: Decimal,
        #[sea_orm(column_type = "Decimal(Some((5, 0)))", nullable)]
        pub count: Option<Decimal>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod wide_amounts {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "wide_amounts")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "Decimal(Some((38, 10)))")]
        pub amount: Decimal,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod measures {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "measures")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub ratio: f64,
        pub weight: Option<f64>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod configs {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "configs")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub data: Json,
        pub extra: Option<Json>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

type Samples = PlainDome<samples::Entity>;
type Amounts = PlainDome<amounts::Entity>;
type Measures = PlainDome<measures::Entity>;
type Configs = PlainDome<configs::Entity>;

/// `samples` with the column access that the function returns.
struct Limited(fn() -> ColumnAccess<samples::Entity>);

#[async_trait]
impl Dome for Limited {
    type Entity = samples::Entity;

    crate::common::can_by_user!();

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<samples::Entity>, RepoError> {
        Ok((self.0)())
    }
}

fn registry_with(dome: impl Dome<Entity = samples::Entity>) -> Registry {
    let mut r = common::registry();
    let t: DomeConfig<'_, samples::Entity> = r.add(dome);
    t.conventions()
        .default(samples::Column::Active, json!(true))
        .default(samples::Column::Points, json!(0))
        .hidden(samples::Column::Secret);
    r
}

fn registry() -> Registry {
    registry_with(Samples::new())
}

fn field<'a>(fields: &'a [FieldMeta], name: &str) -> &'a FieldMeta {
    fields
        .iter()
        .find(|f| f.name == name)
        .unwrap_or_else(|| panic!("{name} exists"))
}

fn sample() -> samples::Model {
    samples::Model {
        id: 7,
        name: "田中".into(),
        email: Some("tanaka@example.com".into()),
        note: Some("メモ".into()),
        credit_limit: Some(1000),
        points: 9_007_199_254_740_991,
        active: true,
        started_on: Some(NaiveDate::from_ymd_opt(2026, 10, 1).unwrap()),
        happened_at: Some(Utc.with_ymd_and_hms(2026, 10, 17, 1, 2, 3).unwrap()),
        secret: Some("見せない".into()),
        created: Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap(),
        modified: Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap()
            + chrono::Duration::microseconds(123_456),
        is_active: true,
    }
}

fn codes(errors: &FieldErrors) -> Vec<(String, Vec<&'static str>)> {
    errors
        .0
        .iter()
        .map(|(k, v)| (k.clone(), v.iter().map(|e| e.code).collect()))
        .collect()
}

fn add(input: Value) -> Result<samples::ActiveModel, FieldErrors> {
    common::patch::<Samples>(registry(), None, input)
}

fn edit(input: Value) -> Result<samples::ActiveModel, FieldErrors> {
    common::patch::<Samples>(registry(), Some(7), input)
}

fn add_err(input: Value) -> Vec<(String, Vec<&'static str>)> {
    codes(&add(input).expect_err("validation fails"))
}

fn edit_err(input: Value) -> Vec<(String, Vec<&'static str>)> {
    codes(&edit(input).expect_err("validation fails"))
}

fn one(name: &str, code: &'static str) -> Vec<(String, Vec<&'static str>)> {
    vec![(name.to_string(), vec![code])]
}

fn string(max_length: u32) -> ColumnType {
    ColumnType::String(StringLen::N(max_length))
}

#[test]
fn fields_of_reads_column_definitions() {
    let fs = common::fields::<samples::Entity>();
    let names: Vec<&str> = fs.iter().map(|f| f.name).collect();
    assert_eq!(
        names,
        [
            "id",
            "name",
            "email",
            "note",
            "credit_limit",
            "points",
            "active",
            "started_on",
            "happened_at",
            "secret",
            "created",
            "modified",
            "is_active"
        ],
        "column definition order"
    );

    let types: Vec<(&str, ColumnType, bool)> = fs
        .iter()
        .map(|f| (f.name, f.column_type.clone(), f.nullable))
        .collect();
    assert_eq!(
        types,
        [
            ("id", ColumnType::BigInteger, false),
            ("name", string(10), false),
            ("email", string(255), true),
            ("note", ColumnType::Text, true),
            ("credit_limit", ColumnType::Integer, true),
            ("points", ColumnType::BigInteger, false),
            ("active", ColumnType::Boolean, false),
            ("started_on", ColumnType::Date, true),
            ("happened_at", ColumnType::TimestampWithTimeZone, true),
            ("secret", string(100), true),
            ("created", ColumnType::TimestampWithTimeZone, false),
            ("modified", ColumnType::TimestampWithTimeZone, false),
            ("is_active", ColumnType::Boolean, false),
        ]
    );

    let id = field(&fs, "id");
    assert!(id.primary_key && !id.managed);
    for name in ["created", "modified", "is_active"] {
        let f = field(&fs, name);
        assert!(f.managed && !f.primary_key, "{name}");
    }
    let name = field(&fs, "name");
    assert!(!name.primary_key && !name.managed && !name.hidden);
    assert_eq!(name.default, None);
}

#[test]
fn a_string_column_without_a_length_takes_any_length() {
    let registry = common::registry_of::<unsized_strings::Entity>();
    let text = "あ".repeat(70_000);
    let am = common::patch::<PlainDome<unsized_strings::Entity>>(
        registry,
        Some(1),
        json!({ "name": text }),
    )
    .unwrap();
    assert_eq!(am.name, Set(text));
}

#[test]
fn the_json_of_a_float_reads_back_as_its_value() {
    let json = |rate: f32| {
        let row = small_numbers::Model {
            id: 1,
            tiny: 1,
            small: None,
            rate,
        };
        let registry = common::registry_of::<small_numbers::Entity>();
        common::row_json::<PlainDome<small_numbers::Entity>>(registry, row)["rate"].to_string()
    };
    assert_eq!(json(16_777_216.0), "16777216.0");
    assert_eq!(json(-1.5), "-1.5");
    assert_eq!(json(f32::NAN), "null");
    assert_eq!(json(f32::INFINITY), "null");
    for rate in [0.1, f32::MAX, f32::MIN_POSITIVE, 1.0 / 3.0] {
        assert_eq!(json(rate).parse::<f64>().unwrap() as f32, rate);
    }
}

#[test]
fn registry_sets_default_and_hidden() {
    let r = registry();
    let fs = &r.meta_of::<samples::Entity>().unwrap().fields;
    assert_eq!(field(fs, "active").default, Some(json!(true)));
    assert_eq!(field(fs, "points").default, Some(json!(0)));
    assert!(field(fs, "secret").hidden);
    assert!(!field(fs, "email").hidden);
}

#[test]
fn an_unregistered_entity_has_no_meta() {
    let mut r = common::registry();
    r.add(PlainDome::<samples::Entity>::new()).conventions();

    assert_eq!(r.meta_of::<samples::Entity>().unwrap().fields.len(), 13);
    assert!(r.meta_of::<unsized_strings::Entity>().is_none());
}

// ---- Model → JSON ----

#[test]
fn to_json_formats_each_type_and_skips_hidden() {
    let json = common::row_json::<Samples>(registry(), sample());

    assert_eq!(
        json,
        json!({
            "id": 7,
            "name": "田中",
            "email": "tanaka@example.com",
            "note": "メモ",
            "credit_limit": 1000,
            "points": 9_007_199_254_740_991_i64,
            "active": true,
            "started_on": "2026-10-01",
            "happened_at": "2026-10-17T01:02:03Z",
            "created": "2026-01-02T03:04:05Z",
            "modified": "2026-01-02T03:04:05.123456Z",
            "is_active": true,
        })
    );
}

#[test]
fn to_json_writes_null_for_null_values() {
    let mut m = sample();
    m.email = None;
    m.note = None;
    m.credit_limit = None;
    m.started_on = None;
    m.happened_at = None;

    let json = common::row_json::<Samples>(registry(), m);

    for name in ["email", "note", "credit_limit", "started_on", "happened_at"] {
        assert_eq!(json.get(name), Some(&Value::Null), "{name}");
    }
}

#[test]
fn to_json_skips_unreadable_fields() {
    let limited = Limited(|| {
        ColumnAccess::all()
            .hide(samples::Column::Email)
            .hide(samples::Column::CreditLimit)
    });
    let json = common::row_json::<Limited>(registry_with(limited), sample());

    assert_eq!(json.get("email"), None);
    assert_eq!(json.get("credit_limit"), None);
    assert_eq!(json["name"], json!("田中"));
}

#[test]
fn add_converts_each_type() {
    let am = add(json!({
        "name": "田中",
        "email": "tanaka@example.com",
        "note": "メモ",
        "credit_limit": -5,
        "points": 9_007_199_254_740_991_i64,
        "active": false,
        "started_on": "2026-10-01",
        "happened_at": "2026-10-17T10:02:03.1234567+09:00",
    }))
    .unwrap();

    assert_eq!(am.id, NotSet);
    assert_eq!(am.name, Set("田中".to_string()));
    assert_eq!(am.email, Set(Some("tanaka@example.com".to_string())));
    assert_eq!(am.note, Set(Some("メモ".to_string())));
    assert_eq!(am.credit_limit, Set(Some(-5)));
    assert_eq!(am.points, Set(9_007_199_254_740_991));
    assert_eq!(am.active, Set(false));
    assert_eq!(
        am.started_on,
        Set(Some(NaiveDate::from_ymd_opt(2026, 10, 1).unwrap()))
    );
    // Converted to UTC and truncated to microseconds.
    assert_eq!(
        am.happened_at,
        Set(Some(
            Utc.with_ymd_and_hms(2026, 10, 17, 1, 2, 3).unwrap()
                + chrono::Duration::microseconds(123_456)
        ))
    );
    assert_eq!(am.secret, NotSet);
    assert_eq!(am.created, NotSet);
    assert_eq!(am.modified, NotSet);
    assert_eq!(am.is_active, NotSet);
}

#[test]
fn add_fills_defaults_and_requires_not_null_fields() {
    let am = add(json!({"name": "田中"})).unwrap();
    assert_eq!(am.active, Set(true), "default is applied");
    assert_eq!(am.points, Set(0));
    assert_eq!(
        am.email, NotSet,
        "nullable column without default is not set"
    );

    let am = add(json!({"name": "田中", "active": false})).unwrap();
    assert_eq!(am.active, Set(false));

    assert_eq!(add_err(json!({})), one("name", "required"));
    assert_eq!(add_err(json!({"name": null})), one("name", "required"));
    assert_eq!(
        add_err(json!({"name": "田中", "active": null})),
        one("active", "required")
    );
}

#[test]
fn add_leaves_unwritable_fields_unset() {
    // The app or the DB fills them; they are never `required`.
    let limited = Limited(|| {
        ColumnAccess::all()
            .read_only(samples::Column::Active)
            .read_only(samples::Column::Name)
    });
    let am = common::patch::<Limited>(registry_with(limited), None, json!({})).unwrap();

    assert_eq!(am.active, NotSet);
    assert_eq!(am.name, NotSet);
}

#[test]
fn edit_leaves_missing_keys_unset() {
    let am = edit(json!({"name": "鈴木"})).unwrap();

    assert_eq!(am.name, Set("鈴木".to_string()));
    assert_eq!(am.id, Set(7), "the id given to patch, not one in the JSON");
    assert_eq!(am.active, NotSet, "no defaults on update");
    assert_eq!(am.email, NotSet);
    assert_eq!(
        edit(json!({})).unwrap(),
        samples::ActiveModel {
            id: Set(7),
            ..Default::default()
        }
    );
}

#[test]
fn null_clears_nullable_fields_only() {
    let am = edit(json!({"email": null, "credit_limit": null, "started_on": null})).unwrap();

    assert_eq!(am.email, Set(None));
    assert_eq!(am.credit_limit, Set(None));
    assert_eq!(am.started_on, Set(None));

    assert_eq!(edit_err(json!({"name": null})), one("name", "required"));
    assert_eq!(edit_err(json!({"points": null})), one("points", "required"));
}

#[test]
fn an_empty_string_is_a_string_like_any_other() {
    let empty = json!({"name": "", "email": "", "note": ""});
    for am in [add(empty.clone()).unwrap(), edit(empty).unwrap()] {
        assert_eq!(am.name, Set(String::new()));
        assert_eq!(am.email, Set(Some(String::new())));
        assert_eq!(am.note, Set(Some(String::new())));
    }

    for name in [
        "points",
        "credit_limit",
        "active",
        "started_on",
        "happened_at",
    ] {
        assert_eq!(edit_err(json!({name: ""})), one(name, "type"));
    }
}

#[test]
fn an_empty_string_can_be_a_default() {
    let mut r = common::registry();
    r.add(Samples::new())
        .conventions()
        .default(samples::Column::Name, json!(""))
        .default(samples::Column::Active, json!(true))
        .default(samples::Column::Points, json!(0));
    r.verify();
    let am = common::patch::<Samples>(r, None, json!({})).unwrap();

    assert_eq!(am.name, Set(String::new()));
}

#[test]
fn wrong_types_are_rejected() {
    for (input, name) in [
        (json!({"name": 1}), "name"),
        (json!({"email": true}), "email"),
        (json!({"credit_limit": "1"}), "credit_limit"),
        (json!({"credit_limit": 1.5}), "credit_limit"),
        (json!({"credit_limit": 2_147_483_648_i64}), "credit_limit"),
        (json!({"points": "1"}), "points"),
        (json!({"points": 1.0e20}), "points"),
        (json!({"active": "true"}), "active"),
        (json!({"active": 1}), "active"),
        (json!({"started_on": "2026/10/01"}), "started_on"),
        (json!({"started_on": "2026-02-30"}), "started_on"),
        (json!({"happened_at": "2026-10-17"}), "happened_at"),
        (json!({"happened_at": "2026-10-17T01:02:03"}), "happened_at"),
    ] {
        assert_eq!(edit_err(input.clone()), one(name, "type"), "{input}");
    }
}

/// MySQL's DATE and DATETIME start at year 0 and end at 9999, and a negative year breaks its driver.
#[test]
fn years_outside_1_to_9999_are_rejected_after_the_conversion_to_utc() {
    for (input, name) in [
        (json!({"started_on": "-0001-01-01"}), "started_on"),
        (json!({"started_on": "0000-12-31"}), "started_on"),
        (json!({"started_on": "+10000-01-01"}), "started_on"),
        (
            json!({"happened_at": "0000-12-31T23:59:59Z"}),
            "happened_at",
        ),
        (
            json!({"happened_at": "0001-01-01T00:00:00+14:00"}),
            "happened_at",
        ),
        (
            json!({"happened_at": "9999-12-31T23:59:59-10:00"}),
            "happened_at",
        ),
    ] {
        assert_eq!(edit_err(input.clone()), one(name, "type"), "{input}");
    }
    for input in [
        json!({"started_on": "0001-01-01", "happened_at": "0000-12-31T23:00:00-01:00"}),
        json!({"started_on": "9999-12-31", "happened_at": "9999-12-31T23:59:59.999999Z"}),
    ] {
        assert!(edit(input.clone()).is_ok(), "{input}");
    }
}

/// MySQL refuses the second 60 and PostgreSQL stores the next minute.
#[test]
fn a_leap_second_is_rejected() {
    for at in [
        "2016-12-31T23:59:60Z",
        "2016-12-31T23:59:60.5Z",
        "2017-01-01T08:59:60+09:00",
    ] {
        assert_eq!(
            edit_err(json!({"happened_at": at})),
            one("happened_at", "type"),
            "{at}"
        );
    }
    assert!(edit(json!({"happened_at": "2016-12-31T23:59:59.999999999Z"})).is_ok());
}

/// PostgreSQL stores no NUL in text or JSON.
#[test]
fn a_nul_is_rejected_in_strings_and_anywhere_in_json() {
    assert_eq!(edit_err(json!({"name": "a\u{0}b"})), one("name", "type"));
    for data in [
        json!({"k": "a\u{0}b"}),
        json!({"a\u{0}b": 1}),
        json!([1, {"k": [null, "\u{0}"]}]),
    ] {
        let errors = config_edit(json!({"data": data.clone()})).expect_err("validation fails");
        assert_eq!(codes(&errors), one("data", "type"), "{data}");
    }
    assert!(config_edit(json!({"data": {"k": "\\u0000"}})).is_ok());
}

#[test]
fn integer_bounds_are_accepted() {
    let am = edit(json!({"credit_limit": 2_147_483_647, "points": i64::MIN})).unwrap();

    assert_eq!(am.credit_limit, Set(Some(i32::MAX)));
    assert_eq!(am.points, Set(i64::MIN));
}

#[test]
fn string_length_is_counted_in_characters() {
    let am = edit(json!({"name": "あいうえおかきくけこ"})).unwrap();
    assert_eq!(
        am.name,
        Set("あいうえおかきくけこ".to_string()),
        "10 chars pass"
    );

    let errors = edit(json!({"name": "あいうえおかきくけこさ"})).unwrap_err();
    assert_eq!(codes(&errors), one("name", "max_length"));
    assert_eq!(errors.0["name"][0].message, "Must be at most 10 characters");
}

#[test]
fn text_has_no_limit_without_a_database() {
    assert!(edit(json!({"note": "a".repeat(65_536)})).is_ok());
}

#[test]
fn unknown_hidden_and_read_only_keys_are_rejected() {
    assert_eq!(edit_err(json!({"foo": 1})), one("foo", "unknown"));
    assert_eq!(
        edit_err(json!({"secret": "x"})),
        one("secret", "unknown"),
        "hidden columns are treated as absent (existence not revealed)"
    );
    for name in ["id", "created", "modified", "is_active"] {
        assert_eq!(
            edit_err(json!({name: null})),
            one(name, "read_only"),
            "{name}"
        );
        assert_eq!(
            add_err(json!({"name": "田中", name: null})),
            one(name, "read_only"),
            "{name}"
        );
    }

    let limited = Limited(|| ColumnAccess::all().read_only(samples::Column::Email));
    let input = json!({"email": "a@example.com"});
    let errors = common::patch::<Limited>(registry_with(limited), Some(7), input).unwrap_err();
    assert_eq!(
        codes(&errors),
        one("email", "read_only"),
        "read-only column"
    );
}

#[test]
fn errors_are_collected_for_all_fields_with_messages() {
    let errors = add(json!({
        "name": "あいうえおかきくけこさ",
        "credit_limit": "x",
        "foo": 1,
        "id": 1,
    }))
    .unwrap_err();

    assert_eq!(
        codes(&errors),
        vec![
            ("credit_limit".to_string(), vec!["type"]),
            ("foo".to_string(), vec!["unknown"]),
            ("id".to_string(), vec!["read_only"]),
            ("name".to_string(), vec!["max_length"]),
        ]
    );
    let message = |name: &str| errors.0[name][0].message.clone();
    assert_eq!(message("credit_limit"), "The value has an invalid format");
    assert_eq!(message("foo"), "This field does not exist");
    assert_eq!(message("id"), "This field cannot be changed");

    let errors = add(json!({})).unwrap_err();
    assert_eq!(errors.0["name"][0].message, "This field is required");
}

#[test]
fn field_errors_serialize_as_map_of_lists() {
    let errors = add(json!({"foo": 1, "name": null})).unwrap_err();

    assert_eq!(
        serde_json::to_value(&errors).unwrap(),
        json!({
            "foo": [{"code": "unknown", "message": "This field does not exist"}],
            "name": [{"code": "required", "message": "This field is required"}],
        })
    );
}

// ---- Schema ----

mod defined_items {
    use crate::common::Conventions;

    use cakedome::dome::{Dome, DomeConfig};
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};
    use serde_json::json;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "defined_items")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub name: String,
        pub flag: bool,
        pub is_active: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}

    pub struct DefinedItemsDome;

    impl Dome for DefinedItemsDome {
        type Entity = Entity;

        crate::common::can_by_user!();

        fn initialize(e: DomeConfig<'_, Entity>) -> DomeConfig<'_, Entity> {
            e.conventions()
                .default(Column::Name, json!("無名"))
                .default(Column::Flag, json!(true))
        }
    }
}

#[test]
fn add_returns_the_config_for_app_settings() {
    let mut r = common::registry();
    r.add(defined_items::DefinedItemsDome)
        .default(defined_items::Column::Name, json!("上書き"));

    let fs = &r.meta_of::<defined_items::Entity>().unwrap().fields;
    assert_eq!(field(fs, "name").default, Some(json!("上書き")));
    assert_eq!(field(fs, "flag").default, Some(json!(true)));
}

#[test]
fn merge_appends_errors_of_the_same_key() {
    let mut errors = FieldErrors::default();
    errors.add("name", "required", "入力してください");
    let mut other = FieldErrors::default();
    other.add("name", "too_long", "長すぎます");
    other.add("code", "required", "入力してください");

    errors.merge(other);

    assert_eq!(
        codes(&errors),
        [
            ("code".to_string(), vec!["required"]),
            ("name".to_string(), vec!["required", "too_long"]),
        ]
    );
}

// ---- decimal ----

fn amount_edit(input: Value) -> Result<amounts::ActiveModel, FieldErrors> {
    common::patch::<Amounts>(common::registry_of::<amounts::Entity>(), Some(1), input)
}

fn amount_err(input: Value) -> Vec<(String, Vec<&'static str>)> {
    codes(&amount_edit(input).expect_err("validation fails"))
}

#[test]
fn decimal_is_written_as_a_string_with_the_digits_it_has() {
    let row = amounts::Model {
        id: 1,
        price: Decimal::new(12345, 1),
        count: Some(Decimal::new(42, 0)),
    };

    let json = common::row_json::<Amounts>(common::registry_of::<amounts::Entity>(), row);

    assert_eq!(json, json!({"id": 1, "price": "1234.5", "count": "42"}));
}

#[test]
fn decimal_reads_strings_and_numbers() {
    let am = amount_edit(json!({"price": "1234.5", "count": 12})).unwrap();
    assert_eq!(am.price, Set(Decimal::new(12345, 1)));
    assert_eq!(am.count, Set(Some(Decimal::new(12, 0))));

    let am = amount_edit(json!({"price": -0.25, "count": null})).unwrap();
    assert_eq!(am.price, Set(Decimal::new(-25, 2)));
    assert_eq!(am.count, Set(None));

    let am = amount_edit(json!({"price": "99999999.990"})).unwrap();
    assert_eq!(
        am.price,
        Set(Decimal::new(9_999_999_999, 2)),
        "trailing zeros do not count as digits"
    );
}

#[test]
fn decimal_rejects_other_forms_and_too_many_digits() {
    for input in ["12a", " 1", "1,234", ""] {
        assert_eq!(
            amount_err(json!({"price": input})),
            one("price", "type"),
            "{input:?}"
        );
    }
    assert_eq!(amount_err(json!({"price": true})), one("price", "type"));
    assert_eq!(
        amount_err(json!({"price": "1.234"})),
        one("price", "decimal_places")
    );
    assert_eq!(
        amount_err(json!({"price": "123456789"})),
        one("price", "max_digits")
    );
    assert_eq!(
        amount_err(json!({"count": "1.5"})),
        one("count", "decimal_places")
    );
}

#[test]
fn the_sign_of_a_decimal_is_not_a_digit() {
    let am = amount_edit(json!({"price": "-12345678.12"})).unwrap();
    assert_eq!(am.price, Set(Decimal::new(-1_234_567_812, 2)));
    assert_eq!(
        amount_err(json!({"price": "-123456789"})),
        one("price", "max_digits")
    );
}

/// `Decimal` holds about 28 digits, fewer than the column.
#[test]
fn a_decimal_with_more_digits_than_the_rust_type_holds_is_rejected_not_rounded() {
    let edit = |amount: &str| {
        common::patch::<PlainDome<wide_amounts::Entity>>(
            common::registry_of::<wide_amounts::Entity>(),
            Some(1),
            json!({"amount": amount}),
        )
    };

    for amount in [
        "12345678901234567890.1234567899",
        "-12345678901234567890.1234567899",
        "9234567890123456789012345678.5",
    ] {
        let errors = edit(amount).expect_err("validation fails");
        assert_eq!(codes(&errors), one("amount", "type"), "{amount}");
    }
    let zeros = "0".repeat(40);
    for (amount, expected) in [
        (
            "1234567890123456789.123456789",
            "1234567890123456789.123456789",
        ),
        (
            "1234567890123456789012345678",
            "1234567890123456789012345678",
        ),
        (format!("{zeros}1.5{zeros}").as_str(), "1.5"),
        (format!("-7.{zeros}").as_str(), "-7"),
    ] {
        let am = edit(amount).unwrap();
        assert_eq!(am.amount, Set(expected.parse().unwrap()), "{amount}");
    }
}

/// The reader of the json makes an `f64` of a number with a fraction, which holds any 15 digits. A
/// string holds more.
#[test]
fn a_decimal_is_exact_as_a_number_of_15_digits_and_as_a_longer_string() {
    let edit = |amount: Value| {
        let registry = common::registry_of::<wide_amounts::Entity>();
        let input = json!({ "amount": amount });
        common::patch::<PlainDome<wide_amounts::Entity>>(registry, Some(1), input)
    };

    for digits in ["123456789012345", "915530911720942", "999999999999999"] {
        for places in 1..=10 {
            let (whole, fraction) = digits.split_at(digits.len() - places);
            let text = format!("{whole}.{fraction}");
            let expected = Set(text.parse::<Decimal>().unwrap());
            let number = serde_json::from_str::<Value>(&text).unwrap();
            assert!(number.is_number());
            assert_eq!(edit(number).unwrap().amount, expected, "{text}");
            assert_eq!(edit(json!(text)).unwrap().amount, expected, "{text}");
        }
    }
    for text in ["1234567890123456.78", "915530911720942.2"] {
        let expected = Set(text.parse::<Decimal>().unwrap());
        assert_eq!(edit(json!(text)).unwrap().amount, expected, "{text}");
    }
}

// ---- double ----

fn measure_edit(input: Value) -> Result<measures::ActiveModel, FieldErrors> {
    common::patch::<Measures>(common::registry_of::<measures::Entity>(), Some(1), input)
}

#[test]
fn double_is_written_as_a_json_number() {
    let row = measures::Model {
        id: 1,
        ratio: 1.5,
        weight: None,
    };

    let json = common::row_json::<Measures>(common::registry_of::<measures::Entity>(), row);

    assert_eq!(json, json!({"id": 1, "ratio": 1.5, "weight": null}));
}

#[test]
fn double_reads_json_numbers_only() {
    let am = measure_edit(json!({"ratio": -0.25, "weight": 3})).unwrap();
    assert_eq!(am.ratio, Set(-0.25));
    assert_eq!(am.weight, Set(Some(3.0)));

    let am = measure_edit(json!({"ratio": 1.0e3, "weight": null})).unwrap();
    assert_eq!(am.ratio, Set(1000.0));
    assert_eq!(am.weight, Set(None));

    for input in [json!("1.5"), json!(""), json!(true)] {
        let errors = measure_edit(json!({"ratio": input})).expect_err("validation fails");
        assert_eq!(codes(&errors), one("ratio", "type"), "{input}");
    }
}

// ---- json ----

fn config_edit(input: Value) -> Result<configs::ActiveModel, FieldErrors> {
    common::patch::<Configs>(common::registry_of::<configs::Entity>(), Some(1), input)
}

#[test]
fn json_is_written_as_it_is() {
    let row = configs::Model {
        id: 1,
        data: json!({"tags": ["a", "b"], "limit": 3}),
        extra: None,
    };

    let json = common::row_json::<Configs>(common::registry_of::<configs::Entity>(), row);

    assert_eq!(
        json,
        json!({"id": 1, "data": {"tags": ["a", "b"], "limit": 3}, "extra": null})
    );
}

#[test]
fn json_takes_any_json() {
    for input in [
        json!({"a": [1, {"b": null}]}),
        json!([1, "x"]),
        json!("{}"),
        json!(1),
        json!(true),
    ] {
        let am = config_edit(json!({"data": input, "extra": input})).unwrap();
        assert_eq!(am.data, Set(input.clone()));
        assert_eq!(am.extra, Set(Some(input)));
    }

    let am = config_edit(json!({"extra": null})).unwrap();
    assert_eq!(am.extra, Set(None));
    let errors = config_edit(json!({"data": null})).expect_err("NOT NULL");
    assert_eq!(codes(&errors), one("data", "required"));
}

#[test]
fn messages_render_the_template_with_its_values_and_fall_back_to_the_default() {
    let mut r = registry();
    r.set_messages(&[("max_length", "{max} chars max")]);
    let input = json!({"name": "あいうえおかきくけこさ", "credit_limit": "x"});

    let errors = common::patch::<Samples>(r, Some(7), input).unwrap_err();

    assert_eq!(errors.0["name"][0].message, "10 chars max");
    assert_eq!(
        errors.0["credit_limit"][0].message, "The value has an invalid format",
        "keys missing from the table use the default message"
    );
}

#[test]
fn field_errors_carry_the_values_used_in_their_messages() {
    let errors = edit(json!({"name": "12345678901"})).unwrap_err();
    assert_eq!(
        serde_json::to_value(&errors).unwrap(),
        json!({
            "name": [{"code": "max_length", "params": {"max": 10, "unit": "chars"},
                      "message": "Must be at most 10 characters"}],
        })
    );

    let memos = common::registry_of::<memos::Entity>();
    let input = json!({"short": "あ".repeat(86)});
    let errors = common::patch::<PlainDome<memos::Entity>>(memos, Some(7), input).unwrap_err();
    assert_eq!(
        serde_json::to_value(&errors).unwrap(),
        json!({
            "short": [{"code": "max_length", "params": {"max": 255, "unit": "bytes"},
                       "message": "Must be at most 255 bytes"}],
        })
    );

    let errors = amount_edit(json!({"price": "1.234", "count": "123456"})).unwrap_err();
    assert_eq!(
        serde_json::to_value(&errors).unwrap(),
        json!({
            "price": [{"code": "decimal_places", "params": {"scale": 2},
                       "message": "Must have at most 2 decimal places"}],
            "count": [{"code": "max_digits", "params": {"digits": 5},
                       "message": "Must have at most 5 digits before the decimal point"}],
        })
    );
}

#[test]
fn add_with_params_puts_the_values_beside_the_message() {
    let mut errors = FieldErrors::default();
    errors.add("quantity", "min", "1 以上で入力してください");
    errors.add_with_params(
        "price",
        "max",
        "100 以下で入力してください",
        json!({"max": 100}).as_object().unwrap().clone(),
    );

    assert_eq!(
        serde_json::to_value(&errors).unwrap(),
        json!({
            "quantity": [{"code": "min", "message": "1 以上で入力してください"}],
            "price": [{"code": "max", "params": {"max": 100}, "message": "100 以下で入力してください"}],
        }),
        "errors without params keep the old shape"
    );
}

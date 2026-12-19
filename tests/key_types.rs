//! UUID and integer primary keys. No DB.

mod common;

use crate::common::Conventions;
use std::collections::HashSet;

use cakedome::DefaultRepo;
use cakedome::association::{BelongsToOf, HasManyOf, ManyToManyOf};
use cakedome::key::{Key, KeyKind, RowId, RowKey};
use cakedome::marshal::{WriteMode, from_json, to_json};
use cakedome::meta::{FieldKind, FieldMeta};
use cakedome::registry::Registry;
use cakedome::repo::Repo;
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::Value;
use serde_json::{Map, json};
use uuid::Uuid;

mod docs {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "docs")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: Uuid,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub title: String,
        pub order_id: Option<i64>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod countries {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "countries")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "Char(Some(2))")]
        pub code: String,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod orders {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "orders")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub note: String,
        pub country_id: Option<i64>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod setting_order_docs {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "setting_order_docs")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub order_id: i64,
        pub doc_id: Uuid,
        pub seq: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod bad_refs {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "bad_refs")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub order_id: i64,
        pub doc_id: Option<i64>,
        #[sea_orm(column_type = "Char(Some(2))", nullable)]
        pub country_id: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod auto_uuid {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "auto_uuid")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = true)]
        pub id: Uuid,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod text_key {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "text_key")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false, column_type = "Text")]
        pub id: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

type Docs = DefaultRepo<docs::Entity>;
type Countries = DefaultRepo<countries::Entity>;
type Orders = DefaultRepo<orders::Entity>;
type OrderDocs = DefaultRepo<setting_order_docs::Entity>;
type BadRefs = DefaultRepo<bad_refs::Entity>;

const DOC_ORDER: BelongsToOf<Docs, Orders> = BelongsToOf::new("order", docs::Column::OrderId);
const ORDER_DOCS: HasManyOf<Orders, Docs> = HasManyOf::new("docs", docs::Column::OrderId);
const ORDER_COUNTRY: BelongsToOf<Orders, Countries> =
    BelongsToOf::new("country", orders::Column::CountryId);
const ORDER_LINKED_DOCS: ManyToManyOf<Orders, OrderDocs, Docs> = ManyToManyOf::new(
    "linked_docs",
    setting_order_docs::Column::OrderId,
    setting_order_docs::Column::DocId,
);

fn registry() -> Registry {
    let mut r = Registry::new(&[], &[]);
    r.add(Countries::new())
        .conventions()
        .unique([countries::Column::Code]);
    r.add(Docs::new()).conventions().association(DOC_ORDER);
    r.add(OrderDocs::new()).conventions();
    r.add(Orders::new())
        .conventions()
        .association(ORDER_COUNTRY)
        .association(ORDER_DOCS)
        .association(ORDER_LINKED_DOCS);
    r.verify();
    r
}

fn field<'a>(fields: &'a [FieldMeta], name: &str) -> &'a FieldMeta {
    fields.iter().find(|f| f.name == name).unwrap()
}

fn obj(v: serde_json::Value) -> Map<String, serde_json::Value> {
    v.as_object().unwrap().clone()
}

fn all(_: &FieldMeta) -> bool {
    true
}

const SAMPLE: &str = "0192f5c4-7a1b-7c3d-8e4f-0123456789ab";

fn sample() -> Uuid {
    Uuid::parse_str(SAMPLE).unwrap()
}

// ---- RowKey: Uuid ----

#[test]
fn uuid_kind_and_json() {
    assert_eq!(<Uuid as RowKey>::KIND, KeyKind::Uuid);
    assert_eq!(sample().to_json(), json!(SAMPLE));
}

#[test]
fn uuid_reads_hyphenated_or_32_char_strings() {
    assert_eq!(Uuid::from_json(&json!(SAMPLE)), Some(sample()));
    assert_eq!(
        Uuid::from_json(&json!("0192F5C4-7A1B-7C3D-8E4F-0123456789AB")),
        Some(sample()),
        "uppercase is accepted"
    );
    assert_eq!(
        Uuid::from_json(&json!("0192f5c47a1b7c3d8e4f0123456789ab")),
        Some(sample()),
        "32 chars without hyphens are accepted"
    );
    assert_eq!(Uuid::parse(SAMPLE), Some(sample()));
    assert_eq!(
        Uuid::parse("0192f5c47a1b7c3d8e4f0123456789ab"),
        Some(sample())
    );
}

#[test]
fn uuid_rejects_malformed_values() {
    for bad in [
        "",
        "12",
        "0192f5c4-7a1b-7c3d-8e4f-0123456789a", // one char short
        "0192f5c4-7a1b-7c3d-8e4f-0123456789abc", // one char too many
        "{0192f5c4-7a1b-7c3d-8e4f-0123456789ab}", // braces
        "urn:uuid:0192f5c4-7a1b-7c3d-8e4f-0123456789ab",
        "0192f5c4-7a1b-7c3d-8e4f-0123456789ag", // not hex
    ] {
        assert_eq!(Uuid::parse(bad), None, "{bad}");
        assert_eq!(Uuid::from_json(&json!(bad)), None, "{bad}");
    }
    assert_eq!(Uuid::from_json(&json!(12)), None, "numbers are rejected");
    assert_eq!(Uuid::from_json(&json!(null)), None);
}

#[test]
fn uuid_generates_v7() {
    let a = <Uuid as RowKey>::generate().unwrap();
    let b = <Uuid as RowKey>::generate().unwrap();
    assert_eq!(a.get_version_num(), 7);
    assert_ne!(a, b);
}

#[test]
fn uuid_round_trips_through_row_id() {
    assert_eq!(sample().into_row_id(), RowId::Uuid(sample()));
    assert_eq!(Uuid::from_row_id(&RowId::Uuid(sample())), Some(sample()));
    assert_eq!(Uuid::from_row_id(&RowId::Int(1)), None);
}

// String business codes remain ordinary fields.
#[test]
fn a_string_code_has_no_key_semantics() {
    let r = registry();
    let code = field(&r.meta_of::<countries::Entity>().unwrap().fields, "code");
    assert!(!code.primary_key);
    assert_eq!(code.kind.as_str(), "string");
}

#[test]
fn arbitrary_codes_are_rejected_by_both_key_types() {
    for s in ["JP", "", "example"] {
        assert_eq!(Uuid::parse(s), None);
        assert_eq!(i64::parse(s), None);
        assert_eq!(Uuid::from_json(&json!(s)), None);
        assert_eq!(i64::from_json(&json!(s)), None);
    }
}

#[test]
fn primary_keys_are_excluded_from_defaults_but_codes_are_present() {
    let r = registry();
    let fields = &r.meta_of::<countries::Entity>().unwrap().fields;
    let defaults = cakedome::marshal::defaults_json(fields, |_| true);
    assert!(!defaults.contains_key("id"));
    assert_eq!(defaults.get("code"), Some(&json!(null)));
}

#[test]
fn a_business_code_round_trips_without_becoming_a_key() {
    let r = registry();
    let fields = &r.meta_of::<countries::Entity>().unwrap().fields;
    let am = from_json::<countries::Entity>(
        fields,
        &obj(json!({"code":"01", "name":"test"})),
        WriteMode::Add,
        all,
    )
    .unwrap();
    assert_eq!(am.id, NotSet);
    assert_eq!(am.code, Set("01".to_string()));
}

#[test]
fn row_id_sql_value_follows_its_type() {
    // UUID is compared against a BINARY(16) column, so bind a UUID value, not a string.
    assert_eq!(Value::from(&RowId::Uuid(sample())), Value::from(sample()));
    assert_eq!(Value::from(&RowId::Int(3)), Value::from(3_i64));
}

#[test]
fn repo_primary_key_types() {
    let _: Key<Docs> = sample();
    let _: Key<Countries> = 81_i64;
    let _: Key<Orders> = 1_i64;
}

#[test]
fn new_key_defaults_to_the_type_default() {
    let id = Docs::new().new_key().unwrap();
    assert_eq!(id.get_version_num(), 7);
    assert_eq!(Countries::new().new_key(), None);
    assert_eq!(Orders::new().new_key(), None);
}

/// Supplies an application-assigned integer key.
struct NumberedCountries;

impl Repo for NumberedCountries {
    type Entity = countries::Entity;

    fn new_key(&self) -> Option<Key<Self>> {
        Some(81)
    }
}

impl cakedome::policy::TablePolicy for NumberedCountries {}

impl cakedome::policy::EntityPolicy for NumberedCountries {}

#[test]
fn new_key_can_be_overridden() {
    assert_eq!(NumberedCountries.new_key(), Some(81));
}

#[test]
fn uuid_column_is_a_uuid_field() {
    let r = registry();
    let docs = r.meta_of::<docs::Entity>().unwrap();
    assert_eq!(field(&docs.fields, "id").kind, FieldKind::Uuid);
    assert_eq!(FieldKind::Uuid.as_str(), "uuid");
}

#[test]
fn char_column_is_a_string_with_max_length() {
    let r = registry();
    let countries = r.meta_of::<countries::Entity>().unwrap();
    assert_eq!(
        field(&countries.fields, "code").kind,
        FieldKind::String { max_length: 2 }
    );
    let orders = r.meta_of::<orders::Entity>().unwrap();
    assert_eq!(
        field(&orders.fields, "country_id").kind,
        FieldKind::BigInteger
    );
}

#[test]
fn entity_primary_key_kinds() {
    let r = registry();
    assert_eq!(r.meta_of::<docs::Entity>().unwrap().key, KeyKind::Uuid);
    assert_eq!(
        r.meta_of::<countries::Entity>().unwrap().key,
        KeyKind::BigInteger
    );
    assert_eq!(
        r.meta_of::<orders::Entity>().unwrap().key,
        KeyKind::BigInteger
    );
    assert_eq!(KeyKind::BigInteger.as_str(), "big_integer");
    assert_eq!(KeyKind::Uuid.as_str(), "uuid");
}

#[test]
fn only_the_declared_business_code_is_checked_for_uniqueness() {
    let r = registry();
    assert_eq!(
        r.meta_of::<countries::Entity>().unwrap().uniques,
        vec![vec!["code"]]
    );
    assert!(
        !r.meta_of::<docs::Entity>()
            .unwrap()
            .uniques
            .contains(&vec!["id"]),
        "UUID is generated, so not checked"
    );
    assert!(
        !r.meta_of::<orders::Entity>()
            .unwrap()
            .uniques
            .contains(&vec!["id"])
    );
}

#[test]
fn uuid_column_serializes_lowercase_hyphenated() {
    let r = registry();
    let fields = &r.meta_of::<docs::Entity>().unwrap().fields;
    let model = docs::Model {
        id: sample(),
        title: "見積".to_string(),
        order_id: Some(3),
    };
    let out = to_json::<docs::Entity>(fields, &model, all);
    assert_eq!(out["id"], json!(SAMPLE));
    assert_eq!(out["order_id"], json!(3));
}

#[test]
fn uuid_foreign_key_is_read_from_json() {
    let r = registry();
    let fields = &r.meta_of::<setting_order_docs::Entity>().unwrap().fields;
    let am = from_json::<setting_order_docs::Entity>(
        fields,
        &obj(json!({"order_id": 1, "doc_id": "0192F5C4-7A1B-7C3D-8E4F-0123456789AB", "seq": 0})),
        WriteMode::Add,
        all,
    )
    .unwrap();
    assert_eq!(am.doc_id, Set(sample()));

    let errors = from_json::<setting_order_docs::Entity>(
        fields,
        &obj(json!({"order_id": 1, "doc_id": "abc", "seq": 0})),
        WriteMode::Add,
        all,
    )
    .unwrap_err();
    assert_eq!(errors.0["doc_id"][0].code, "type");

    let errors = from_json::<setting_order_docs::Entity>(
        fields,
        &obj(json!({"order_id": 1, "doc_id": 5, "seq": 0})),
        WriteMode::Add,
        all,
    )
    .unwrap_err();
    assert_eq!(errors.0["doc_id"][0].code, "type", "a number is not a UUID");
}

#[test]
fn uuid_primary_key_cannot_be_sent() {
    let r = registry();
    let fields = &r.meta_of::<docs::Entity>().unwrap().fields;
    let errors = from_json::<docs::Entity>(
        fields,
        &obj(json!({"id": SAMPLE, "title": "見積"})),
        WriteMode::Add,
        all,
    )
    .unwrap_err();
    assert_eq!(errors.0["id"][0].code, "read_only");

    let am = from_json::<docs::Entity>(fields, &obj(json!({"title": "見積"})), WriteMode::Add, all)
        .unwrap();
    assert_eq!(
        am.id, NotSet,
        "NotSet when omitted (new_key fills it on save)"
    );
}

#[test]
fn a_string_code_is_writable_and_the_primary_key_is_read_only() {
    let r = registry();
    let fields = &r.meta_of::<countries::Entity>().unwrap().fields;

    let am = from_json::<countries::Entity>(
        fields,
        &obj(json!({"code": "JP", "name": "日本"})),
        WriteMode::Add,
        all,
    )
    .unwrap();
    assert_eq!(am.code, Set("JP".to_string()));

    let errors = from_json::<countries::Entity>(
        fields,
        &obj(json!({"code": "JPN", "name": "日本"})),
        WriteMode::Add,
        all,
    )
    .unwrap_err();
    assert_eq!(
        errors.0["code"][0].code, "max_length",
        "checks the column length"
    );

    let am =
        from_json::<countries::Entity>(fields, &obj(json!({"code":"US"})), WriteMode::Edit, all)
            .unwrap();
    assert_eq!(am.code, Set("US".to_string()));
    assert_eq!(am.id, NotSet);

    let errors = from_json::<countries::Entity>(
        fields,
        &obj(json!({"id": 1, "name": "米国"})),
        WriteMode::Edit,
        all,
    )
    .unwrap_err();
    assert_eq!(
        errors.0["id"][0].code, "read_only",
        "the primary key cannot change on update"
    );
}

#[test]
fn integer_primary_key_still_cannot_be_sent() {
    let r = registry();
    let fields = &r.meta_of::<orders::Entity>().unwrap().fields;
    let errors = from_json::<orders::Entity>(
        fields,
        &obj(json!({"id": 5, "note": "x"})),
        WriteMode::Add,
        all,
    )
    .unwrap_err();
    assert_eq!(errors.0["id"][0].code, "read_only");
}

#[test]
fn associations_connect_primary_keys_of_different_types() {
    let r = registry();
    let names: HashSet<&str> = r
        .meta_of::<orders::Entity>()
        .unwrap()
        .relations
        .iter()
        .map(|a| a.name())
        .collect();
    assert_eq!(names, HashSet::from(["country", "docs", "linked_docs"]));
}

#[test]
#[should_panic(expected = "doc_id")]
fn belongs_to_foreign_key_type_mismatch_panics() {
    let mut r = Registry::new(&[], &[]);
    r.add(Docs::new()).conventions();
    r.add(BadRefs::new())
        .conventions()
        .association(BelongsToOf::<BadRefs, Docs>::new(
            "doc",
            bad_refs::Column::DocId,
        ));
    r.verify();
}

#[test]
#[should_panic(expected = "country_id")]
fn string_foreign_key_to_integer_primary_key_panics() {
    let mut r = Registry::new(&[], &[]);
    r.add(Countries::new())
        .conventions()
        .unique([countries::Column::Code]);
    r.add(BadRefs::new())
        .conventions()
        .association(BelongsToOf::<BadRefs, Countries>::new(
            "country",
            bad_refs::Column::CountryId,
        ));
    r.verify();
}

#[test]
#[should_panic(expected = "doc_id")]
fn has_many_foreign_key_type_mismatch_panics() {
    let mut r = Registry::new(&[], &[]);
    r.add(BadRefs::new()).conventions();
    r.add(Docs::new())
        .conventions()
        .association(HasManyOf::<Docs, BadRefs>::new(
            "bad_refs",
            bad_refs::Column::DocId,
        ));
    r.verify();
}

#[test]
#[should_panic(expected = "bad_refs.doc_id")]
fn many_to_many_join_foreign_key_type_mismatch_panics() {
    let mut r = Registry::new(&[], &[]);
    r.add(Docs::new()).conventions();
    r.add(BadRefs::new()).conventions();
    r.add(Orders::new())
        .conventions()
        .association(ManyToManyOf::<Orders, BadRefs, Docs>::new(
            "bad_docs",
            bad_refs::Column::OrderId,
            bad_refs::Column::DocId,
        ));
    r.verify();
}

#[test]
#[should_panic(expected = "auto_increment")]
fn auto_increment_on_non_integer_key_panics() {
    let mut r = Registry::new(&[], &[]);
    r.add(DefaultRepo::<auto_uuid::Entity>::new()).conventions();
}

#[test]
#[should_panic(
    expected = "text_key: the primary key id has type text, but a string key needs a length"
)]
fn a_text_primary_key_panics() {
    let mut r = Registry::new(&[], &[]);
    r.add(DefaultRepo::<text_key::Entity>::new()).conventions();
}

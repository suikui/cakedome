//! UUID and integer primary keys. No DB.

mod common;

use crate::common::Conventions;
use crate::common::PlainDome;
use std::collections::HashSet;

use cakedome::association::{BelongsToOf, HasManyOf, ManyToManyOf};
use cakedome::dome::Dome;
use cakedome::key::{ColumnKey, Key, KeyKind, RowId, RowKey};
use cakedome::meta::FieldMeta;
use cakedome::registry::Registry;
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::{ColumnType, Value};
use serde_json::json;
use uuid::Uuid;

mod docs {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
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
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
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
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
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
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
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
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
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

mod narrow_docs {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "narrow_docs")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub order_id: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod unsigned_docs {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "unsigned_docs")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: u64,
        pub order_id: Option<u64>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod auto_uuid {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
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
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "text_key")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false, column_type = "Text")]
        pub id: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

type Docs = PlainDome<docs::Entity>;
type Countries = PlainDome<countries::Entity>;
type Orders = PlainDome<orders::Entity>;
type OrderDocs = PlainDome<setting_order_docs::Entity>;
type BadRefs = PlainDome<bad_refs::Entity>;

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
    let mut r = Registry::new();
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

const SAMPLE: &str = "0192f5c4-7a1b-7c3d-8e4f-0123456789ab";

fn sample() -> Uuid {
    Uuid::parse_str(SAMPLE).unwrap()
}

// ---- RowKey: Uuid ----

#[test]
fn uuid_kind_is_uuid() {
    assert_eq!(<Uuid as ColumnKey>::KIND, KeyKind::Uuid);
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
    assert!(matches!(code.column_type, ColumnType::Char(_)));
}

#[test]
fn a_business_code_round_trips_without_becoming_a_key() {
    let input = json!({"code": "01", "name": "test"});
    let am = common::patch::<Countries>(registry(), None, input).unwrap();
    assert_eq!(am.id, NotSet);
    assert_eq!(am.code, Set("01".to_string()));
}

#[test]
fn row_id_sql_value_follows_its_type() {
    // UUID is compared against a BINARY(16) column, so bind a UUID value, not a string.
    assert_eq!(
        RowId::Uuid(sample()).to_value(),
        Some(Value::from(sample()))
    );
    assert_eq!(RowId::Int(3).to_value(), Some(Value::from(3_i64)));
}

#[test]
fn dome_primary_key_types() {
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

impl Dome for NumberedCountries {
    type Entity = countries::Entity;

    crate::common::can_by_user!();

    fn new_key(&self) -> Option<Key<Self>> {
        Some(81)
    }
}

#[test]
fn new_key_can_be_overridden() {
    assert_eq!(NumberedCountries.new_key(), Some(81));
}

#[test]
fn entity_primary_key_kinds() {
    let r = registry();
    assert_eq!(r.meta_of::<docs::Entity>().unwrap().key, [KeyKind::Uuid]);
    assert_eq!(
        r.meta_of::<countries::Entity>().unwrap().key,
        [KeyKind::BigInteger]
    );
    assert_eq!(
        r.meta_of::<orders::Entity>().unwrap().key,
        [KeyKind::BigInteger]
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
    let model = docs::Model {
        id: sample(),
        title: "見積".to_string(),
        order_id: Some(3),
    };
    let out = common::row_json::<Docs>(registry(), model);
    assert_eq!(out["id"], json!(SAMPLE));
    assert_eq!(out["order_id"], json!(3));
}

#[test]
fn uuid_is_read_from_json_in_every_form_that_its_serde_takes() {
    let read = |doc_id: serde_json::Value| {
        let input = json!({"order_id": 1, "doc_id": doc_id, "seq": 0});
        common::patch::<OrderDocs>(registry(), None, input)
    };

    for text in [
        SAMPLE,
        "0192F5C4-7A1B-7C3D-8E4F-0123456789AB",
        "0192f5c47a1b7c3d8e4f0123456789ab",
        "{0192f5c4-7a1b-7c3d-8e4f-0123456789ab}",
        "urn:uuid:0192f5c4-7a1b-7c3d-8e4f-0123456789ab",
    ] {
        assert_eq!(read(json!(text)).unwrap().doc_id, Set(sample()), "{text}");
    }
    for bad in [
        json!("abc"),
        json!("0192f5c4-7a1b-7c3d-8e4f-0123456789a"), // one char short
        json!("0192f5c4-7a1b-7c3d-8e4f-0123456789abc"), // one char too many
        json!("0192f5c4-7a1b-7c3d-8e4f-0123456789ag"), // not hex
        json!(5),
    ] {
        let errors = read(bad.clone()).unwrap_err();
        assert_eq!(errors.0["doc_id"][0].code, "type", "{bad}");
    }
}

#[test]
fn uuid_primary_key_cannot_be_sent() {
    let input = json!({"id": SAMPLE, "title": "見積"});
    let errors = common::patch::<Docs>(registry(), None, input).unwrap_err();
    assert_eq!(errors.0["id"][0].code, "read_only");

    let am = common::patch::<Docs>(registry(), None, json!({"title": "見積"})).unwrap();
    assert_eq!(
        am.id, NotSet,
        "NotSet when omitted (new_key fills it on save)"
    );
}

#[test]
fn a_string_code_is_writable_and_the_primary_key_is_read_only() {
    let patch = |id, input| common::patch::<Countries>(registry(), id, input);

    let am = patch(None, json!({"code": "JP", "name": "日本"})).unwrap();
    assert_eq!(am.code, Set("JP".to_string()));

    let errors = patch(None, json!({"code": "JPN", "name": "日本"})).unwrap_err();
    assert_eq!(
        errors.0["code"][0].code, "max_length",
        "checks the column length"
    );

    let am = patch(Some(81), json!({"code": "US"})).unwrap();
    assert_eq!(am.code, Set("US".to_string()));
    assert_eq!(am.id, Set(81));

    let errors = patch(Some(81), json!({"id": 1, "name": "米国"})).unwrap_err();
    assert_eq!(
        errors.0["id"][0].code, "read_only",
        "the primary key cannot change on update"
    );
}

#[test]
fn integer_primary_key_still_cannot_be_sent() {
    let input = json!({"id": 5, "note": "x"});
    let errors = common::patch::<Orders>(registry(), None, input).unwrap_err();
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
#[should_panic(
    expected = "narrow_docs.order_id: foreign key column type integer does not match the primary key type big_integer"
)]
fn an_i32_foreign_key_to_an_i64_key_panics() {
    type NarrowDocs = PlainDome<narrow_docs::Entity>;
    let mut r = registry();
    r.add(NarrowDocs::new())
        .association(BelongsToOf::<NarrowDocs, Orders>::new(
            "order",
            narrow_docs::Column::OrderId,
        ));
    r.verify();
}

#[test]
#[should_panic(expected = "doc_id")]
fn belongs_to_foreign_key_type_mismatch_panics() {
    let mut r = Registry::new();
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
    let mut r = Registry::new();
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
    let mut r = Registry::new();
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
    let mut r = Registry::new();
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
fn an_unsigned_key_registers_with_auto_increment() {
    let mut r = Registry::new();
    r.add(PlainDome::<unsigned_docs::Entity>::new());
    r.verify();
    let meta = r.meta_of::<unsigned_docs::Entity>().unwrap();
    assert_eq!(meta.key, [KeyKind::BigUnsigned]);
}

#[test]
#[should_panic(
    expected = "unsigned_docs.order_id: foreign key column type big_unsigned does not match the primary key type big_integer of the target"
)]
fn an_unsigned_foreign_key_does_not_refer_to_a_signed_key() {
    let mut r = Registry::new();
    r.add(Orders::new()).conventions();
    r.add(PlainDome::<unsigned_docs::Entity>::new())
        .association(
            BelongsToOf::<PlainDome<unsigned_docs::Entity>, Orders>::new(
                "order",
                unsigned_docs::Column::OrderId,
            ),
        );
    r.verify();
}

#[test]
#[should_panic(expected = "auto_increment")]
fn auto_increment_on_non_integer_key_panics() {
    let mut r = Registry::new();
    r.add(PlainDome::<auto_uuid::Entity>::new()).conventions();
}

#[test]
#[should_panic(
    expected = "text_key: the primary key id has type Text, which cannot be a key: use a string column (VARCHAR)"
)]
fn a_text_primary_key_panics() {
    let mut r = Registry::new();
    r.add(PlainDome::<text_key::Entity>::new()).conventions();
}

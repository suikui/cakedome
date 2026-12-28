//! Decimals in an application that enables `serde-with-arbitrary-precision` of rust_decimal: a JSON
//! number keeps every digit it was written with, also with an exponent. No DB.

#[path = "../common/mod.rs"]
mod common;

use cakedome::marshal::FieldErrors;
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::Decimal;
use serde_json::{Value, json};

use crate::common::PlainDome;

mod prices {
    use sea_orm::entity::prelude::*;
    use sea_orm::sea_query::RcOrArc;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "prices")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "Decimal(Some((10, 2)))")]
        pub amount: Decimal,
        #[sea_orm(column_type = "Decimal(Some((38, 10)))", nullable)]
        pub wide: Option<Decimal>,
        #[sea_orm(
            column_type = "Array(RcOrArc::new(ColumnType::Decimal(Some((10, 2)))))",
            nullable
        )]
        pub steps: Option<Vec<Decimal>>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// More digits than `Decimal` holds. Rounded, each is a number that `amount` takes.
const TOO_LONG: [&str; 6] = [
    "1.00000000000000000000000000001",
    "1.00000000000000000000000000001e0",
    "-1.00000000000000000000000000001E+0",
    "9.9999999999999999999999999999999e-3",
    "0.100000000000000000000000000001e3",
    "1e-30",
];

const EXACT: [(&str, &str); 9] = [
    ("1.23", "1.23"),
    ("1.23e0", "1.23"),
    ("-1.23E+0", "-1.23"),
    ("1.5e3", "1500"),
    ("1e7", "10000000"),
    ("1e-2", "0.01"),
    ("123e-2", "1.23"),
    ("99999999.99", "99999999.99"),
    ("1.23000000000000000000000000000000e0", "1.23"),
];

fn number(text: &str) -> Value {
    let number: Value = serde_json::from_str(text).unwrap();
    assert!(number.is_number());
    number
}

fn patch(id: Option<i64>, row: Value) -> Result<prices::ActiveModel, FieldErrors> {
    let registry = common::registry_of::<prices::Entity>();
    common::patch::<PlainDome<prices::Entity>>(registry, id, row)
}

fn codes(errors: &FieldErrors, column: &str) -> Vec<String> {
    let errors = serde_json::to_value(errors).unwrap();
    let errors = errors[column].as_array().cloned().unwrap_or_default();
    let code = |error: &Value| error["code"].as_str().unwrap().to_string();
    errors.iter().map(code).collect()
}

/// Without the feature the digits are gone before cakedome gets the number, and the other tests
/// would show nothing.
#[test]
fn a_number_keeps_its_digits() {
    assert_eq!(
        number("1.00000000000000000000000000001").to_string(),
        "1.00000000000000000000000000001"
    );
}

#[test]
fn a_number_that_decimal_would_round_is_refused() {
    for text in TOO_LONG {
        for value in [number(text), json!(text)] {
            for id in [None, Some(1)] {
                let errors = patch(id, json!({ "amount": value })).expect_err(text);
                assert_eq!(codes(&errors, "amount"), ["type"], "{value} for {id:?}");
            }
            let row = json!({ "steps": [1, value] });
            let errors = patch(Some(1), row).expect_err(text);
            assert_eq!(codes(&errors, "steps"), ["type"], "{value} in an array");
        }
    }
    for text in [
        "1234567890123456789.12345678912",
        "1.23456789012345678912345678912e18",
    ] {
        let errors = patch(Some(1), json!({ "wide": number(text) })).expect_err(text);
        assert_eq!(codes(&errors, "wide"), ["type"], "{text}");
    }
}

#[test]
fn an_exact_number_is_kept() {
    for (text, expected) in EXACT {
        let expected: Decimal = expected.parse().unwrap();
        for value in [number(text), json!(text)] {
            for id in [None, Some(1)] {
                let am = patch(id, json!({ "amount": value })).unwrap();
                assert_eq!(am.amount, Set(expected), "{value} for {id:?}");
            }
            let am = patch(Some(1), json!({ "steps": [1, value] })).unwrap();
            assert_eq!(am.steps, Set(Some(vec![Decimal::ONE, expected])), "{value}");
        }
    }
    for text in [
        "1234567890123456789.123456789",
        "1.234567890123456789123456789e18",
    ] {
        let am = patch(Some(1), json!({ "wide": number(text) })).unwrap();
        let expected = "1234567890123456789.123456789".parse().unwrap();
        assert_eq!(am.wide, Set(Some(expected)), "{text}");
    }
}

#[test]
fn a_default_is_checked_like_an_input() {
    let registry = |default: &str| {
        let mut registry = common::registry();
        registry
            .add(PlainDome::<prices::Entity>::new())
            .default(prices::Column::Amount, number(default));
        registry
    };

    for text in TOO_LONG {
        let message = common::panic_message(|| registry(text).verify());
        assert!(message.contains("amount"), "{text}: {message}");
    }
    for (text, expected) in EXACT {
        let registry = registry(text);
        registry.verify();
        let am = common::patch::<PlainDome<prices::Entity>>(registry, None, json!({})).unwrap();
        assert_eq!(am.amount, Set(expected.parse().unwrap()), "{text}");
    }
}

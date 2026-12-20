//! Registering virtual fields and naming them beside columns, without a DB.

mod common;

use crate::common::Conventions;
use cakedome::Context;
use cakedome::DefaultDome;
use cakedome::association::BelongsToOf;
use cakedome::dome::{VirtualField, VirtualFuture};
use cakedome::meta::{VirtualFieldMeta, VirtualKind};
use cakedome::policy::ColumnAccess;
use cakedome::registry::Registry;
use chrono::{DateTime, NaiveDate, Utc};
use sea_orm::prelude::Decimal;

mod lines {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "lines")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub product_id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        pub quantity: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod products {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "products")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

type Lines = DefaultDome<lines::Entity>;
type Products = DefaultDome<products::Entity>;

const CAPTION: VirtualField<lines::Entity, String> = VirtualField::new("caption");
const DOUBLED: VirtualField<lines::Entity, i32> = VirtualField::new("doubled");
const NOTE: VirtualField<lines::Entity, Option<String>> = VirtualField::new("note");
const PRODUCT: BelongsToOf<Lines, Products> = BelongsToOf::new("product", lines::Column::ProductId);

fn caption<'a>(_ctx: &'a Context, row: &'a lines::Model) -> VirtualFuture<'a, String> {
    Box::pin(async move { Ok(format!("{} × {}", row.name, row.quantity)) })
}

fn text<'a>(_ctx: &'a Context, _row: &'a lines::Model) -> VirtualFuture<'a, String> {
    Box::pin(async move { Ok(String::new()) })
}

fn lines_with(r: &mut Registry) {
    r.add(Products::new()).conventions();
}

fn meta(r: &Registry) -> &[VirtualFieldMeta] {
    &r.meta_of::<lines::Entity>().unwrap().virtual_fields
}

#[test]
fn virtual_fields_are_registered_in_order_with_their_kind_and_label() {
    const ON: VirtualField<lines::Entity, NaiveDate> = VirtualField::new("on");
    const AT: VirtualField<lines::Entity, Option<DateTime<Utc>>> = VirtualField::new("at");
    const BIG: VirtualField<lines::Entity, i64> = VirtualField::new("big");
    const FLAG: VirtualField<lines::Entity, bool> = VirtualField::new("flag");
    const PRICE: VirtualField<lines::Entity, Decimal> = VirtualField::new("price");
    const RATE: VirtualField<lines::Entity, Option<Decimal>> = VirtualField::new("rate");

    let mut r = Registry::new(&[], &[("doubled", "二倍")]);
    r.add(Lines::new())
        .conventions()
        .virtual_field(CAPTION, |f| f.label("見出し").value(caption))
        .virtual_field(DOUBLED, |f| {
            f.value(|_, row| Box::pin(async move { Ok(row.quantity * 2) }))
        })
        .virtual_field(NOTE, |f| f.value(|_, _| Box::pin(async move { Ok(None) })))
        .virtual_field(ON, |f| {
            f.value(|_, _| {
                Box::pin(async move { Ok(NaiveDate::from_ymd_opt(2026, 1, 2).unwrap()) })
            })
        })
        .virtual_field(AT, |f| f.value(|_, _| Box::pin(async move { Ok(None) })))
        .virtual_field(BIG, |f| {
            f.value(|_, row| Box::pin(async move { Ok(row.id) }))
        })
        .virtual_field(FLAG, |f| f.value(|_, _| Box::pin(async move { Ok(true) })))
        .virtual_field(PRICE, |f| {
            f.decimal(10, 2)
                .value(|_, _| Box::pin(async move { Ok(Decimal::ONE) }))
        })
        .virtual_field(RATE, |f| {
            f.decimal(5, 5)
                .value(|_, _| Box::pin(async move { Ok(None) }))
        });
    r.verify();

    let got: Vec<(&str, &str, VirtualKind, bool)> = meta(&r)
        .iter()
        .map(|v| (v.name, v.label.as_str(), v.kind.clone(), v.nullable))
        .collect();
    assert_eq!(
        got,
        [
            ("caption", "見出し", VirtualKind::String, false),
            ("doubled", "二倍", VirtualKind::Integer, false),
            ("note", "note", VirtualKind::String, true),
            ("on", "on", VirtualKind::Date, false),
            ("at", "at", VirtualKind::DateTime, true),
            ("big", "big", VirtualKind::BigInteger, false),
            ("flag", "flag", VirtualKind::Boolean, false),
            (
                "price",
                "price",
                VirtualKind::Decimal {
                    precision: 10,
                    scale: 2
                },
                false
            ),
            (
                "rate",
                "rate",
                VirtualKind::Decimal {
                    precision: 5,
                    scale: 5
                },
                true
            ),
        ]
    );
    let names: Vec<&str> = meta(&r).iter().map(|v| v.kind.as_str()).collect();
    assert_eq!(
        names,
        [
            "string",
            "integer",
            "string",
            "date",
            "datetime",
            "big_integer",
            "boolean",
            "decimal",
            "decimal"
        ]
    );
    let fields = r.fields_of::<lines::Entity>().unwrap();
    assert!(fields.iter().all(|f| f.name != "caption"));
}

#[test]
fn a_column_or_a_registered_virtual_field_is_the_display_field() {
    let mut r = common::registry();
    r.add(Lines::new())
        .conventions()
        .display_field(CAPTION)
        .virtual_field(CAPTION, |f| f.value(caption));
    r.add(Products::new())
        .conventions()
        .display_field(products::Column::Name);
    r.verify();

    assert_eq!(r.display_field_of::<lines::Entity>(), Some("caption"));
    assert_eq!(r.display_field_of::<products::Entity>(), Some("name"));
}

#[test]
#[should_panic(
    expected = "lines: display field caption is not a column or a registered virtual field"
)]
fn an_unregistered_virtual_display_field_panics_on_verify() {
    let mut r = common::registry();
    r.add(Lines::new()).conventions().display_field(CAPTION);
    r.verify();
}

#[test]
fn column_access_hides_columns_and_virtual_fields_alike() {
    let access = ColumnAccess::<lines::Entity>::all()
        .hide(lines::Column::Name)
        .hide(CAPTION);

    assert!(!access.can_read(lines::Column::Name));
    assert!(!access.can_read(CAPTION));
    assert!(access.can_read(DOUBLED));
    assert!(access.can_read(lines::Column::Quantity));
    assert!(!access.can_read_named("caption"));
    assert!(access.can_read_named("doubled"));
}

#[test]
#[should_panic(expected = "lines: virtual field name _label is reserved")]
fn a_virtual_field_named_label_panics() {
    const BAD: VirtualField<lines::Entity, String> = VirtualField::new("_label");
    let mut r = common::registry();
    r.add(Lines::new()).virtual_field(BAD, |f| f.value(text));
}

#[test]
#[should_panic(expected = "lines: virtual field name _joinData is reserved")]
fn a_virtual_field_named_join_data_panics() {
    const BAD: VirtualField<lines::Entity, String> = VirtualField::new("_joinData");
    let mut r = common::registry();
    r.add(Lines::new()).virtual_field(BAD, |f| f.value(text));
}

#[test]
#[should_panic(expected = "lines: virtual field name name is the same as a column name")]
fn a_virtual_field_named_as_a_column_panics() {
    const BAD: VirtualField<lines::Entity, String> = VirtualField::new("name");
    let mut r = common::registry();
    r.add(Lines::new()).virtual_field(BAD, |f| f.value(text));
}

#[test]
#[should_panic(expected = "lines: virtual field name product is the same as an association name")]
fn a_virtual_field_named_as_an_earlier_association_panics() {
    const BAD: VirtualField<lines::Entity, String> = VirtualField::new("product");
    let mut r = common::registry();
    lines_with(&mut r);
    r.add(Lines::new())
        .association(PRODUCT)
        .virtual_field(BAD, |f| f.value(text));
}

#[test]
#[should_panic(expected = "lines: association name product is the same as a virtual field name")]
fn an_association_named_as_an_earlier_virtual_field_panics() {
    const SHADOW: VirtualField<lines::Entity, String> = VirtualField::new("product");
    let mut r = common::registry();
    lines_with(&mut r);
    r.add(Lines::new())
        .virtual_field(SHADOW, |f| f.value(text))
        .association(PRODUCT);
}

#[test]
#[should_panic(expected = "lines: virtual field name caption is duplicated")]
fn a_virtual_field_registered_twice_panics() {
    let mut r = common::registry();
    r.add(Lines::new())
        .virtual_field(CAPTION, |f| f.value(caption))
        .virtual_field(CAPTION, |f| f.label("別").value(text));
}

#[test]
#[should_panic(expected = "lines: virtual field caption has no value")]
fn a_virtual_field_without_a_value_panics() {
    let mut r = common::registry();
    r.add(Lines::new())
        .virtual_field(CAPTION, |f| f.label("見出し"));
}

#[test]
#[should_panic(expected = "lines: decimal virtual field price needs decimal(precision, scale)")]
fn a_decimal_virtual_field_without_digits_panics() {
    const PRICE: VirtualField<lines::Entity, Decimal> = VirtualField::new("price");
    let mut r = common::registry();
    r.add(Lines::new()).virtual_field(PRICE, |f| {
        f.value(|_, _| Box::pin(async move { Ok(Decimal::ONE) }))
    });
}

#[test]
#[should_panic(expected = "lines: decimal virtual field price has decimal(0, 0)")]
fn a_decimal_virtual_field_without_digits_of_precision_panics() {
    const PRICE: VirtualField<lines::Entity, Decimal> = VirtualField::new("price");
    let mut r = common::registry();
    r.add(Lines::new()).virtual_field(PRICE, |f| {
        f.decimal(0, 0)
            .value(|_, _| Box::pin(async move { Ok(Decimal::ONE) }))
    });
}

#[test]
#[should_panic(expected = "lines: decimal virtual field rate has decimal(5, 6)")]
fn a_decimal_virtual_field_with_a_scale_over_its_precision_panics() {
    const RATE: VirtualField<lines::Entity, Option<Decimal>> = VirtualField::new("rate");
    let mut r = common::registry();
    r.add(Lines::new()).virtual_field(RATE, |f| {
        f.decimal(5, 6)
            .value(|_, _| Box::pin(async move { Ok(None) }))
    });
}

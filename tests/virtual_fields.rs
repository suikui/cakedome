//! Registering virtual fields and naming them beside columns, without a DB.

mod common;

use crate::common::Conventions;
use cakedome::Context;
use cakedome::DefaultDome;
use cakedome::association::BelongsToOf;
use cakedome::dome::{VirtualField, VirtualFieldConfig, VirtualFuture, VirtualType};
use cakedome::meta::VirtualFieldMeta;
use cakedome::policy::ColumnAccess;
use cakedome::registry::Registry;
use chrono::{DateTime, NaiveDate, Utc};
use sea_orm::ColumnType;
use sea_orm::prelude::Decimal;
use sea_orm::sea_query::StringLen;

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

/// Registers one virtual field `value` of the type `T` and returns its column type and whether it
/// is nullable.
fn type_of<T: VirtualType + 'static>(
    config: fn(VirtualFieldConfig<lines::Entity, T>) -> VirtualFieldConfig<lines::Entity, T>,
) -> (ColumnType, bool) {
    let mut r = common::registry();
    r.add(Lines::new())
        .virtual_field(VirtualField::<lines::Entity, T>::new("value"), config);
    let [value] = meta(&r) else {
        panic!("{:?}", meta(&r));
    };
    assert_eq!(value.name, "value");
    (value.column_type.clone(), value.nullable)
}

macro_rules! assert_type {
    ($t:ty, $column_type:expr $(, $digits:ident($p:literal, $s:literal))?) => {
        assert_eq!(
            type_of::<$t>(|f| f$(.$digits($p, $s))?.value(|_, _| unreachable!())),
            ($column_type, false)
        );
        assert_eq!(
            type_of::<Option<$t>>(|f| f$(.$digits($p, $s))?.value(|_, _| unreachable!())),
            ($column_type, true)
        );
    };
}

#[test]
fn the_column_type_of_a_virtual_field_follows_its_value_type() {
    assert_type!(String, ColumnType::String(StringLen::None));
    assert_type!(i32, ColumnType::Integer);
    assert_type!(i64, ColumnType::BigInteger);
    assert_type!(bool, ColumnType::Boolean);
    assert_type!(NaiveDate, ColumnType::Date);
    assert_type!(DateTime<Utc>, ColumnType::TimestampWithTimeZone);
    assert_type!(Decimal, ColumnType::Decimal(Some((10, 2))), decimal(10, 2));
    assert_type!(Decimal, ColumnType::Decimal(Some((5, 5))), decimal(5, 5));
}

#[test]
fn virtual_fields_are_registered_in_order_beside_the_columns() {
    let mut r = common::registry();
    r.add(Lines::new())
        .conventions()
        .virtual_field(CAPTION, |f| f.value(caption))
        .virtual_field(DOUBLED, |f| {
            f.value(|_, row| Box::pin(async move { Ok(row.quantity * 2) }))
        })
        .virtual_field(NOTE, |f| f.value(|_, _| Box::pin(async move { Ok(None) })));
    r.verify();

    let names: Vec<&str> = meta(&r).iter().map(|v| v.name).collect();
    assert_eq!(names, ["caption", "doubled", "note"]);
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
        .virtual_field(CAPTION, |f| f.value(text));
}

#[test]
#[should_panic(expected = "lines: virtual field caption has no value")]
fn a_virtual_field_without_a_value_panics() {
    let mut r = common::registry();
    r.add(Lines::new()).virtual_field(CAPTION, |f| f);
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

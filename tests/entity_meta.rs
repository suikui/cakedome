//! Static entity info (`EntityMeta`), built at registration and independent of the user. No DB.

mod common;

use crate::common::Conventions;
use crate::common::PlainDome;
use cakedome::association::{BelongsToOf, HasManyOf, RelationKind};
use cakedome::meta::Lifecycle;

mod master_colors {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "master_colors")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub code: String,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        pub is_active: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(has_many = "super::items::Entity")]
        Items,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

mod items {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "items")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub title: String,
        pub color_id: i64,
        pub seq: i32,
        pub is_active: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::master_colors::Entity",
            from = "Column::ColorId",
            to = "super::master_colors::Column::Id"
        )]
        Color,
    }

    impl Related<super::master_colors::Entity> for Entity {
        fn to() -> RelationDef {
            Relation::Color.def()
        }
    }

    impl ActiveModelBehavior for ActiveModel {}
}

type Colors = PlainDome<master_colors::Entity>;
type Items = PlainDome<items::Entity>;

#[test]
fn meta_collects_the_static_information_of_an_entity() {
    let mut r = common::registry();
    r.add(PlainDome::<master_colors::Entity>::new())
        .conventions()
        .association(HasManyOf::<Colors, Items>::new(
            "items",
            items::Column::ColorId,
        ));
    r.add(PlainDome::<items::Entity>::new())
        .conventions()
        .association(BelongsToOf::<Items, Colors>::new(
            "color",
            items::Column::ColorId,
        ));
    r.verify();

    let colors = r.meta_of::<master_colors::Entity>().unwrap();
    assert_eq!(colors.name, "master_colors");
    assert_eq!(colors.lifecycle, Lifecycle::HardDelete);
    assert_eq!(colors.relations.len(), 1);
    assert_eq!(colors.relations[0].info().kind, RelationKind::HasMany);
    let names: Vec<&str> = colors.fields.iter().map(|f| f.name).collect();
    assert_eq!(names, ["id", "code", "name", "is_active"]);

    let items = r.meta_of::<items::Entity>().unwrap();
    assert_eq!(
        items.lifecycle,
        Lifecycle::SoftDelete {
            column: "is_active",
            deleted: false
        }
    );
    assert_eq!(items.order_column, Some("seq"));
}

#[test]
fn meta_can_be_looked_up_by_table_name() {
    let mut r = common::registry();
    r.add(PlainDome::<master_colors::Entity>::new())
        .conventions();

    assert_eq!(r.meta("master_colors").unwrap().name, "master_colors");
    assert!(r.meta("items").is_none());
    assert!(r.meta_of::<items::Entity>().is_none());
}

#[test]
fn accessors_read_the_same_meta() {
    let mut r = common::registry();
    r.add(PlainDome::<items::Entity>::new()).conventions();

    let meta = r.meta_of::<items::Entity>().unwrap();
    assert_eq!(
        r.fields_of::<items::Entity>().unwrap(),
        meta.fields.as_slice()
    );
}

struct PrefixedItemsDome {
    prefix: &'static str,
}

impl cakedome::Dome for PrefixedItemsDome {
    type Entity = items::Entity;

    crate::common::can_by_user!();
}

#[test]
fn registered_dome_is_taken_out_by_its_type() {
    let mut r = common::registry();
    r.add(PrefixedItemsDome { prefix: "tenant_" }).conventions();

    let dome = r.dome::<PrefixedItemsDome>().unwrap();
    assert_eq!(
        dome.prefix, "tenant_",
        "keeps the fields it was registered with"
    );
    assert!(
        r.dome::<Items>().is_none(),
        "None when looked up by a different type"
    );
}

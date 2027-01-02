//! belongsTo registration, `seq` for `setting_*`. No DB.

mod common;

use crate::common::Conventions;
use crate::common::PlainDome;
use cakedome::association::{
    BelongsToOf, HasManyOf, ManyToManyOf, RelationInfo, RelationKind, SortOrder,
};
use cakedome::registry::Registry;
use sea_orm::IdenStatic;
use serde_json::json;

fn infos<E: sea_orm::EntityTrait>(r: &Registry) -> Vec<RelationInfo> {
    r.meta_of::<E>()
        .unwrap()
        .relations
        .iter()
        .map(|a| a.info())
        .collect()
}

mod master_colors {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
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

/// Two foreign keys to the same table (master_colors); no `name` column.
mod items {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "items")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub title: String,
        pub color_id: i64,
        pub alt_color_id: Option<i64>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::master_colors::Entity",
            from = "Column::ColorId",
            to = "super::master_colors::Column::Id"
        )]
        Color,
        #[sea_orm(
            belongs_to = "super::master_colors::Entity",
            from = "Column::AltColorId",
            to = "super::master_colors::Column::Id"
        )]
        AltColor,
    }

    /// Needed by the master_colors has_many: with two foreign keys, this points at the primary one.
    impl Related<super::master_colors::Entity> for Entity {
        fn to() -> RelationDef {
            Relation::Color.def()
        }
    }

    impl ActiveModelBehavior for ActiveModel {}
}

mod setting_item_colors {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "setting_item_colors")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub item_id: i64,
        pub color_id: i64,
        pub seq: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::items::Entity",
            from = "Column::ItemId",
            to = "super::items::Column::Id"
        )]
        Item,
        #[sea_orm(
            belongs_to = "super::master_colors::Entity",
            from = "Column::ColorId",
            to = "super::master_colors::Column::Id"
        )]
        Color,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

mod setting_tags {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "setting_tags")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub item_id: i64,
        pub seq: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

type Items = PlainDome<items::Entity>;
type Colors = PlainDome<master_colors::Entity>;
type ItemColors = PlainDome<setting_item_colors::Entity>;

const COLOR: BelongsToOf<Items, Colors> = BelongsToOf::new("color", items::Column::ColorId);
const ALT_COLOR: BelongsToOf<Items, Colors> =
    BelongsToOf::new("alt_color", items::Column::AltColorId);
const ITEMS: HasManyOf<Colors, Items> = HasManyOf::new("items", items::Column::ColorId);
const COLORS: ManyToManyOf<Items, ItemColors, Colors> = ManyToManyOf::new(
    "colors",
    setting_item_colors::Column::ItemId,
    setting_item_colors::Column::ColorId,
);

// ---- seq ----

#[test]
fn seq_is_an_integer_field_defaulting_to_zero() {
    let fields = common::fields::<setting_tags::Entity>();
    let seq = fields.iter().find(|f| f.name == "seq").unwrap();
    assert_eq!(seq.column_type, sea_orm::ColumnType::Integer);
    assert!(!seq.managed);
    assert_eq!(seq.default, Some(json!(0)));
}

fn registry() -> Registry {
    let mut r = common::registry();
    r.add(PlainDome::<master_colors::Entity>::new())
        .conventions();
    r.add(PlainDome::<items::Entity>::new())
        .conventions()
        .association(COLOR)
        .association(ALT_COLOR);
    r
}

#[test]
fn belongs_to_reads_column_and_target_from_relation() {
    let r = registry();
    assert_eq!(
        infos::<items::Entity>(&r),
        [
            RelationInfo {
                name: "color",
                kind: RelationKind::BelongsTo,
                target: "master_colors",
                through: None,
                foreign_key: "color_id",
                target_foreign_key: None,
                binding_key: None,
                target_binding_key: None,
                filtered: false,
                finder: false,
                sort: Vec::new(),
            },
            RelationInfo {
                name: "alt_color",
                kind: RelationKind::BelongsTo,
                target: "master_colors",
                through: None,
                foreign_key: "alt_color_id",
                target_foreign_key: None,
                binding_key: None,
                target_binding_key: None,
                filtered: false,
                finder: false,
                sort: Vec::new(),
            },
        ]
    );
    assert!(
        r.meta_of::<master_colors::Entity>()
            .unwrap()
            .relations
            .is_empty()
    );
    r.verify();
}

#[test]
#[should_panic(expected = "color")]
fn duplicate_relation_name_panics() {
    let mut r = common::registry();
    r.add(PlainDome::<items::Entity>::new())
        .conventions()
        .association(COLOR)
        .association(BelongsToOf::<Items, Colors>::new(
            "color",
            items::Column::AltColorId,
        ));
}

#[test]
#[should_panic(expected = "title")]
fn relation_name_same_as_column_panics() {
    let mut r = common::registry();
    r.add(PlainDome::<items::Entity>::new())
        .conventions()
        .association(BelongsToOf::<Items, Colors>::new(
            "title",
            items::Column::ColorId,
        ));
}

#[test]
#[should_panic(expected = "master_colors")]
fn verify_panics_when_target_is_not_registered() {
    let mut r = common::registry();
    r.add(PlainDome::<items::Entity>::new())
        .conventions()
        .association(COLOR);
    r.verify();
}

// ---- Permissions ----

#[test]
fn has_many_reads_child_column_and_table_from_child_relation() {
    let mut r = common::registry();
    r.add(PlainDome::<master_colors::Entity>::new())
        .conventions()
        .association(ITEMS)
        .association(HasManyOf::<Colors, Items>::new(
            "alt_items",
            items::Column::AltColorId,
        ));
    r.add(PlainDome::<items::Entity>::new()).conventions();

    assert_eq!(
        infos::<master_colors::Entity>(&r),
        [
            RelationInfo {
                name: "items",
                kind: RelationKind::HasMany,
                target: "items",
                through: None,
                foreign_key: "color_id",
                target_foreign_key: None,
                binding_key: None,
                target_binding_key: None,
                filtered: false,
                finder: false,
                sort: Vec::new(),
            },
            RelationInfo {
                name: "alt_items",
                kind: RelationKind::HasMany,
                target: "items",
                through: None,
                foreign_key: "alt_color_id",
                target_foreign_key: None,
                binding_key: None,
                target_binding_key: None,
                filtered: false,
                finder: false,
                sort: Vec::new(),
            },
        ]
    );
    r.verify();
}

#[test]
fn has_many_column_borrows_the_static_column_name() {
    let mut r = common::registry();
    r.add(PlainDome::<master_colors::Entity>::new())
        .conventions()
        .association(ITEMS);

    let info = &infos::<master_colors::Entity>(&r)[0];
    assert_eq!(info.kind, RelationKind::HasMany, "registered as hasMany");
    let column = info.foreign_key;
    assert!(
        std::ptr::eq(column, items::Column::ColorId.as_str()),
        "borrows the child's Column::as_str() string (no new allocation)"
    );
}

#[test]
#[should_panic(expected = "items")]
fn has_many_name_conflicting_with_belongs_to_panics() {
    let mut r = common::registry();
    r.add(PlainDome::<master_colors::Entity>::new())
        .conventions()
        .association(ITEMS)
        .association(HasManyOf::<Colors, Items>::new(
            "items",
            items::Column::AltColorId,
        ));
}

#[test]
#[should_panic(expected = "items")]
fn verify_panics_when_has_many_child_is_not_registered() {
    let mut r = common::registry();
    r.add(PlainDome::<master_colors::Entity>::new())
        .conventions()
        .association(ITEMS);
    r.verify();
}

#[test]
fn many_to_many_reads_columns_and_tables_from_both_relations() {
    let mut r = common::registry();
    r.add(PlainDome::<items::Entity>::new())
        .conventions()
        .association(COLORS);
    r.add(PlainDome::<master_colors::Entity>::new())
        .conventions();
    r.add(PlainDome::<setting_item_colors::Entity>::new())
        .conventions();

    assert_eq!(
        infos::<items::Entity>(&r),
        [RelationInfo {
            name: "colors",
            kind: RelationKind::ManyToMany,
            target: "master_colors",
            through: Some("setting_item_colors"),
            foreign_key: "item_id",
            target_foreign_key: Some("color_id"),
            binding_key: None,
            target_binding_key: None,
            filtered: false,
            finder: false,
            sort: Vec::new(),
        }]
    );
    r.verify();
}

#[test]
#[should_panic(expected = "setting_item_colors")]
fn verify_panics_when_through_table_is_not_registered() {
    let mut r = common::registry();
    r.add(PlainDome::<items::Entity>::new())
        .conventions()
        .association(COLORS);
    r.add(PlainDome::<master_colors::Entity>::new())
        .conventions();
    r.verify();
}

mod labelled {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "labelled")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_name = "_label", column_type = "String(StringLen::N(50))")]
        pub extra: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// `_label` is a name like any other.
#[test]
fn a_column_and_an_association_may_be_named_label() {
    const COLOR: BelongsToOf<Items, Colors> = BelongsToOf::new("_label", items::Column::ColorId);
    const ITEMS: HasManyOf<Colors, Items> = HasManyOf::new("_label", items::Column::ColorId);
    let mut r = common::registry();
    r.add(PlainDome::<labelled::Entity>::new()).conventions();
    r.add(Items::new()).conventions().association(COLOR);
    r.add(Colors::new()).conventions().association(ITEMS);
    r.verify();

    assert!(r.association("items", "_label").is_some());
    let fields = &r.meta_of::<labelled::Entity>().unwrap().fields;
    assert!(fields.iter().any(|f| f.name == "_label"));
}

#[test]
#[should_panic(expected = "association name _label is the same as a column name")]
fn an_association_named_as_a_column_panics() {
    let mut r = common::registry();
    r.add(PlainDome::<labelled::Entity>::new())
        .conventions()
        .association(BelongsToOf::<PlainDome<labelled::Entity>, Colors>::new(
            "_label",
            labelled::Column::Id,
        ));
}

#[test]
#[should_panic(expected = "colors: association name items is duplicated")]
fn an_association_declared_twice_panics() {
    let mut r = common::registry();
    r.add(Colors::new())
        .conventions()
        .association(COLOR_ITEMS)
        .association(COLOR_ITEMS);
}

/// The JSON of a many-to-many target has its join row under this key.
#[test]
#[should_panic(expected = "colors: association name _joinData is reserved")]
fn an_association_named_join_data_panics() {
    const ITEMS: HasManyOf<Colors, Items> = HasManyOf::new("_joinData", items::Column::ColorId);
    let mut r = common::registry();
    r.add(Colors::new()).conventions().association(ITEMS);
}

#[test]
#[should_panic(expected = "colors: association name is empty")]
fn an_association_without_a_name_panics() {
    const ITEMS: HasManyOf<Colors, Items> = HasManyOf::new("", items::Column::ColorId);
    let mut r = common::registry();
    r.add(Colors::new()).conventions().association(ITEMS);
}

/// `contain_path` and the like would read it as two names.
#[test]
#[should_panic(
    expected = "colors: association name my.items has a dot in it, which separates the names of a path"
)]
fn an_association_with_a_dot_in_its_name_panics() {
    const ITEMS: HasManyOf<Colors, Items> = HasManyOf::new("my.items", items::Column::ColorId);
    let mut r = common::registry();
    r.add(Colors::new()).conventions().association(ITEMS);
}

// Associations are declared as constants carrying all relation info. Type mismatches are
// compile errors; these tests cover what a declaration registers.

const COLOR_ITEMS: HasManyOf<Colors, Items> = HasManyOf::new("items", items::Column::ColorId);
const ITEM_COLORS: ManyToManyOf<Items, ItemColors, Colors> = COLORS;

#[test]
fn belongs_to_is_registered_from_a_typed_declaration() {
    let mut r = common::registry();
    r.add(Items::new()).conventions().association(COLOR);

    assert_eq!(
        infos::<items::Entity>(&r),
        [RelationInfo {
            name: "color",
            kind: RelationKind::BelongsTo,
            target: "master_colors",
            through: None,
            foreign_key: "color_id",
            target_foreign_key: None,
            binding_key: None,
            target_binding_key: None,
            filtered: false,
            finder: false,
            sort: Vec::new(),
        }],
        "same as registering by string name"
    );
}

#[test]
fn has_many_is_registered_from_a_typed_declaration() {
    let mut r = common::registry();
    r.add(Colors::new()).conventions().association(COLOR_ITEMS);

    assert_eq!(
        infos::<master_colors::Entity>(&r),
        [RelationInfo {
            name: "items",
            kind: RelationKind::HasMany,
            target: "items",
            through: None,
            foreign_key: "color_id",
            target_foreign_key: None,
            binding_key: None,
            target_binding_key: None,
            filtered: false,
            finder: false,
            sort: Vec::new(),
        }]
    );
}

#[test]
fn many_to_many_is_registered_from_a_typed_declaration() {
    let mut r = common::registry();
    r.add(Items::new()).conventions().association(ITEM_COLORS);

    assert_eq!(
        infos::<items::Entity>(&r),
        [RelationInfo {
            name: "colors",
            kind: RelationKind::ManyToMany,
            target: "master_colors",
            through: Some("setting_item_colors"),
            foreign_key: "item_id",
            target_foreign_key: Some("color_id"),
            binding_key: None,
            target_binding_key: None,
            filtered: false,
            finder: false,
            sort: Vec::new(),
        }]
    );
}

fn only_first_color() -> sea_orm::Condition {
    sea_orm::Condition::all().add(sea_orm::ColumnTrait::eq(&items::Column::ColorId, 1))
}

#[test]
fn has_many_declaration_keeps_its_filter_and_sort() {
    const FILTERED: HasManyOf<Colors, Items> = ITEMS
        .filter(only_first_color)
        .sort(&[(items::Column::Id, SortOrder::Desc)]);
    let mut r = common::registry();
    r.add(Colors::new()).conventions().association(FILTERED);

    let info = &infos::<master_colors::Entity>(&r)[0];
    assert_eq!(info.kind, RelationKind::HasMany, "registered as hasMany");
    assert!(info.filtered, "has a condition builder");
    assert_eq!(
        info.sort,
        [("id", SortOrder::Desc)],
        "sort is held by column name"
    );
}

#[test]
fn many_to_many_declaration_keeps_its_filter_and_sort() {
    fn active() -> sea_orm::Condition {
        sea_orm::Condition::all().add(sea_orm::ColumnTrait::eq(
            &master_colors::Column::IsActive,
            true,
        ))
    }
    const FILTERED: ManyToManyOf<Items, ItemColors, Colors> = COLORS
        .filter(active)
        .sort(&[(master_colors::Column::Code, SortOrder::Asc)]);
    let mut r = common::registry();
    r.add(Items::new()).conventions().association(FILTERED);

    let info = &infos::<items::Entity>(&r)[0];
    assert_eq!(
        info.kind,
        RelationKind::ManyToMany,
        "registered as many-to-many"
    );
    assert!(info.filtered, "has a condition builder");
    assert_eq!(
        info.sort,
        [("code", SortOrder::Asc)],
        "sort uses the target's column name"
    );
}

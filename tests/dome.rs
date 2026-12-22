//! A `Dome` defines one Entity; `ctx.repo::<D>()` returns the `Repo` that reads and writes its rows.

mod common;

use std::sync::Arc;

use cakedome::Context;
use cakedome::association::BelongsToOf;
use cakedome::dome::{DefaultDome, Dome, DomeConfig, FieldConfig};
use cakedome::layer;
use cakedome::policy::{Action, BasicIdentity, entity_permission};
use cakedome::repo::Repo;
use serde_json::json;

mod colors {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "colors")]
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

mod items {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "items")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub color_id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

type Colors = DefaultDome<colors::Entity>;

struct ItemsDome {
    prefix: &'static str,
}

impl ItemsDome {
    const COLOR: BelongsToOf<Self, Colors> = BelongsToOf::new("color", items::Column::ColorId);
}

impl Dome for ItemsDome {
    type Entity = items::Entity;

    fn dome_name() -> &'static str {
        "tenant_items"
    }

    fn initialize(t: DomeConfig<'_, items::Entity>) -> DomeConfig<'_, items::Entity> {
        t.field(items::Column::Name, |f: FieldConfig| {
            f.default(json!("無名"))
        })
        .association(Self::COLOR)
    }
}

/// A second Dome of `colors`, never registered.
struct OtherColors;

impl Dome for OtherColors {
    type Entity = colors::Entity;
}

/// Takes the name `colors` for another Entity.
struct ItemsNamedColors;

impl Dome for ItemsNamedColors {
    type Entity = items::Entity;

    fn dome_name() -> &'static str {
        "colors"
    }
}

fn entry<D: Dome>(ctx: &Context) -> Repo<'_, D> {
    ctx.repo::<D>()
}

#[test]
fn the_entry_of_a_dome_is_a_repo() {
    let ctx = common::context(BasicIdentity::system());
    let _: Repo<'_, ItemsDome> = entry::<ItemsDome>(&ctx);
    let _: cakedome::Repo<'_, Colors> = ctx.repo::<Colors>();
}

#[test]
fn the_crate_root_names_dome_default_dome_and_repo() {
    fn bound<D: cakedome::Dome>() -> &'static str {
        D::dome_name()
    }
    assert_eq!(bound::<cakedome::DefaultDome<colors::Entity>>(), "colors");
    let _ = std::any::type_name::<cakedome::Repo<'static, ItemsDome>>();
}

#[test]
fn dome_name_defaults_to_the_table_name() {
    assert_eq!(Colors::dome_name(), "colors");
    assert_eq!(ItemsDome::dome_name(), "tenant_items");
    assert_eq!(
        entity_permission::<ItemsDome>(Action::View),
        "entity.tenant_items.view"
    );
}

#[test]
fn the_registry_returns_the_registered_dome() {
    let mut r = common::registry();
    r.add(Colors::new());
    r.add(ItemsDome { prefix: "tenant_" });

    let dome: Arc<ItemsDome> = r.dome::<ItemsDome>().unwrap();
    assert_eq!(
        dome.prefix, "tenant_",
        "keeps the fields it was registered with"
    );
    assert!(
        r.dome::<DefaultDome<items::Entity>>().is_none(),
        "None when looked up by a different type"
    );
}

#[test]
fn layer_dome_of_returns_the_registered_instance() {
    let mut r = common::registry();
    let config: DomeConfig<'_, items::Entity> = r.add(ItemsDome { prefix: "tenant_" });
    let dome: Arc<ItemsDome> = layer::dome_of::<ItemsDome>(&config);
    assert_eq!(dome.prefix, "tenant_");
}

#[test]
fn initialize_configures_fields_with_field_config() {
    let mut r = common::registry();
    r.add(Colors::new());
    r.add(ItemsDome { prefix: "" });
    let meta = r.meta_of::<items::Entity>().unwrap();
    assert_eq!(meta.name, "tenant_items");
    let name = meta.fields.iter().find(|f| f.name == "name").unwrap();
    assert_eq!(name.default, Some(json!("無名")));
}

#[test]
#[should_panic(expected = "a Dome with the same name is registered twice: colors")]
fn registering_two_domes_with_the_same_name_panics() {
    let mut r = common::registry();
    r.add(Colors::new());
    r.add(ItemsNamedColors);
}

#[test]
#[should_panic(expected = "differs from the registered Dome type")]
fn verify_panics_when_a_declared_dome_is_not_the_registered_one() {
    const COLOR: BelongsToOf<DefaultDome<items::Entity>, OtherColors> =
        BelongsToOf::new("color", items::Column::ColorId);
    let mut r = common::registry();
    r.add(Colors::new());
    r.add(DefaultDome::<items::Entity>::new())
        .association(COLOR);
    r.verify();
}

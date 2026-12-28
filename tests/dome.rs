//! A `Dome` defines one Entity; `ctx.repo::<D>()` returns the `Repo` that reads and writes its rows.

mod common;

use crate::common::{PlainDome, User};
use std::sync::Arc;

use cakedome::Context;
use cakedome::association::BelongsToOf;
use cakedome::dome::{Dome, DomeConfig};
use cakedome::repo::Repo;
use serde_json::json;

mod colors {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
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
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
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

type Colors = PlainDome<colors::Entity>;

struct ItemsDome {
    prefix: &'static str,
}

impl ItemsDome {
    const COLOR: BelongsToOf<Self, Colors> = BelongsToOf::new("color", items::Column::ColorId);
}

impl Dome for ItemsDome {
    type Entity = items::Entity;

    crate::common::can_by_user!();

    fn dome_name() -> &'static str {
        "tenant_items"
    }

    fn initialize(t: DomeConfig<'_, items::Entity>) -> DomeConfig<'_, items::Entity> {
        t.default(items::Column::Name, json!("無名"))
            .association(Self::COLOR)
    }
}

fn entry<D: Dome>(ctx: &Context) -> Repo<'_, D> {
    ctx.repo::<D>()
}

#[test]
fn the_entry_of_a_dome_is_a_repo() {
    let ctx = common::context(User::system());
    let _: Repo<'_, ItemsDome> = entry::<ItemsDome>(&ctx);
    let _: cakedome::Repo<'_, Colors> = ctx.repo::<Colors>();
}

#[test]
fn the_crate_root_names_dome_and_repo() {
    fn bound<D: cakedome::Dome>() -> &'static str {
        D::dome_name()
    }
    assert_eq!(bound::<PlainDome<colors::Entity>>(), "colors");
    let _ = std::any::type_name::<cakedome::Repo<'static, ItemsDome>>();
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
        r.dome::<PlainDome<items::Entity>>().is_none(),
        "None when looked up by a different type"
    );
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

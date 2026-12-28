//! Branches and public functions that no other test reaches, without a DB: `Debug` output and a
//! decimal that does not parse.

mod common;

use crate::common::Conventions;
use crate::common::PlainDome;

use cakedome::association::{BelongsToOf, HasManyOf, HasOneOf, ManyToManyOf};
use cakedome::policy::ColumnAccess;
use cakedome::registry::EntityMeta;
use serde_json::json;

mod wide {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "wides")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub owner_id: i64,
        #[sea_orm(column_type = "Decimal(Some((40, 0)))")]
        pub amount: Decimal,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod owners {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "owners")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

type Wides = PlainDome<wide::Entity>;
type Owners = PlainDome<owners::Entity>;

#[test]
fn debug_output_names_each_declaration() {
    const OWNER: BelongsToOf<Wides, Owners> = BelongsToOf::new("owner", wide::Column::OwnerId);
    const WIDES: HasManyOf<Owners, Wides> = HasManyOf::new("wides", wide::Column::OwnerId);
    const ONE: HasOneOf<Owners, Wides> = HasOneOf::new("one", wide::Column::OwnerId);
    const LINKS: ManyToManyOf<Owners, Wides, Wides> =
        ManyToManyOf::new("links", wide::Column::OwnerId, wide::Column::Id);

    let belongs = format!("{OWNER:?}");
    assert!(
        belongs.starts_with("BelongsToOf") && belongs.contains("owner_id"),
        "{belongs}"
    );
    let many = format!("{WIDES:?}");
    assert!(
        many.starts_with("HasManyOf") && many.contains("wides"),
        "{many}"
    );
    let one = format!("{ONE:?}");
    assert!(one.starts_with("HasOneOf") && one.contains("one"), "{one}");
    let through = format!("{LINKS:?}");
    assert!(
        through.starts_with("ManyToManyOf") && through.contains("through"),
        "{through}"
    );
}

#[test]
fn column_access_and_entity_meta_can_be_printed_and_cloned() {
    let access = ColumnAccess::<wide::Entity>::all().hide(wide::Column::Amount);
    let copy = access.clone();
    assert!(!copy.can_read(wide::Column::Amount));
    assert!(format!("{access:?}").starts_with("ColumnAccess"));

    let mut r = common::registry();
    r.add(Wides::new()).conventions();
    let meta: &EntityMeta = r.meta("wides").unwrap();
    assert!(format!("{meta:?}").contains("wides"));
}

#[test]
fn a_decimal_that_the_type_cannot_hold_is_a_type_error() {
    let amount_of = |amount: String| {
        let registry = common::registry_of::<wide::Entity>();
        common::patch::<Wides>(registry, Some(1), json!({"amount": amount}))
    };

    // Within the column's precision (40) but beyond what `Decimal` can hold.
    let errors = amount_of("1".repeat(35)).unwrap_err();
    assert_eq!(errors.0["amount"][0].code, "type");
    assert!(amount_of("12345".to_string()).is_ok());
}

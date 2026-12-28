//! Table settings: cakedome acts only on what the Dome sets, not on column names. Verified with
//! other column names (`inserted_at`, `alive`, `position`...). No DB.

mod common;

use crate::common::{PlainDome, panic_message};
use cakedome::dome::DomeConfig;
use cakedome::meta::{FieldMeta, Lifecycle};
use cakedome::registry::{EntityMeta, Registry};
use serde_json::json;

mod widgets {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "widgets")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub title: String,
        pub position: i32,
        pub alive: bool,
        pub inserted_at: DateTimeUtc,
        pub updated_at: DateTimeUtc,
        #[sea_orm(nullable)]
        pub retired_at: DateTimeUtc,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// The app's shared settings with other column names: `alive` is the soft-delete flag, `position`
/// the sort order.
fn odd(t: DomeConfig<'_, widgets::Entity>) -> DomeConfig<'_, widgets::Entity> {
    t.soft_deleted_when_false(widgets::Column::Alive)
        .created_column(widgets::Column::InsertedAt)
        .modified_column(widgets::Column::UpdatedAt)
        .order_column(widgets::Column::Position)
        .default(widgets::Column::Position, json!(1))
}

fn registry() -> Registry {
    Registry::new()
}

/// The meta of `widgets` registered with `f` applied after `add`.
fn meta_with(
    f: impl FnOnce(DomeConfig<'_, widgets::Entity>) -> DomeConfig<'_, widgets::Entity>,
) -> EntityMeta {
    let mut r = registry();
    f(r.add(PlainDome::<widgets::Entity>::new()));
    r.verify();
    r.meta_of::<widgets::Entity>().unwrap().clone()
}

fn field<'a>(fields: &'a [FieldMeta], name: &str) -> &'a FieldMeta {
    fields.iter().find(|f| f.name == name).unwrap()
}

#[test]
fn the_settings_are_kept_in_the_meta() {
    let meta = meta_with(odd);
    assert_eq!(
        meta.lifecycle,
        Lifecycle::SoftDelete {
            column: "alive",
            deleted: false
        }
    );
    assert_eq!(meta.created_column, Some("inserted_at"));
    assert_eq!(meta.modified_column, Some("updated_at"));
    assert_eq!(meta.order_column, Some("position"));
    assert_eq!(field(&meta.fields, "position").default, Some(json!(1)));
    assert!(meta.uniques.is_empty());
}

#[test]
fn fields_follow_the_settings() {
    let meta = meta_with(odd);
    let fs = &meta.fields;

    for name in ["inserted_at", "updated_at"] {
        let f = field(fs, name);
        assert!(f.managed, "{name}");
    }
    assert!(field(fs, "alive").managed);
    assert_eq!(field(fs, "position").default, Some(json!(1)));
    let title = field(fs, "title");
    assert!(!title.managed && title.default.is_none());
}

#[test]
fn a_dome_without_settings_has_no_managed_fields() {
    let meta = meta_with(|t| t);

    assert_eq!(meta.fields.len(), 7);
    assert!(
        meta.fields
            .iter()
            .all(|f| !f.managed && !f.hidden && f.default.is_none())
    );
    assert_eq!(meta.lifecycle, Lifecycle::HardDelete);
}

#[test]
fn the_registry_keeps_the_settings_of_registered_entities_only() {
    let mut r = registry();
    assert!(r.meta_of::<widgets::Entity>().is_none());

    odd(r.add(PlainDome::<widgets::Entity>::new()));
    assert_eq!(
        r.meta_of::<widgets::Entity>().unwrap().lifecycle,
        Lifecycle::SoftDelete {
            column: "alive",
            deleted: false
        }
    );
    let fs = &r.meta_of::<widgets::Entity>().unwrap().fields;
    assert!(field(fs, "alive").managed);
}

#[test]
fn hard_delete_turns_the_flag_into_a_normal_field() {
    let meta = meta_with(|t| odd(t).hard_delete());

    assert_eq!(meta.lifecycle, Lifecycle::HardDelete);
    let alive = field(&meta.fields, "alive");
    assert!(!alive.managed, "becomes a normal field");
    assert!(
        field(&meta.fields, "inserted_at").managed,
        "other settings remain"
    );
}

#[test]
fn setting_a_role_again_keeps_explicit_settings() {
    let meta = meta_with(|t| {
        odd(t)
            .default(widgets::Column::Title, json!("題"))
            .default(widgets::Column::Position, json!(5))
            .soft_deleted_when_false(widgets::Column::Alive)
            .order_column(widgets::Column::Position)
    });

    assert_eq!(field(&meta.fields, "title").default, Some(json!("題")));
    assert_eq!(
        field(&meta.fields, "position").default,
        Some(json!(5)),
        "the explicit default is not replaced"
    );
}

#[test]
fn typed_settings_set_the_managed_columns() {
    let meta = meta_with(|t| {
        t.hard_delete()
            .soft_deleted_when_false(widgets::Column::Alive)
            .created_column(widgets::Column::UpdatedAt)
            .modified_column(widgets::Column::InsertedAt)
            .order_column(widgets::Column::Position)
    });

    assert_eq!(
        meta.lifecycle,
        Lifecycle::SoftDelete {
            column: "alive",
            deleted: false
        }
    );
    assert_eq!(meta.created_column, Some("updated_at"));
    assert_eq!(meta.modified_column, Some("inserted_at"));
    assert_eq!(meta.order_column, Some("position"));
    for name in ["alive", "inserted_at", "updated_at"] {
        assert!(field(&meta.fields, name).managed, "{name}");
    }
}

#[test]
fn overriding_one_column_keeps_the_rest_and_explicit_settings() {
    let meta = meta_with(|t| {
        odd(t)
            .default(widgets::Column::Title, json!("題"))
            .default(widgets::Column::Position, json!(5))
            .unique([widgets::Column::Title])
            .modified_column(widgets::Column::RetiredAt)
    });

    assert_eq!(
        meta.lifecycle,
        Lifecycle::SoftDelete {
            column: "alive",
            deleted: false
        }
    );
    assert_eq!(meta.created_column, Some("inserted_at"));
    assert_eq!(meta.modified_column, Some("retired_at"));
    assert_eq!(meta.order_column, Some("position"));
    assert_eq!(meta.uniques, vec![vec!["title"]]);
    assert_eq!(field(&meta.fields, "title").default, Some(json!("題")));
    assert_eq!(field(&meta.fields, "position").default, Some(json!(5)));
}

#[test]
fn hard_delete_after_soft_delete_clears_the_flag() {
    let meta = meta_with(|t| {
        t.soft_deleted_when_false(widgets::Column::Alive)
            .hard_delete()
    });

    assert_eq!(meta.lifecycle, Lifecycle::HardDelete);
    assert!(!field(&meta.fields, "alive").managed);
}

#[test]
fn the_later_setting_of_a_column_wins() {
    let meta = meta_with(|t| {
        t.modified_column(widgets::Column::InsertedAt)
            .created_column(widgets::Column::InsertedAt)
            .modified_column(widgets::Column::UpdatedAt)
            .order_column(widgets::Column::Position)
    });

    assert_eq!(meta.modified_column, Some("updated_at"));
}

/// An update would otherwise change the creation time, or delete the row.
#[test]
fn one_column_for_two_of_the_managed_times_panics() {
    use widgets::Column::{InsertedAt, RetiredAt};
    type Settings = fn(DomeConfig<'_, widgets::Entity>) -> DomeConfig<'_, widgets::Entity>;
    let cases: [(Settings, &str); 4] = [
        (
            |t| t.created_column(InsertedAt).modified_column(InsertedAt),
            "widgets: column inserted_at cannot be both the created and the modified column",
        ),
        (
            |t| t.soft_deleted_at(RetiredAt).modified_column(RetiredAt),
            "widgets: column retired_at cannot be both the modified and the soft delete column",
        ),
        (
            |t| t.modified_column(RetiredAt).soft_deleted_at(RetiredAt),
            "widgets: column retired_at cannot be both the modified and the soft delete column",
        ),
        (
            |t| t.created_column(RetiredAt).soft_deleted_at(RetiredAt),
            "widgets: column retired_at cannot be both the created and the soft delete column",
        ),
    ];
    for (settings, message) in cases {
        let panic = panic_message(|| drop(meta_with(settings)));
        assert_eq!(panic, message);
    }
}

#[test]
fn the_order_column_can_be_a_managed_time() {
    let meta = meta_with(|t| {
        t.created_column(widgets::Column::InsertedAt)
            .order_column(widgets::Column::InsertedAt)
    });

    assert_eq!(meta.created_column, meta.order_column);
}

#[test]
#[should_panic(expected = "widgets: the flag column title must be Boolean")]
fn a_flag_column_of_another_type_panics() {
    meta_with(|t| t.soft_deleted_when_false(widgets::Column::Title));
}

#[test]
#[should_panic(
    expected = "widgets: the soft delete column alive must be DateTime or NaiveDateTime"
)]
fn a_time_of_the_delete_of_another_type_panics() {
    meta_with(|t| t.soft_deleted_at(widgets::Column::Alive));
}

#[test]
#[should_panic(expected = "widgets: the soft delete column inserted_at must allow NULL")]
fn a_time_of_the_delete_that_allows_no_null_panics() {
    meta_with(|t| t.soft_deleted_at(widgets::Column::InsertedAt));
}

#[test]
#[should_panic(
    expected = "widgets: the soft delete column retired_at must be an Option in the Model"
)]
fn a_time_of_the_delete_that_holds_no_null_in_rust_panics() {
    meta_with(|t| t.soft_deleted_at(widgets::Column::RetiredAt));
}

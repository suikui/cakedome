//! Table settings: cakedome acts only on what the Dome sets, not on column names. Verified with
//! other column names (`inserted_at`, `alive`, `position`...). No DB.

use cakedome::DefaultDome;
use cakedome::dome::DomeConfig;
use cakedome::meta::{FieldMeta, Lifecycle, default_order, fields_of};
use cakedome::registry::{EntityMeta, Registry};
use sea_orm::{IdenStatic, Order};
use serde_json::json;

mod widgets {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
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
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// The app's shared settings with other column names: `alive` is the soft-delete flag, `position`
/// the sort order.
fn odd(t: DomeConfig<'_, widgets::Entity>) -> DomeConfig<'_, widgets::Entity> {
    t.soft_delete(widgets::Column::Alive)
        .created_column(widgets::Column::InsertedAt)
        .modified_column(widgets::Column::UpdatedAt)
        .order_column(widgets::Column::Position)
        .default(widgets::Column::Position, json!(1))
}

/// `odd` with `title` as the display field.
fn titled(t: DomeConfig<'_, widgets::Entity>) -> DomeConfig<'_, widgets::Entity> {
    odd(t).display_field(widgets::Column::Title)
}

fn registry() -> Registry {
    Registry::new(&[], &[])
}

/// The meta of `widgets` registered with `f` applied after `add`.
fn meta_with(
    f: impl FnOnce(DomeConfig<'_, widgets::Entity>) -> DomeConfig<'_, widgets::Entity>,
) -> EntityMeta {
    let mut r = registry();
    f(r.add(DefaultDome::<widgets::Entity>::new()));
    r.verify();
    r.meta_of::<widgets::Entity>().unwrap().clone()
}

fn field<'a>(fields: &'a [FieldMeta], name: &str) -> &'a FieldMeta {
    fields.iter().find(|f| f.name == name).unwrap()
}

#[test]
fn the_settings_are_kept_in_the_meta() {
    let meta = meta_with(odd);
    assert_eq!(meta.lifecycle, Lifecycle::SoftDelete("alive"));
    assert_eq!(meta.created_column, Some("inserted_at"));
    assert_eq!(meta.modified_column, Some("updated_at"));
    assert_eq!(meta.order_column, Some("position"));
    assert_eq!(field(&meta.fields, "position").default, Some(json!(1)));
    assert!(meta.uniques.is_empty());
    assert!(meta.warn_duplicates.is_empty());
}

#[test]
fn fields_follow_the_settings() {
    let meta = meta_with(odd);
    let fs = &meta.fields;

    for name in ["inserted_at", "updated_at"] {
        let f = field(fs, name);
        assert!(f.managed && !f.internal, "{name}");
    }
    let alive = field(fs, "alive");
    assert!(alive.managed && alive.internal);
    assert_eq!(field(fs, "position").default, Some(json!(1)));
    let title = field(fs, "title");
    assert!(!title.managed && !title.internal && title.default.is_none());
}

#[test]
fn a_dome_without_settings_has_no_managed_fields() {
    let fs = fields_of::<widgets::Entity>();

    assert!(
        fs.iter()
            .all(|f| !f.managed && !f.internal && f.default.is_none())
    );
    let meta = meta_with(|t| t);
    assert_eq!(meta.fields, fs);
    assert_eq!(meta.lifecycle, Lifecycle::HardDelete);
}

#[test]
fn default_order_uses_the_order_column() {
    let order: Vec<(&str, bool)> = default_order::<widgets::Entity>(&meta_with(odd))
        .into_iter()
        .map(|(c, o)| (c.as_str(), matches!(o, Order::Asc)))
        .collect();
    assert_eq!(order, [("position", true), ("id", true)]);

    let plain: Vec<&str> = default_order::<widgets::Entity>(&meta_with(|t| t))
        .into_iter()
        .map(|(c, _)| c.as_str())
        .collect();
    assert_eq!(plain, ["id"]);
}

#[test]
fn the_registry_keeps_the_settings_of_registered_entities_only() {
    let mut r = registry();
    assert!(r.meta_of::<widgets::Entity>().is_none());

    odd(r.add(DefaultDome::<widgets::Entity>::new()));
    assert_eq!(
        r.meta_of::<widgets::Entity>().unwrap().lifecycle,
        Lifecycle::SoftDelete("alive")
    );
    let fs = r.fields_of::<widgets::Entity>().unwrap();
    assert!(field(fs, "alive").internal);
}

#[test]
fn hard_delete_turns_the_flag_into_a_normal_field() {
    let meta = meta_with(|t| odd(t).hard_delete());

    assert_eq!(meta.lifecycle, Lifecycle::HardDelete);
    let alive = field(&meta.fields, "alive");
    assert!(!alive.managed && !alive.internal, "becomes a normal field");
    assert!(
        field(&meta.fields, "inserted_at").managed,
        "other settings remain"
    );
}

#[test]
fn setting_a_role_again_keeps_explicit_settings() {
    let meta = meta_with(|t| {
        odd(t)
            .labels([(widgets::Column::Title, "題")])
            .default(widgets::Column::Position, json!(5))
            .soft_delete(widgets::Column::Alive)
            .order_column(widgets::Column::Position)
    });

    assert_eq!(field(&meta.fields, "title").label, "題");
    assert_eq!(
        field(&meta.fields, "position").default,
        Some(json!(5)),
        "the explicit default is not replaced"
    );
}

#[test]
fn display_field_defaults_to_the_primary_key() {
    let meta = meta_with(odd);

    assert_eq!(
        meta.display_field, "id",
        "primary key unless the Dome sets one, even with a title column"
    );
}

#[test]
fn setting_the_lifecycle_does_not_change_the_display_field() {
    let meta = meta_with(|t| odd(t).display_field(widgets::Column::Title).hard_delete());
    assert_eq!(meta.display_field, "title");

    assert_eq!(meta_with(|t| odd(t).hard_delete()).display_field, "id");
}

#[test]
fn shared_settings_choose_the_display_field() {
    assert_eq!(meta_with(titled).display_field, "title");
}

#[test]
fn a_later_display_field_overrides_the_shared_one() {
    let meta = meta_with(|t| titled(t).display_field(widgets::Column::Id));
    assert_eq!(meta.display_field, "id");
}

#[test]
fn setting_the_lifecycle_keeps_the_shared_display_field() {
    assert_eq!(
        meta_with(|t| titled(t).hard_delete()).display_field,
        "title"
    );
}

#[test]
fn typed_settings_set_the_managed_columns() {
    let meta = meta_with(|t| {
        t.hard_delete()
            .activatable(widgets::Column::Alive)
            .created_column(widgets::Column::UpdatedAt)
            .modified_column(widgets::Column::InsertedAt)
            .order_column(widgets::Column::Position)
    });

    assert_eq!(meta.lifecycle, Lifecycle::Activatable("alive"));
    assert_eq!(meta.created_column, Some("updated_at"));
    assert_eq!(meta.modified_column, Some("inserted_at"));
    assert_eq!(meta.order_column, Some("position"));
    let alive = field(&meta.fields, "alive");
    assert!(!alive.managed && !alive.internal);
    for name in ["inserted_at", "updated_at"] {
        assert!(field(&meta.fields, name).managed, "{name}");
    }
}

#[test]
fn overriding_one_column_keeps_the_rest_and_explicit_settings() {
    let meta = meta_with(|t| {
        odd(t)
            .labels([(widgets::Column::Title, "題")])
            .default(widgets::Column::Position, json!(5))
            .unique([widgets::Column::Title])
            .modified_column(widgets::Column::InsertedAt)
    });

    assert_eq!(meta.lifecycle, Lifecycle::SoftDelete("alive"));
    assert_eq!(meta.created_column, Some("inserted_at"));
    assert_eq!(meta.modified_column, Some("inserted_at"));
    assert_eq!(meta.order_column, Some("position"));
    assert_eq!(meta.uniques, vec![vec!["title"]]);
    assert_eq!(field(&meta.fields, "title").label, "題");
    assert_eq!(field(&meta.fields, "position").default, Some(json!(5)));
}

#[test]
fn hard_delete_after_soft_delete_clears_the_flag() {
    let meta = meta_with(|t| t.soft_delete(widgets::Column::Alive).hard_delete());

    assert_eq!(meta.lifecycle, Lifecycle::HardDelete);
    let alive = field(&meta.fields, "alive");
    assert!(!alive.managed && !alive.internal);
}

#[test]
fn the_later_setting_of_a_column_wins() {
    let meta = meta_with(|t| {
        t.modified_column(widgets::Column::InsertedAt)
            .modified_column(widgets::Column::UpdatedAt)
            .order_column(widgets::Column::Position)
    });

    assert_eq!(meta.modified_column, Some("updated_at"));
}

#[test]
#[should_panic(expected = "widgets: the flag column title must be Boolean")]
fn a_flag_column_of_another_type_panics() {
    meta_with(|t| t.activatable(widgets::Column::Title));
}

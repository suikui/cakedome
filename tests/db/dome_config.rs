//! Table settings come only from the Dome: nothing is guessed from table or column names, the last
//! setting of a role wins, and an unregistered Dome cannot read or write.

use cakedome::dome::{DefaultDome, DomeConfig};
use cakedome::meta::Lifecycle;
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::{EntityTrait, PaginatorTrait};
use serde_json::json;

use crate::entities::{customers, master_tags};
use crate::support::{context, db, identity, insert_customer, insert_tag, system_context};

type Tags = DefaultDome<master_tags::Entity>;

fn bare() -> Registry {
    Registry::new(&[], &[])
}

fn tags_with(
    f: impl FnOnce(DomeConfig<'_, master_tags::Entity>) -> DomeConfig<'_, master_tags::Entity>,
) -> Registry {
    let mut r = bare();
    f(r.add(Tags::new()));
    r.verify();
    r
}

fn lifecycle(
    f: impl FnOnce(DomeConfig<'_, master_tags::Entity>) -> DomeConfig<'_, master_tags::Entity>,
) -> Lifecycle {
    tags_with(f)
        .meta_of::<master_tags::Entity>()
        .unwrap()
        .lifecycle
}

fn new_tag(code: &str) -> master_tags::ActiveModel {
    master_tags::ActiveModel {
        code: Set(code.to_string()),
        name: Set(code.to_string()),
        is_active: Set(true),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_dome_without_settings_manages_no_column_by_its_name() {
    let db = db().await;
    let mut r = bare();
    r.add(Tags::new());
    r.add(DefaultDome::<customers::Entity>::new());
    r.verify();
    let tags = r.meta_of::<master_tags::Entity>().unwrap();
    assert_eq!(tags.lifecycle, Lifecycle::HardDelete);
    assert!(tags.uniques.is_empty());
    assert!(tags.warn_duplicates.is_empty());
    let meta = r.meta_of::<customers::Entity>().unwrap();
    assert_eq!(
        (meta.created_column, meta.modified_column, meta.order_column),
        (None, None, None)
    );
    let ctx = context(&db, identity(&["*"]), r);

    let customer = insert_customer(&db, "顧客", true).await;
    let saved = ctx
        .repo::<DefaultDome<customers::Entity>>()
        .save(customers::ActiveModel {
            id: Unchanged(customer.id),
            name: Set("改名".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        (saved.created, saved.modified),
        (customer.created, customer.modified)
    );

    let inactive = insert_tag(&db, "old", false).await;
    let tags = ctx.repo::<Tags>();
    assert!(!tags.get(inactive.id).await.unwrap().is_active);
    tags.delete(inactive.id).await.unwrap();
    assert_eq!(
        master_tags::Entity::find_by_id(inactive.id)
            .one(&*db)
            .await
            .unwrap(),
        None
    );
}

#[test]
fn the_last_lifecycle_wins() {
    use master_tags::Column::IsActive;
    assert_eq!(
        lifecycle(|t| t.soft_delete(IsActive).hard_delete()),
        Lifecycle::HardDelete
    );
    assert_eq!(
        lifecycle(|t| t.hard_delete().soft_delete(IsActive)),
        Lifecycle::SoftDelete("is_active")
    );
    assert_eq!(
        lifecycle(|t| t.soft_delete(IsActive).activatable(IsActive)),
        Lifecycle::Activatable("is_active")
    );
}

#[tokio::test]
async fn hard_delete_after_soft_delete_leaves_no_flag_behind() {
    let db = db().await;
    let r = tags_with(|t| t.soft_delete(master_tags::Column::IsActive).hard_delete());
    let field = |name: &str| {
        r.meta_of::<master_tags::Entity>()
            .unwrap()
            .fields
            .iter()
            .find(|f| f.name == name)
            .cloned()
            .unwrap()
    };
    let flag = field("is_active");
    assert!(!flag.managed && !flag.internal);
    let ctx = context(&db, identity(&["*"]), r);
    let inactive = insert_tag(&db, "old", false).await;
    let tags = ctx.repo::<Tags>();

    assert_eq!(tags.find().all().await.unwrap().len(), 1);
    tags.delete(inactive.id).await.unwrap();
    assert_eq!(master_tags::Entity::find().count(&*db).await.unwrap(), 0);
}

#[test]
fn settings_keep_labels_defaults_and_checks_in_any_order() {
    use master_tags::Column::{Code, IsActive, Name};
    let first = tags_with(|t| {
        t.field(Name, |f| f.label("品名").default(json!("無名")))
            .unique([Code])
            .warn_duplicate([Name])
            .soft_delete(IsActive)
    });
    let second = tags_with(|t| {
        t.soft_delete(IsActive)
            .warn_duplicate([Name])
            .unique([Code])
            .unique([Code])
            .field(Name, |f| f.label("品名").default(json!("無名")))
    });
    for r in [&first, &second] {
        let meta = r.meta_of::<master_tags::Entity>().unwrap();
        let name = meta.fields.iter().find(|f| f.name == "name").unwrap();
        assert_eq!(
            (name.label.as_str(), name.default.clone()),
            ("品名", Some(json!("無名")))
        );
        assert_eq!(meta.uniques, vec![vec!["code"]]);
        assert_eq!(meta.warn_duplicates, vec![vec!["name"]]);
        assert_eq!(meta.lifecycle, Lifecycle::SoftDelete("is_active"));
    }
}

#[test]
#[should_panic(expected = "the flag column name must be Boolean")]
fn a_flag_that_is_not_boolean_is_refused() {
    tags_with(|t| t.soft_delete(master_tags::Column::Name));
}

#[test]
#[should_panic(expected = "the created column name must be DateTime")]
fn a_created_column_that_is_not_a_time_is_refused() {
    tags_with(|t| t.created_column(master_tags::Column::Name));
}

#[test]
#[should_panic(expected = "the modified column code must be DateTime")]
fn a_modified_column_that_is_not_a_time_is_refused() {
    tags_with(|t| t.modified_column(master_tags::Column::Code));
}

#[test]
fn an_order_column_of_another_type_than_an_integer_is_accepted() {
    let r = tags_with(|t| t.order_column(master_tags::Column::Name));
    let meta = r.meta_of::<master_tags::Entity>().unwrap();
    assert_eq!(meta.order_column, Some("name"));
}

#[tokio::test]
async fn an_unregistered_dome_cannot_read_or_write_even_for_the_system() {
    let db = db().await;
    let customers_only = || {
        let mut r = bare();
        r.add(DefaultDome::<customers::Entity>::new());
        r.verify();
        r
    };
    let ctx = context(&db, identity(&["*"]), customers_only());
    let system = system_context(&db, customers_only());
    let tag = insert_tag(&db, "t", true).await;
    let tags = ctx.repo::<Tags>();

    assert!(matches!(
        tags.find().all().await,
        Err(RepoError::NotRegistered(_))
    ));
    assert!(matches!(
        system.repo::<Tags>().find().all().await,
        Err(RepoError::NotRegistered(_))
    ));
    assert!(matches!(
        system.repo::<Tags>().save(new_tag("n")).await,
        Err(RepoError::NotRegistered(_))
    ));
    assert!(matches!(
        system.repo::<Tags>().delete(tag.id).await,
        Err(RepoError::NotRegistered(_))
    ));
    assert!(matches!(
        system.repo::<Tags>().purge(tag.id).await,
        Err(RepoError::NotRegistered(_))
    ));
    assert_eq!(master_tags::Entity::find().count(&*db).await.unwrap(), 1);
}

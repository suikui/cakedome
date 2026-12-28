//! Uniqueness checks before a write (`unique`, with column groups) on integer and UUID primary
//! keys.

use crate::common::Conventions;
use crate::common::PlainDome;
use cakedome::Context;
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ConnectionTrait, DatabaseConnection, IntoActiveModel};

use crate::common::registry;
use crate::entities::{countries, documents, master_tags, order_items};
use crate::entity_macro::entity;
use crate::support::{context, db, insert_tag, item_row, past, system_context, user};

type Tags = PlainDome<master_tags::Entity>;
type Items = PlainDome<order_items::Entity>;
type Documents = PlainDome<documents::Entity>;
type Countries = PlainDome<countries::Entity>;

const ALL: &[&str] = &[
    "entity.master_tags.*",
    "entity.order_items.*",
    "entity.documents.*",
    "entity.countries.*",
];

fn unique_keys<T: std::fmt::Debug>(res: Result<T, RepoError>) -> Vec<String> {
    match res {
        Err(RepoError::Validation(errors)) => errors
            .0
            .iter()
            .flat_map(|(k, v)| v.iter().filter(|e| e.code == "unique").map(|_| k.clone()))
            .collect(),
        other => panic!("expected Validation: {other:?}"),
    }
}

fn new_tag(code: &str) -> master_tags::ActiveModel {
    master_tags::ActiveModel {
        code: Set(code.to_string()),
        name: Set(format!("{code} name")),
        is_active: Set(true),
        ..Default::default()
    }
}

async fn insert_item(
    db: &DatabaseConnection,
    order_id: i64,
    name: &str,
    active: bool,
) -> order_items::Model {
    order_items::ActiveModel {
        is_active: Set(active),
        ..item_row(order_id, name, 0)
    }
    .insert(db)
    .await
    .unwrap()
}

fn item_edit(id: i64) -> order_items::ActiveModel {
    order_items::ActiveModel {
        id: Unchanged(id),
        ..Default::default()
    }
}

#[tokio::test]
async fn add_with_a_duplicate_code_is_a_unique_error() {
    let db = db().await;
    let mut r = registry();
    r.add(Tags::new()).conventions();
    let ctx = context(&db, user(ALL), r);
    insert_tag(&db, "un_add", true).await;

    let res = ctx.repo::<Tags>().insert(new_tag("un_add")).await;

    assert_eq!(unique_keys(res), ["code"]);
}

#[tokio::test]
async fn rows_with_an_ordinary_flag_off_count_and_the_system_also_checks() {
    let db = db().await;
    let tags = || {
        let mut r = registry();
        r.add(Tags::new()).conventions();
        r
    };
    let ctx = context(&db, user(ALL), tags());
    insert_tag(&db, "un_inactive", false).await;

    let res = ctx.repo::<Tags>().insert(new_tag("un_inactive")).await;
    assert_eq!(unique_keys(res), ["code"]);

    let res = system_context(&db, tags())
        .repo::<Tags>()
        .insert(new_tag("un_inactive"))
        .await;
    assert_eq!(unique_keys(res), ["code"]);
}

#[tokio::test]
async fn edit_checks_only_when_the_code_changes_to_another_rows_value() {
    let db = db().await;
    let mut r = registry();
    r.add(Tags::new()).conventions();
    let ctx = context(&db, user(ALL), r);
    let a = insert_tag(&db, "un_edit_a", true).await;
    insert_tag(&db, "un_edit_b", true).await;
    let edit = |code: &str, name: &str| master_tags::ActiveModel {
        id: Unchanged(a.id),
        code: Set(code.to_string()),
        name: Set(name.to_string()),
        ..Default::default()
    };

    let res = ctx
        .repo::<Tags>()
        .update(a.id, edit("un_edit_b", "x"))
        .await;
    assert_eq!(unique_keys(res), ["code"]);

    let saved = ctx
        .repo::<Tags>()
        .update(a.id, edit("un_edit_a", "only the name"))
        .await
        .unwrap();
    assert_eq!(saved.name, "only the name");
}

#[tokio::test]
async fn a_column_group_compares_the_unchanged_column_with_the_current_row() {
    let db = db().await;
    let mut r = registry();
    r.add(Items::new())
        .conventions()
        .unique([order_items::Column::OrderId, order_items::Column::Name]);
    let ctx = context(&db, user(ALL), r);
    let repo = ctx.repo::<Items>();
    let a = insert_item(&db, 1, "a", true).await;
    let b = insert_item(&db, 1, "b", true).await;
    let c = insert_item(&db, 2, "a", true).await;
    let d = insert_item(&db, 1, "a", true).await;

    // Neither column changes, so a row that already duplicates another can still be edited.
    repo.update(
        d.id,
        order_items::ActiveModel {
            seq: Set(5),
            ..item_edit(d.id)
        },
    )
    .await
    .unwrap();
    repo.update(
        d.id,
        order_items::ActiveModel {
            name: Set("a".to_string()),
            ..item_edit(d.id)
        },
    )
    .await
    .unwrap();

    let res = repo
        .update(
            b.id,
            order_items::ActiveModel {
                name: Set("a".to_string()),
                ..item_edit(b.id)
            },
        )
        .await;
    assert_eq!(unique_keys(res), ["order_id"], "name moves onto (1, a)");

    let res = repo
        .update(
            c.id,
            order_items::ActiveModel {
                order_id: Set(1),
                ..item_edit(c.id)
            },
        )
        .await;
    assert_eq!(unique_keys(res), ["order_id"], "order_id moves onto (1, a)");

    repo.update(
        b.id,
        order_items::ActiveModel {
            name: Set("z".to_string()),
            ..item_edit(b.id)
        },
    )
    .await
    .unwrap();
    repo.update(
        a.id,
        order_items::ActiveModel {
            order_id: Set(3),
            ..item_edit(a.id)
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn unique_on_uuid_and_integer_keys_ignores_the_row_itself_and_finds_others() {
    let db = db().await;
    let mut r = registry();
    r.add(Documents::new())
        .conventions()
        .unique([documents::Column::Title]);
    r.add(Countries::new())
        .conventions()
        .unique([countries::Column::Name]);
    let ctx = context(&db, user(ALL), r);
    let docs = ctx.repo::<Documents>();
    let new_doc = |title: &str| documents::ActiveModel {
        title: Set(title.to_string()),
        ..Default::default()
    };
    docs.insert(new_doc("un_t1")).await.unwrap();
    let d2 = docs.insert(new_doc("un_t2")).await.unwrap();
    let rename = |title: &str| documents::ActiveModel {
        id: Unchanged(d2.id),
        title: Set(title.to_string()),
        ..Default::default()
    };

    assert_eq!(unique_keys(docs.insert(new_doc("un_t1")).await), ["title"]);
    assert_eq!(
        unique_keys(docs.update(d2.id, rename("un_t1")).await),
        ["title"]
    );
    docs.update(d2.id, rename("un_t2")).await.unwrap();
    docs.update(d2.id, rename("un_t3")).await.unwrap();

    let countries = ctx.repo::<Countries>();
    let country = |id: i64, name: &str| countries::ActiveModel {
        id: Set(id),
        region_id: Set(None),
        name: Set(name.to_string()),
    };
    countries.insert(country(81, "un_Japan")).await.unwrap();
    countries.insert(country(1, "un_USA")).await.unwrap();
    assert_eq!(
        unique_keys(countries.insert(country(99, "un_Japan")).await),
        ["name"]
    );
    let rename_us = |name: &str| countries::ActiveModel {
        id: Unchanged(1),
        name: Set(name.to_string()),
        ..Default::default()
    };
    assert_eq!(
        unique_keys(countries.update(1, rename_us("un_Japan")).await),
        ["name"]
    );
    countries.update(1, rename_us("un_USA")).await.unwrap();
    countries.update(1, rename_us("un_America")).await.unwrap();
}

#[tokio::test]
async fn an_update_from_an_old_model_checks_the_row_as_it_is_now() {
    let db = db().await;
    let mut r = registry();
    r.add(Items::new())
        .conventions()
        .unique([order_items::Column::OrderId, order_items::Column::Name]);
    let ctx = context(&db, user(ALL), r);
    let repo = ctx.repo::<Items>();
    insert_item(&db, 1, "a", true).await;
    insert_item(&db, 2, "b", true).await;
    let old = insert_item(&db, 1, "c", true).await;
    let mut moved = old.clone().into_active_model();
    moved.order_id = Set(2);
    moved.update(&*db).await.unwrap();
    let renamed = |name: &str| order_items::ActiveModel {
        name: Set(name.to_string()),
        ..old.clone().into_active_model()
    };

    let taken = repo.update(old.id, renamed("b")).await;
    let free = repo.update(old.id, renamed("a")).await.unwrap();

    assert_eq!(unique_keys(taken), ["order_id"], "(2, b) exists");
    assert_eq!((free.order_id, free.name.as_str()), (2, "a"));
}

#[tokio::test]
async fn a_soft_deleted_row_does_not_count() {
    let db = db().await;
    let mut r = registry();
    r.add(Items::new())
        .conventions()
        .unique([order_items::Column::OrderId, order_items::Column::Name]);
    let ctx = context(&db, user(ALL), r);
    let repo = ctx.repo::<Items>();
    let new_item = |name: &str| order_items::ActiveModel {
        order_id: Set(1),
        name: Set(name.to_string()),
        ..Default::default()
    };
    let first = repo.insert(new_item("a")).await.unwrap();
    let other = repo.insert(new_item("b")).await.unwrap();

    repo.delete(first.id).await.unwrap();
    let second = repo.insert(new_item("a")).await.unwrap();
    assert_eq!(unique_keys(repo.insert(new_item("a")).await), ["order_id"]);

    repo.delete(second.id).await.unwrap();
    let renamed = order_items::ActiveModel {
        name: Set("a".to_string()),
        ..item_edit(other.id)
    };
    assert_eq!(repo.update(other.id, renamed).await.unwrap().name, "a");
}

#[tokio::test]
async fn a_soft_deleted_row_keeps_its_primary_key() {
    let db = db().await;
    let mut r = registry();
    r.add(Items::new())
        .conventions()
        .unique([order_items::Column::Id]);
    let ctx = context(&db, user(ALL), r);
    let deleted = insert_item(&db, 1, "a", false).await;

    let res = ctx
        .repo::<Items>()
        .insert(order_items::ActiveModel {
            id: Set(deleted.id),
            order_id: Set(1),
            name: Set("b".to_string()),
            ..Default::default()
        })
        .await;

    assert_eq!(unique_keys(res), ["id"]);
}

/// The row is not deleted after the save or the restore, so that is the value compared.
#[tokio::test]
async fn the_soft_delete_flag_in_a_group_counts_as_not_deleted() {
    use order_items::Column::{IsActive, Name, OrderId};
    let db = db().await;
    let mut r = registry();
    r.add(Items::new())
        .conventions()
        .unique([OrderId, Name, IsActive]);
    let ctx = context(&db, user(ALL), r);
    let repo = ctx.repo::<Items>();
    let new = |name: &str| order_items::ActiveModel {
        order_id: Set(1),
        name: Set(name.to_string()),
        seq: Set(1),
        ..Default::default()
    };
    let deleted = insert_item(&db, 1, "a", false).await;

    // A deleted row does not count.
    let added = repo.insert(new("a")).await.unwrap();
    assert_eq!(unique_keys(repo.insert(new("a")).await), ["order_id"]);
    assert_eq!(unique_keys(repo.restore(deleted.id).await), ["order_id"]);
    let other = repo.insert(new("b")).await.unwrap();
    let renamed = order_items::ActiveModel {
        name: Set("a".to_string()),
        ..item_edit(other.id)
    };
    assert_eq!(
        unique_keys(repo.update(other.id, renamed).await),
        ["order_id"]
    );

    repo.delete(added.id).await.unwrap();
    assert!(repo.restore(deleted.id).await.unwrap().is_active);
}

/// The write sets it to the current time, so the time of the row read is not the one compared.
#[tokio::test]
async fn the_update_time_in_a_group_counts_as_the_time_of_the_write() {
    use order_items::Column::{IsActive, Modified, Name};
    let db = db().await;
    let mut r = registry();
    r.add(Items::new())
        .conventions()
        .unique([Name, Modified, IsActive]);
    let ctx = context(&db, user(ALL), r);
    let repo = ctx.repo::<Items>();
    insert_item(&db, 1, "a", true).await;
    let deleted = insert_item(&db, 1, "a", false).await;
    let other = insert_item(&db, 1, "b", true).await;

    let restored = repo.restore(deleted.id).await.unwrap();
    assert!(restored.is_active && restored.modified > past());
    let renamed = order_items::ActiveModel {
        name: Set("a".to_string()),
        ..item_edit(other.id)
    };
    assert!(repo.update(other.id, renamed).await.unwrap().modified > past());
}

/// `before_save` writes `past()` to both times.
struct DatedItems;

#[async_trait]
impl Dome for DatedItems {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, order_items::Entity>) -> DomeConfig<'_, order_items::Entity> {
        use order_items::Column::{Created, Modified, Name};
        e.conventions().unique([Name, Created, Modified])
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut order_items::ActiveModel,
        _mode: WriteMode,
        _before: Option<&order_items::Model>,
    ) -> Result<(), RepoError> {
        am.created = Set(past());
        am.modified = Set(past());
        Ok(())
    }
}

#[tokio::test]
async fn the_times_a_hook_writes_are_the_ones_compared() {
    let db = db().await;
    let mut r = registry();
    r.add(DatedItems);
    let ctx = context(&db, user(ALL), r);
    let repo = ctx.repo::<DatedItems>();
    insert_item(&db, 1, "a", true).await;
    let other = insert_item(&db, 1, "b", true).await;

    let added = repo.insert(order_items::ActiveModel {
        order_id: Set(1),
        name: Set("a".to_string()),
        seq: Set(1),
        ..Default::default()
    });
    assert_eq!(unique_keys(added.await), ["name"]);
    let renamed = order_items::ActiveModel {
        name: Set("a".to_string()),
        ..item_edit(other.id)
    };
    assert_eq!(unique_keys(repo.update(other.id, renamed).await), ["name"]);
}

entity!(accounts, "accounts", {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
    pub tenant_id: i64,
    pub email: String,
    /// Computed from `email`.
    pub email_key: String,
});

/// The group names the columns that the generated one is computed from, and the index has that one.
#[tokio::test]
async fn a_group_beside_a_generated_column_with_an_index() {
    let db = db().await;
    for sql in [
        "CREATE TABLE accounts (id BIGINT PRIMARY KEY, tenant_id BIGINT NOT NULL, \
         email VARCHAR(50) NOT NULL, \
         email_key VARCHAR(50) GENERATED ALWAYS AS (LOWER(email)) STORED)",
        "CREATE UNIQUE INDEX accounts_email ON accounts (tenant_id, email_key)",
        "INSERT INTO accounts (id, tenant_id, email) VALUES (1, 1, 'A@x'), (2, 2, 'A@x')",
    ] {
        db.execute_unprepared(sql).await.unwrap();
    }
    let mut r = registry();
    r.add(PlainDome::<accounts::Entity>::new())
        .unique([accounts::Column::TenantId, accounts::Column::Email]);
    r.verify();
    let ctx = system_context(&db, r);
    let repo = ctx.repo::<PlainDome<accounts::Entity>>();
    let move_to = async |email: &str| {
        let changes = accounts::ActiveModel {
            tenant_id: Set(2),
            email: Set(email.to_string()),
            ..Default::default()
        };
        repo.update(1, changes).await
    };

    let same = move_to("A@x").await;
    assert!(matches!(same, Err(RepoError::Validation(_))), "{same:?}");
    // The check finds it too where the database compares the letters without their case.
    let other_case = move_to("a@X").await;
    let refused = matches!(
        other_case,
        Err(RepoError::Duplicate | RepoError::Validation(_))
    );
    assert!(refused, "{other_case:?}");
    assert_eq!(move_to("B@x").await.unwrap().email_key, "b@x");
}

//! Save and delete: managed columns, soft vs hard delete, uniqueness, conditional saves.

use crate::common::Conventions;
use crate::common::PlainDome;
use cakedome::repo::RepoError;
use chrono::{SubsecRound, Utc};
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait};

use crate::common::registry;
use crate::entities::{customers, logs, master_tags};
use crate::support::{
    assert_between, context, db, insert_customer, insert_tag, new_customer, past, raw_customer,
    rename, user,
};

type Customers = PlainDome<customers::Entity>;
type Tags = PlainDome<master_tags::Entity>;
type Logs = PlainDome<logs::Entity>;

fn full_registry() -> cakedome::registry::Registry {
    let mut r = registry();
    r.add(Customers::new()).conventions();
    r.add(Tags::new()).conventions();
    r.add(Logs::new()).conventions();
    r
}

const ALL: &[&str] = &[
    "entity.customers.*",
    "entity.master_tags.*",
    "entity.logs.*",
];

fn codes(errors: &cakedome::marshal::FieldErrors, field: &str) -> Vec<&'static str> {
    errors.0[field].iter().map(|e| e.code).collect()
}

#[tokio::test]
async fn add_sets_created_and_modified_and_makes_the_row_active() {
    let db = db().await;
    let ctx = context(&db, user(&["entity.customers.add"]), full_registry());

    let from = Utc::now().trunc_subsecs(6);
    let saved = ctx
        .repo::<Customers>()
        .insert(new_customer("added"))
        .await
        .unwrap();
    let to = Utc::now();

    assert!(saved.id > 0);
    assert_eq!(saved.created, saved.modified);
    assert_between(saved.created, from, to);
    assert!(saved.is_active);
    assert_eq!(raw_customer(&db, saved.id).await, Some(saved));
}

#[tokio::test]
async fn edit_writes_set_columns_and_modified_only() {
    let db = db().await;
    let row = insert_customer(&db, "before", true).await;
    let ctx = context(&db, user(&["entity.customers.edit"]), full_registry());

    let from = Utc::now().trunc_subsecs(6);
    let saved = ctx
        .repo::<Customers>()
        .update(row.id, rename(row.id, "after"))
        .await
        .unwrap();
    let to = Utc::now();

    assert_eq!(saved.name, "after");
    assert_eq!(saved.created, past(), "created is unchanged");
    assert_between(saved.modified, from, to);
    assert_eq!(raw_customer(&db, row.id).await, Some(saved));
}

#[tokio::test]
async fn update_uses_the_supplied_key_and_never_inserts() {
    let db = db().await;
    let row = insert_customer(&db, "before", true).await;
    let ctx = context(&db, user(ALL), full_registry());
    let repo = ctx.repo::<Customers>();
    let saved = repo.update(row.id, new_customer("after")).await.unwrap();
    assert_eq!(saved.id, row.id);
    assert_eq!(saved.name, "after");
    assert_eq!(saved.created, row.created);
    assert_eq!(
        repo.update(row.id, Default::default()).await.unwrap(),
        saved
    );
    assert!(matches!(
        repo.update(row.id + 1, new_customer("missing")).await,
        Err(RepoError::NotFound)
    ));
    assert_eq!(customers::Entity::find().all(&*db).await.unwrap(), [saved]);
}

#[tokio::test]
async fn update_rejects_a_different_key_even_when_unchanged() {
    let db = db().await;
    let first = insert_customer(&db, "first", true).await;
    let other = insert_customer(&db, "other", true).await;
    let ctx = context(&db, user(ALL), full_registry());
    for id in [Set(other.id), Unchanged(other.id)] {
        let changes = customers::ActiveModel {
            id,
            ..new_customer("changed")
        };
        let result = ctx.repo::<Customers>().update(first.id, changes).await;
        assert!(matches!(result, Err(RepoError::ManagedColumn(c)) if c == "id"));
    }
    assert_eq!(raw_customer(&db, first.id).await, Some(first));
    assert_eq!(raw_customer(&db, other.id).await, Some(other));
}

#[tokio::test]
async fn the_soft_delete_flag_can_only_be_given_as_it_is() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let ctx = context(&db, user(ALL), full_registry());
    let repo = ctx.repo::<Customers>();

    let flagged = |name: &str, is_active| customers::ActiveModel {
        is_active,
        ..new_customer(name)
    };
    for res in [
        repo.insert(flagged("deleted", Set(false))).await,
        repo.insert(flagged("deleted", Unchanged(false))).await,
        repo.update(row.id, flagged("deleted", Set(false))).await,
    ] {
        assert!(
            matches!(&res, Err(RepoError::ManagedColumn(c)) if c == "is_active"),
            "{res:?}"
        );
    }
    assert_eq!(
        customers::Entity::find().all(&*db).await.unwrap(),
        std::slice::from_ref(&row)
    );

    let added = repo.insert(flagged("added", Set(true))).await.unwrap();
    assert_eq!((added.name.as_str(), added.is_active), ("added", true));
    let updated = repo.update(row.id, flagged("updated", Set(true))).await;
    let updated = updated.unwrap();
    assert_eq!(
        (updated.name.as_str(), updated.is_active),
        ("updated", true)
    );
}

#[tokio::test]
async fn delete_of_soft_delete_table_makes_the_row_inactive() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let ctx = context(&db, user(ALL), full_registry());
    let repo = ctx.repo::<Customers>();

    repo.delete(row.id).await.unwrap();

    let raw = raw_customer(&db, row.id).await.expect("row remains");
    assert!(!raw.is_active);
    let res = repo.get(row.id).await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
}

#[tokio::test]
async fn delete_of_hard_delete_table_removes_the_row() {
    let db = db().await;
    let row = logs::ActiveModel {
        message: Set("hello".to_string()),
        ..Default::default()
    }
    .insert(&*db)
    .await
    .unwrap();
    let ctx = context(&db, user(ALL), full_registry());

    ctx.repo::<Logs>().delete(row.id).await.unwrap();

    assert_eq!(
        logs::Entity::find_by_id(row.id).one(&*db).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn unique_columns_are_checked_before_writing() {
    let db = db().await;
    insert_tag(&db, "dup", true).await;
    let ctx = context(&db, user(ALL), full_registry());

    let res = ctx
        .repo::<Tags>()
        .insert(master_tags::ActiveModel {
            code: Set("dup".to_string()),
            name: Set("2つ目".to_string()),
            is_active: Set(true),
            ..Default::default()
        })
        .await;

    match res {
        Err(RepoError::Validation(errors)) => assert_eq!(codes(&errors, "code"), ["unique"]),
        other => panic!("expected unique: {other:?}"),
    }
    assert_eq!(
        master_tags::Entity::find().all(&*db).await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn db_unique_violation_is_duplicate() {
    let db = db().await;
    let ctx = context(&db, user(ALL), full_registry());
    let repo = ctx.repo::<Customers>();
    let with_email = |name: &str| customers::ActiveModel {
        email: Set(Some("same@example.com".to_string())),
        ..new_customer(name)
    };

    repo.insert(with_email("first")).await.unwrap();
    let res = repo.insert(with_email("second")).await;

    assert!(matches!(res, Err(RepoError::Duplicate)), "{res:?}");
}

#[tokio::test]
async fn update_if_rejects_a_stale_modified() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let ctx = context(&db, user(ALL), full_registry());

    let tx = ctx.begin().await.unwrap();
    let stale = past() - chrono::Duration::seconds(1);
    let res = tx
        .repo::<Customers>()
        .update_if(
            row.id,
            rename(row.id, "stale"),
            customers::Column::Modified.eq(stale),
        )
        .await;
    assert!(matches!(res, Err(RepoError::Conflict)), "{res:?}");
    let saved = tx
        .repo::<Customers>()
        .update_if(
            row.id,
            rename(row.id, "fresh"),
            customers::Column::Modified.eq(row.modified),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(saved.name, "fresh");
    assert_eq!(raw_customer(&db, row.id).await, Some(saved));
}

async fn insert_log(db: &sea_orm::DatabaseConnection, message: &str) -> logs::Model {
    logs::ActiveModel {
        message: Set(message.to_string()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_table_without_modified_is_added_and_updated() {
    let db = db().await;
    let ctx = context(&db, user(ALL), full_registry());
    let repo = ctx.repo::<Logs>();

    let added = repo
        .insert(logs::ActiveModel {
            message: Set("a".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let updated = repo
        .update(
            added.id,
            logs::ActiveModel {
                id: Unchanged(added.id),
                message: Set("b".to_string()),
            },
        )
        .await
        .unwrap();

    assert_eq!(updated.message, "b");
    assert_eq!(
        logs::Entity::find_by_id(added.id).one(&*db).await.unwrap(),
        Some(updated)
    );
}

#[tokio::test]
async fn touch_of_a_table_without_modified_returns_the_row_unchanged() {
    let db = db().await;
    let row = insert_log(&db, "a").await;
    let ctx = context(&db, user(ALL), full_registry());

    let touched = ctx.repo::<Logs>().touch(row.id).await.unwrap();

    assert_eq!(touched, row);
}

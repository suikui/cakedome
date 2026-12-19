//! Writing and reading UUID and integer primary keys through the DB.

use crate::common::Conventions;
use cakedome::dome::DefaultDome;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{NotSet, Set};

use crate::common::registry;
use crate::entities::{countries, documents, notes};
use crate::support::{context, db, identity};

type Documents = DefaultDome<documents::Entity>;
type Countries = DefaultDome<countries::Entity>;
type Notes = DefaultDome<notes::Entity>;

fn keys_registry() -> cakedome::registry::Registry {
    let mut r = registry();
    r.add(Documents::new()).conventions();
    r.add(Countries::new())
        .conventions()
        .unique([countries::Column::Id]);
    r
}

const ALL: &[&str] = &["entity.documents.*", "entity.countries.*"];

#[tokio::test]
async fn uuid_key_is_made_as_v7_and_read_back() {
    let db = db().await;
    let ctx = context(&db, identity(ALL), keys_registry());
    let repo = ctx.repo::<Documents>();

    let saved = repo
        .save(documents::ActiveModel {
            title: Set("doc".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();

    assert_eq!(saved.id.get_version_num(), 7);
    assert_eq!(repo.get(saved.id).await.unwrap(), saved);
}

#[tokio::test]
async fn update_finds_a_uuid_key_and_rejects_another() {
    let db = db().await;
    let ctx = context(&db, identity(ALL), keys_registry());
    let repo = ctx.repo::<Documents>();
    let title = |t: &str| documents::ActiveModel {
        title: Set(t.to_string()),
        ..Default::default()
    };
    let saved = repo.save(title("before")).await.unwrap();

    let updated = repo.update(saved.id, title("after")).await.unwrap();
    assert_eq!((updated.id, updated.title.as_str()), (saved.id, "after"));
    assert!(matches!(
        repo.update(uuid::Uuid::now_v7(), title("missing")).await,
        Err(RepoError::NotFound)
    ));
    let other = documents::ActiveModel {
        id: Set(uuid::Uuid::now_v7()),
        ..title("other")
    };
    assert!(matches!(
        repo.update(saved.id, other).await,
        Err(RepoError::ManagedColumn(c)) if c == "id"
    ));
    assert_eq!(repo.get(saved.id).await.unwrap(), updated);
}

#[tokio::test]
async fn assigned_key_is_inserted_and_a_second_insert_is_unique_error() {
    let db = db().await;
    let ctx = context(&db, identity(ALL), keys_registry());
    let repo = ctx.repo::<Countries>();
    let japan = || countries::ActiveModel {
        id: Set(81),
        name: Set("日本".to_string()),
        ..Default::default()
    };

    let saved = repo.insert(japan()).await.unwrap();
    assert_eq!(repo.get(81).await.unwrap(), saved);

    match repo.insert(japan()).await {
        Err(RepoError::Validation(errors)) => {
            let codes: Vec<&str> = errors.0["id"].iter().map(|e| e.code).collect();
            assert_eq!(codes, ["unique"]);
        }
        other => panic!("expected unique: {other:?}"),
    }
}

fn notes_registry() -> cakedome::registry::Registry {
    let mut r = registry();
    r.add(Notes::new())
        .conventions()
        .unique([notes::Column::Code]);
    r.verify();
    r
}

const NOTES: &[&str] = &["entity.notes.*"];

fn note(code: Option<i64>) -> notes::ActiveModel {
    notes::ActiveModel {
        code: code.map_or(NotSet, Set),
        body: Set("memo".to_string()),
    }
}

#[tokio::test]
async fn an_assigned_key_not_named_id_is_registered_and_unique_on_its_own_column() {
    let db = db().await;
    let ctx = context(&db, identity(NOTES), notes_registry());
    let repo = ctx.repo::<Notes>();
    assert_eq!(
        ctx.registry().meta_of::<notes::Entity>().unwrap().uniques,
        vec![vec!["code"]]
    );

    let saved = repo.insert(note(Some(101))).await.unwrap();
    assert_eq!(repo.get(101).await.unwrap(), saved);

    match repo.insert(note(Some(101))).await {
        Err(RepoError::Validation(errors)) => {
            let fields: Vec<&str> = errors.0.keys().map(String::as_str).collect();
            assert_eq!(fields, ["code"]);
            let codes: Vec<&str> = errors.0["code"].iter().map(|e| e.code).collect();
            assert_eq!(codes, ["unique"]);
        }
        other => panic!("expected unique: {other:?}"),
    }
}

#[tokio::test]
async fn a_missing_assigned_key_is_required_on_its_own_column() {
    let db = db().await;
    let ctx = context(&db, identity(NOTES), notes_registry());

    match ctx.repo::<Notes>().insert(note(None)).await {
        Err(RepoError::Validation(errors)) => {
            let fields: Vec<&str> = errors.0.keys().map(String::as_str).collect();
            assert_eq!(fields, ["code"]);
            let codes: Vec<&str> = errors.0["code"].iter().map(|e| e.code).collect();
            assert_eq!(codes, ["required"]);
        }
        other => panic!("expected required: {other:?}"),
    }
}

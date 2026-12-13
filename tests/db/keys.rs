//! Writing and reading UUID and string primary keys through the DB.

use cakedome::repo::{DefaultRepo, RepoError};
use sea_orm::ActiveValue::{NotSet, Set};

use crate::common::registry;
use crate::entities::{countries, documents, notes};
use crate::support::{context, db, identity};

type Documents = DefaultRepo<documents::Entity>;
type Countries = DefaultRepo<countries::Entity>;
type Notes = DefaultRepo<notes::Entity>;

fn keys_registry() -> cakedome::registry::Registry {
    let mut r = registry();
    r.add(Documents::new());
    r.add(Countries::new());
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
async fn string_key_is_inserted_and_a_second_insert_is_unique_error() {
    let db = db().await;
    let ctx = context(&db, identity(ALL), keys_registry());
    let repo = ctx.repo::<Countries>();
    let japan = || countries::ActiveModel {
        id: Set("JP".to_string()),
        name: Set("日本".to_string()),
    };

    let saved = repo.insert(japan()).await.unwrap();
    assert_eq!(repo.get("JP".to_string()).await.unwrap(), saved);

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
    r.add(Notes::new());
    r.verify();
    r
}

const NOTES: &[&str] = &["entity.notes.*"];

fn note(code: Option<&str>) -> notes::ActiveModel {
    notes::ActiveModel {
        code: code.map_or(NotSet, |c| Set(c.to_string())),
        body: Set("memo".to_string()),
    }
}

#[tokio::test]
async fn a_string_key_not_named_id_is_registered_and_unique_on_its_own_column() {
    let db = db().await;
    let ctx = context(&db, identity(NOTES), notes_registry());
    let repo = ctx.repo::<Notes>();
    assert_eq!(
        ctx.registry().spec_of::<notes::Entity>().uniques,
        vec![vec!["code"]]
    );

    let saved = repo.insert(note(Some("A1"))).await.unwrap();
    assert_eq!(repo.get("A1".to_string()).await.unwrap(), saved);

    match repo.insert(note(Some("A1"))).await {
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
async fn a_missing_string_key_is_required_on_its_own_column() {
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

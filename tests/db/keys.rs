//! Writing and reading UUID and integer primary keys through the DB.

use crate::common::Conventions;
use crate::common::PlainDome;
use cakedome::association::BelongsToOf;
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::FieldErrors;
use cakedome::repo::RepoError;
use cakedome::validate::ValidationInput;
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::EntityTrait;
use sea_orm::prelude::async_trait::async_trait;

use crate::common::registry;
use crate::entities::{countries, customers, documents, notes, orders};
use crate::support::{context, db, insert_customer, user};

type Documents = PlainDome<documents::Entity>;
type Countries = PlainDome<countries::Entity>;
type Notes = PlainDome<notes::Entity>;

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
    let ctx = context(&db, user(ALL), keys_registry());
    let repo = ctx.repo::<Documents>();

    let saved = repo
        .insert(documents::ActiveModel {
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
    let ctx = context(&db, user(ALL), keys_registry());
    let repo = ctx.repo::<Documents>();
    let title = |t: &str| documents::ActiveModel {
        title: Set(t.to_string()),
        ..Default::default()
    };
    let saved = repo.insert(title("before")).await.unwrap();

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
    let ctx = context(&db, user(ALL), keys_registry());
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
    let ctx = context(&db, user(NOTES), notes_registry());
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
    let ctx = context(&db, user(NOTES), notes_registry());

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

/// Orders that take the id of a customer as their own.
struct KeyedOrders {
    next: i64,
}

impl KeyedOrders {
    const CUSTOMER: BelongsToOf<Self, PlainDome<customers::Entity>> =
        BelongsToOf::new("customer", orders::Column::Id);
}

#[async_trait]
impl Dome for KeyedOrders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::CUSTOMER)
    }

    fn new_key(&self) -> Option<i64> {
        Some(self.next)
    }

    async fn validate(
        &self,
        input: &ValidationInput<'_, orders::Entity>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        if input.after.id != Set(self.next) {
            errors.add("id", "other_key", "The key is not the generated one");
        }
        Ok(())
    }
}

#[tokio::test]
async fn a_generated_key_is_validated_like_one_the_caller_sets() {
    let db = db().await;
    let customer = insert_customer(&db, "customer", true).await;
    let deleted = insert_customer(&db, "deleted", false).await;
    let order = || orders::ActiveModel {
        customer_id: Set(customer.id),
        title: Set("order".to_string()),
        ..Default::default()
    };

    for next in [deleted.id, deleted.id + 100] {
        let mut r = registry();
        r.add(PlainDome::<customers::Entity>::new()).conventions();
        r.add(KeyedOrders { next });
        r.verify();
        let ctx = context(&db, user(&["*"]), r);
        match ctx.repo::<KeyedOrders>().insert(order()).await {
            Err(RepoError::Validation(errors)) => {
                let codes: Vec<&str> = errors.0["id"].iter().map(|e| e.code).collect();
                assert_eq!(codes, ["invalid_ref"], "{next}");
            }
            other => panic!("expected invalid_ref for {next}: {other:?}"),
        }
    }
    assert!(orders::Entity::find().all(&*db).await.unwrap().is_empty());

    let mut r = registry();
    r.add(PlainDome::<customers::Entity>::new()).conventions();
    r.add(KeyedOrders { next: customer.id });
    let ctx = context(&db, user(&["*"]), r);
    let saved = ctx.repo::<KeyedOrders>().insert(order()).await.unwrap();
    assert_eq!(saved.id, customer.id);
}

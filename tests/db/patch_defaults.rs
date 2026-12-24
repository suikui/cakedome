//! The defaults of an add, through `patch` or from code, fill only the columns the caller can write.
//! An omitted read-only column stays `NotSet` for `before_save` or the DB to fill.

use crate::common::{Conventions, PlainDome};

use cakedome::Context;
use cakedome::association::{HasManyOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::policy::ColumnAccess;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{DatabaseConnection, EntityTrait};
use serde_json::json;

use crate::common::{columns, registry};
use crate::entities::{customers, master_tags, order_items, orders, setting_order_tags as links};
use crate::support::{Log, context, db, insert_customer, insert_tag, user};

const ALL: &[&str] = &["entity.*"];

/// Customers whose `email` and `account_no` are read-only when `read_only`. `before_save` logs
/// whether each of them is set.
struct Customers {
    read_only: bool,
    log: Log,
}

#[async_trait]
impl Dome for Customers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        t.conventions()
            .default(customers::Column::Email, json!("fixed@example.com"))
            .default(customers::Column::AccountNo, json!(7))
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<customers::Entity>, RepoError> {
        Ok(if self.read_only {
            ColumnAccess::all()
                .read_only(customers::Column::Email)
                .read_only(customers::Column::AccountNo)
        } else {
            ColumnAccess::all()
        })
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut customers::ActiveModel,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        let state = |set: bool| if set { "set" } else { "not set" };
        self.log.push(format!(
            "email {}, account_no {}",
            state(am.email != NotSet),
            state(am.account_no != NotSet)
        ));
        Ok(())
    }
}

fn customers_context(db: &DatabaseConnection, read_only: bool) -> (Context, Log) {
    let log = Log::default();
    let mut r = registry();
    r.add(Customers {
        read_only,
        log: log.clone(),
    });
    r.verify();
    (context(db, user(ALL), r), log)
}

async fn stored(db: &DatabaseConnection, id: i64) -> customers::Model {
    customers::Entity::find_by_id(id)
        .one(db)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn an_omitted_read_only_column_gets_no_default() {
    let db = db().await;
    let (ctx, log) = customers_context(&db, true);
    let repo = ctx.repo::<Customers>();

    let am = repo
        .patch(None, &columns(json!({"name": "田中"})))
        .await
        .unwrap();
    assert_eq!((&am.email, &am.account_no), (&NotSet, &NotSet));
    let saved = repo.insert(am).await.unwrap();

    assert_eq!(log.take(), ["email not set, account_no not set"]);
    let row = stored(&db, saved.id).await;
    assert_eq!((row.email, row.account_no), (None, None));
}

#[tokio::test]
async fn an_omitted_writable_column_gets_its_default() {
    let db = db().await;
    let (ctx, log) = customers_context(&db, false);
    let repo = ctx.repo::<Customers>();

    let am = repo
        .patch(None, &columns(json!({"name": "田中"})))
        .await
        .unwrap();
    let saved = repo.insert(am).await.unwrap();

    assert_eq!(log.take(), ["email set, account_no set"]);
    let row = stored(&db, saved.id).await;
    assert_eq!(
        (row.email.as_deref(), row.account_no),
        (Some("fixed@example.com"), Some(7))
    );
}

#[tokio::test]
async fn a_read_only_column_with_its_default_value_is_still_refused() {
    let db = db().await;
    let (ctx, log) = customers_context(&db, true);
    let repo = ctx.repo::<Customers>();

    let in_json = repo
        .patch(None, &columns(json!({"name": "田中", "account_no": 7})))
        .await
        .err();
    match in_json {
        Some(RepoError::Validation(errors)) => {
            let codes: Vec<&str> = errors.0["account_no"].iter().map(|e| e.code).collect();
            assert_eq!(codes, ["read_only"]);
        }
        other => panic!("expected read_only on account_no: {other:?}"),
    }

    let mut am = repo
        .patch(None, &columns(json!({"name": "田中"})))
        .await
        .unwrap();
    am.account_no = Set(Some(7));
    let in_code = repo.insert(am).await;

    assert!(
        matches!(in_code, Err(RepoError::Forbidden)),
        "{:?}",
        in_code.err()
    );
    assert!(log.take().is_empty(), "before_save is not called");
    assert!(
        customers::Entity::find()
            .all(&*db)
            .await
            .unwrap()
            .is_empty()
    );
}

/// `before_save` fills the name of a new customer, which has no default and cannot be NULL.
struct NamedCustomers {
    read_only: bool,
    log: Log,
}

#[async_trait]
impl Dome for NamedCustomers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        t.conventions()
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<customers::Entity>, RepoError> {
        Ok(if self.read_only {
            ColumnAccess::all().read_only(customers::Column::Name)
        } else {
            ColumnAccess::all()
        })
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut customers::ActiveModel,
        mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log.push("before_save");
        if mode == WriteMode::Add {
            am.name = Set("named".to_string());
        }
        Ok(())
    }
}

fn named_context(db: &DatabaseConnection, read_only: bool) -> (Context, Log) {
    let log = Log::default();
    let mut r = registry();
    r.add(NamedCustomers {
        read_only,
        log: log.clone(),
    });
    r.verify();
    (context(db, user(ALL), r), log)
}

#[tokio::test]
async fn before_save_fills_an_omitted_required_column_the_caller_cannot_write() {
    let db = db().await;
    let (ctx, log) = named_context(&db, true);
    let repo = ctx.repo::<NamedCustomers>();

    let am = repo.patch(None, &columns(json!({}))).await.unwrap();
    let saved = repo.insert(am).await.unwrap();

    assert_eq!(log.take(), ["before_save"]);
    assert_eq!(stored(&db, saved.id).await.name, "named");
}

#[tokio::test]
async fn an_omitted_required_column_the_caller_can_write_is_refused_before_before_save() {
    let db = db().await;
    let (ctx, log) = named_context(&db, false);

    let refused = ctx
        .repo::<NamedCustomers>()
        .patch(None, &columns(json!({})))
        .await
        .err();

    match refused {
        Some(RepoError::Validation(errors)) => {
            let codes: Vec<&str> = errors.0["name"].iter().map(|e| e.code).collect();
            assert_eq!(codes, ["required"]);
        }
        other => panic!("expected required on name: {other:?}"),
    }
    assert!(log.take().is_empty(), "before_save is not called");
}

fn named(name: &str) -> customers::ActiveModel {
    customers::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    }
}

#[tokio::test]
async fn an_add_from_code_gets_the_defaults_of_the_columns_left_out() {
    let db = db().await;
    let (ctx, log) = customers_context(&db, false);
    let repo = ctx.repo::<Customers>();

    let inserted = repo.insert(named("a")).await.unwrap();
    // `email` is unique in the DB.
    let other_email = customers::ActiveModel {
        email: Set(Some("b@example.com".to_string())),
        ..named("b")
    };
    let saved = repo.insert(other_email).await.unwrap();

    assert_eq!(log.take(), ["email set, account_no set"; 2]);
    for (id, email) in [
        (inserted.id, "fixed@example.com"),
        (saved.id, "b@example.com"),
    ] {
        let row = stored(&db, id).await;
        assert_eq!(
            (row.email.as_deref(), row.account_no),
            (Some(email), Some(7))
        );
    }
}

#[tokio::test]
async fn an_add_from_code_keeps_the_values_it_sets_and_an_update_gets_no_default() {
    let db = db().await;
    let (ctx, _) = customers_context(&db, false);
    let repo = ctx.repo::<Customers>();

    let added = repo
        .insert(customers::ActiveModel {
            email: Set(None),
            account_no: Set(Some(1)),
            ..named("a")
        })
        .await
        .unwrap();
    assert_eq!((added.email, added.account_no), (None, Some(1)));

    let updated = repo.update(added.id, named("b")).await.unwrap();
    assert_eq!((updated.email, updated.account_no), (None, Some(1)));
}

#[tokio::test]
async fn an_add_from_code_leaves_a_read_only_column_unset() {
    let db = db().await;
    let (ctx, log) = customers_context(&db, true);

    let saved = ctx.repo::<Customers>().insert(named("a")).await.unwrap();

    assert_eq!(log.take(), ["email not set, account_no not set"]);
    assert_eq!((saved.email, saved.account_no), (None, None));
}

type Plain = PlainDome<customers::Entity>;

#[tokio::test]
async fn a_hidden_column_gets_its_default() {
    let db = db().await;
    let mut r = registry();
    r.add(Plain::new())
        .conventions()
        .hidden(customers::Column::AccountNo)
        .default(customers::Column::AccountNo, json!(7));
    let ctx = context(&db, user(ALL), r);
    let repo = ctx.repo::<Plain>();

    let from_code = repo.insert(named("a")).await.unwrap();
    let am = repo.patch(None, &columns(json!({"name": "b"}))).await;
    let from_input = repo.insert(am.unwrap()).await.unwrap();

    assert_eq!(from_code.account_no, Some(7));
    assert_eq!(from_input.account_no, Some(7));
}

#[tokio::test]
async fn a_default_of_the_wrong_type_is_a_validation_error() {
    let db = db().await;
    let mut r = registry();
    r.add(Plain::new())
        .conventions()
        .default(customers::Column::AccountNo, json!("seven"));
    let ctx = context(&db, user(ALL), r);

    let res = ctx.repo::<Plain>().insert(named("a")).await;

    match res {
        Err(RepoError::Validation(errors)) => assert_eq!(errors.0["account_no"][0].code, "type"),
        other => panic!("expected type on account_no: {other:?}"),
    }
}

type Items = PlainDome<order_items::Entity>;
type Links = PlainDome<links::Entity>;
type Tags = PlainDome<master_tags::Entity>;

struct Orders;

impl Orders {
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, Links, Tags> =
        ManyToManyOf::new("tags", links::Column::OrderId, links::Column::TagId);
}

#[async_trait]
impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions()
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }
}

#[tokio::test]
async fn children_and_join_rows_get_their_defaults() {
    let db = db().await;
    let mut r = registry();
    r.add(Orders);
    r.add(Items::new())
        .conventions()
        .default(order_items::Column::Name, json!("item"));
    r.add(Links::new())
        .conventions()
        .default(links::Column::Note, json!("note"));
    r.add(Tags::new()).conventions();
    r.verify();
    let ctx = context(&db, user(ALL), r);
    let customer = insert_customer(&db, "a", true).await;
    let tag = insert_tag(&db, "a", true).await;
    let repo = ctx.repo::<Orders>();
    let order = repo
        .insert(orders::ActiveModel {
            customer_id: Set(customer.id),
            title: Set("order".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();

    let item = repo
        .has_many(Orders::ITEMS, order.id)
        .insert(order_items::ActiveModel::default())
        .await
        .unwrap();
    repo.belongs_to_many(Orders::TAGS, order.id)
        .attach(vec![tag.id])
        .await
        .unwrap();

    assert_eq!(item.name, "item");
    let link = links::Entity::find().one(&*db).await.unwrap().unwrap();
    assert_eq!(link.note.as_deref(), Some("note"));
}

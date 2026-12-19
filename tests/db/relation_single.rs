//! hasOne and belongsTo operations: the one current row of a hasOne, and the row a belongsTo
//! points at.

use crate::common::Conventions;
use cakedome::Context;
use cakedome::association::{BelongsToOf, FinderFuture, HasOneOf, LoadQuery};
use cakedome::marshal::FieldErrors;
use cakedome::policy::{Action, EntityPolicy, TablePolicy};
use cakedome::registry::RepoConfig;
use cakedome::repo::{DefaultRepo, FindOptions, FindQuery, Repo, RepoError};
use cakedome::validate::ValidationInput;
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, DbErr, EntityTrait, QueryFilter,
    QueryOrder,
};

use crate::common::registry;
use crate::entities::{customer_billings, customer_notes, customers, orders};
use crate::relation_edit::{Changes, codes, insert_order, raw_order, record_sql, writes};
use crate::support::{Log, context, db, identity, insert_customer, past, raw_customer};

/// Billing addresses (hard delete, NOT NULL foreign key): `scope(View)` hides "secret",
/// `before_find` hides "other_tenant" and `validate` refuses "ng".
struct Billings;

#[async_trait]
impl Repo for Billings {
    type Entity = customer_billings::Entity;

    fn validate(
        &self,
        input: &ValidationInput<'_, customer_billings::Entity>,
        errors: &mut FieldErrors,
    ) {
        if matches!(&input.after.billing_name, Set(name) if name == "ng") {
            errors.add("billing_name", "ng", "使えない名前");
        }
    }

    async fn before_find(
        &self,
        _ctx: &Context,
        query: &mut FindQuery<customer_billings::Entity>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        query.filter(
            Condition::all().add(customer_billings::Column::BillingName.ne("other_tenant")),
        );
        Ok(())
    }
}

#[async_trait]
impl TablePolicy for Billings {
    async fn scope(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::View => {
                Condition::all().add(customer_billings::Column::BillingName.ne("secret"))
            }
            _ => Condition::all(),
        })
    }
}

impl EntityPolicy for Billings {}

type Notes = DefaultRepo<customer_notes::Entity>;

/// Customers (soft delete): the billing address (hard delete, NOT NULL foreign key) and a note
/// (hard delete, nullable foreign key).
struct Customers;

impl Customers {
    const BILLING: HasOneOf<Self, Billings> =
        HasOneOf::new("billing", customer_billings::Column::CustomerId);
    const NOTE: HasOneOf<Self, Notes> = HasOneOf::new("note", customer_notes::Column::CustomerId);
}

impl Repo for Customers {
    type Entity = customers::Entity;

    fn initialize(e: RepoConfig<'_, customers::Entity>) -> RepoConfig<'_, customers::Entity> {
        e.conventions()
            .association(Self::BILLING)
            .association(Self::NOTE)
    }
}

impl TablePolicy for Customers {}
impl EntityPolicy for Customers {}

const ALL: &[&str] = &[
    "entity.customers.*",
    "entity.customer_billings.*",
    "entity.customer_notes.*",
    "entity.master_tags.*",
    "entity.order_items.*",
    "entity.orders.*",
];

fn single_context(db: &DatabaseConnection, patterns: &[&str]) -> (Context, Log) {
    let changes = Log::default();
    let mut r = registry();
    r.add(Customers);
    r.add(Billings).conventions();
    r.add(Notes::new()).conventions();
    r.observe(Changes(changes.clone()));
    r.verify();
    (context(db, identity(patterns), r), changes)
}

fn without<'a>(patterns: &[&'a str], entity: &str, granted: &[&'a str]) -> Vec<&'a str> {
    let all = format!("entity.{entity}.*");
    patterns
        .iter()
        .copied()
        .filter(|p| *p != all)
        .chain(granted.iter().copied())
        .collect()
}

fn billing(name: &str) -> customer_billings::ActiveModel {
    customer_billings::ActiveModel {
        billing_name: Set(name.to_string()),
        ..Default::default()
    }
}

fn new_customer(name: &str) -> customers::ActiveModel {
    customers::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    }
}

async fn insert_billing(
    db: &DatabaseConnection,
    customer_id: i64,
    name: &str,
) -> customer_billings::Model {
    customer_billings::ActiveModel {
        customer_id: Set(customer_id),
        billing_name: Set(name.to_string()),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn billings_of(db: &DatabaseConnection, customer_id: i64) -> Vec<customer_billings::Model> {
    customer_billings::Entity::find()
        .filter(customer_billings::Column::CustomerId.eq(customer_id))
        .order_by_asc(customer_billings::Column::Id)
        .all(db)
        .await
        .unwrap()
}

async fn insert_note(
    db: &DatabaseConnection,
    customer_id: i64,
    body: &str,
) -> customer_notes::Model {
    customer_notes::ActiveModel {
        customer_id: Set(Some(customer_id)),
        body: Set(body.to_string()),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn note(db: &DatabaseConnection, id: i64) -> customer_notes::Model {
    customer_notes::Entity::find_by_id(id)
        .one(db)
        .await
        .unwrap()
        .unwrap()
}

fn is_db_error<T: std::fmt::Debug>(result: &Result<T, RepoError>, text: &str) -> bool {
    matches!(result, Err(RepoError::Db(DbErr::Custom(m))) if m.contains(text))
}

fn is_forbidden<T: std::fmt::Debug>(result: &Result<T, RepoError>) -> bool {
    matches!(result, Err(RepoError::Forbidden))
}

// ---- hasOne ----

#[tokio::test]
async fn delete_follows_the_row_lifecycle_and_nullify_keeps_the_row() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let (ctx, changes) = single_context(&db, ALL);
    let customers_repo = ctx.repo::<Customers>();
    let billing_of = customers_repo.has_one(Customers::BILLING, customer.id);

    let res = billing_of.delete().await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    let res = billing_of.nullify().await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    let row = insert_billing(&db, customer.id, "請求先").await;
    let res = billing_of.nullify().await;
    assert_eq!(codes(res), [("billing".to_string(), "required")]);
    assert_eq!(billings_of(&db, customer.id).await, [row]);
    billing_of.delete().await.unwrap();
    assert!(billings_of(&db, customer.id).await.is_empty());
    assert_eq!(changes.take(), ["customer_billings:delete"]);

    let kept = insert_note(&db, customer.id, "連絡は午後").await;
    customers_repo
        .has_one(Customers::NOTE, customer.id)
        .nullify()
        .await
        .unwrap();
    assert_eq!(note(&db, kept.id).await.customer_id, None);
    assert_eq!(changes.take(), ["customer_notes:edit"]);
}

#[tokio::test]
async fn the_row_must_be_the_only_one_of_the_parent() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let first = insert_note(&db, customer.id, "1").await;
    let (ctx, _) = single_context(&db, ALL);
    let note_of = ctx
        .repo::<Customers>()
        .has_one(Customers::NOTE, customer.id);
    assert_eq!(note_of.current().await.unwrap(), Some(first));

    insert_note(&db, customer.id, "2").await;
    let res = note_of.current().await;
    assert!(is_db_error(&res, "more than one row"), "{res:?}");
    let res = note_of
        .update(customer_notes::ActiveModel {
            body: Set("3".to_string()),
            ..Default::default()
        })
        .await;
    assert!(is_db_error(&res, "more than one row"), "{res:?}");
}

#[tokio::test]
async fn insert_adds_the_row_with_the_parent_key_and_touches_the_parent() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let (ctx, changes) = single_context(&db, ALL);
    let billing_of = ctx
        .repo::<Customers>()
        .has_one(Customers::BILLING, customer.id);

    assert_eq!(billing_of.current().await.unwrap(), None);
    let added = billing_of.insert(billing("請求先")).await.unwrap();
    assert_eq!(added.customer_id, customer.id);
    assert_eq!(
        billings_of(&db, customer.id).await,
        std::slice::from_ref(&added)
    );
    assert_eq!(billing_of.current().await.unwrap(), Some(added.clone()));
    assert_eq!(changes.take(), ["customer_billings:add"]);
    assert_ne!(
        raw_customer(&db, customer.id).await.unwrap().modified,
        past(),
        "the parent is touched"
    );

    let mut keyed = billing("外部キーあり");
    keyed.customer_id = Set(customer.id);
    let res = billing_of.insert(keyed).await;
    assert!(
        matches!(&res, Err(RepoError::ManagedColumn(c)) if c == "customer_id"),
        "{res:?}"
    );
    assert_eq!(
        codes(billing_of.insert(billing("二つ目")).await),
        [("billing".to_string(), "duplicate")]
    );
    assert_eq!(billings_of(&db, customer.id).await, [added]);
    assert!(changes.take().is_empty());
}

#[tokio::test]
async fn a_row_error_is_keyed_by_the_association_name() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let (ctx, _) = single_context(&db, ALL);
    let billing_of = ctx
        .repo::<Customers>()
        .has_one(Customers::BILLING, customer.id);

    assert_eq!(
        codes(billing_of.insert(billing("ng")).await),
        [("billing.billing_name".to_string(), "ng")]
    );
    assert_eq!(
        codes(billing_of.set(billing("ng")).await),
        [("billing.billing_name".to_string(), "ng")]
    );
    assert!(billings_of(&db, customer.id).await.is_empty());
}

#[tokio::test]
async fn update_changes_the_current_row() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let (ctx, changes) = single_context(&db, ALL);
    let billing_of = ctx
        .repo::<Customers>()
        .has_one(Customers::BILLING, customer.id);
    let res = billing_of.update(billing("無い")).await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");

    let current = insert_billing(&db, customer.id, "請求先").await;
    let someone = insert_customer(&db, "別の顧客", true).await;
    let other = insert_billing(&db, someone.id, "別の請求先").await;
    let same = billing_of.update(billing("請求先")).await.unwrap();
    assert_eq!(same, current, "the same value writes nothing");
    assert!(changes.take().is_empty());
    assert_eq!(
        raw_customer(&db, customer.id).await.unwrap().modified,
        past()
    );

    let mut elsewhere = billing("付け替え");
    elsewhere.id = Set(other.id);
    let res = billing_of.update(elsewhere).await;
    assert!(
        matches!(&res, Err(RepoError::ManagedColumn(c)) if c == "id"),
        "{res:?}"
    );

    let updated = billing_of.update(billing("新しい請求先")).await.unwrap();
    assert_eq!(
        (updated.id, updated.billing_name.as_str()),
        (current.id, "新しい請求先")
    );
    assert_eq!(changes.take(), ["customer_billings:edit"]);
    assert_ne!(
        raw_customer(&db, customer.id).await.unwrap().modified,
        past()
    );
    assert_eq!(billings_of(&db, someone.id).await, [other]);
}

#[tokio::test]
async fn set_updates_the_current_row_or_adds_one() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let someone = insert_customer(&db, "別の顧客", true).await;
    let other = insert_billing(&db, someone.id, "別の請求先").await;
    let (ctx, changes) = single_context(&db, ALL);
    let billing_of = ctx
        .repo::<Customers>()
        .has_one(Customers::BILLING, customer.id);

    let added = billing_of.set(billing("請求先")).await.unwrap();
    assert_eq!(added.customer_id, customer.id);
    let merged = billing_of.set(billing("重ねる")).await.unwrap();
    assert_eq!(
        (merged.id, merged.billing_name.as_str()),
        (added.id, "重ねる")
    );
    let mut own = billing("主キーあり");
    own.id = Set(added.id);
    let keyed = billing_of.set(own).await.unwrap();
    assert_eq!(
        (keyed.id, keyed.billing_name.as_str()),
        (added.id, "主キーあり")
    );
    let mut elsewhere = billing("付け替え");
    elsewhere.id = Set(other.id);
    let res = billing_of.set(elsewhere).await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");

    assert_eq!(billings_of(&db, customer.id).await, [keyed]);
    assert_eq!(billings_of(&db, someone.id).await, [other]);
    assert_eq!(
        changes.take(),
        [
            "customer_billings:add",
            "customer_billings:edit",
            "customer_billings:edit"
        ]
    );
}

#[tokio::test]
async fn a_hidden_row_refuses_every_operation() {
    let db = db().await;
    for hidden in ["secret", "other_tenant"] {
        let customer = insert_customer(&db, "顧客", true).await;
        let row = insert_billing(&db, customer.id, hidden).await;
        let (ctx, changes) = single_context(&db, ALL);
        let billing_of = ctx
            .repo::<Customers>()
            .has_one(Customers::BILLING, customer.id);

        let res = billing_of.current().await;
        assert!(is_forbidden(&res), "{hidden}: {res:?}");
        let res = billing_of.insert(billing("請求先")).await;
        assert!(is_forbidden(&res), "{hidden}: {res:?}");
        let res = billing_of.update(billing("変更")).await;
        assert!(is_forbidden(&res), "{hidden}: {res:?}");
        let res = billing_of.set(billing("重ねる")).await;
        assert!(is_forbidden(&res), "{hidden}: {res:?}");
        let res = billing_of.delete().await;
        assert!(is_forbidden(&res), "{hidden}: {res:?}");
        let res = billing_of.nullify().await;
        assert!(is_forbidden(&res), "{hidden}: {res:?}");
        assert_eq!(billings_of(&db, customer.id).await, [row]);
        assert!(changes.take().is_empty());
    }
}

#[tokio::test]
async fn a_new_parent_can_only_add_its_row() {
    let db = db().await;
    let (ctx, _) = single_context(&db, ALL);
    let customers_repo = ctx.repo::<Customers>();

    let mut edit = customers_repo
        .insert_relations(new_customer("新しい顧客"))
        .await
        .unwrap();
    let mut billing_of = edit.has_one(Customers::BILLING);
    billing_of.insert(billing("請求先")).await.unwrap();
    let res = billing_of.update(billing("変更")).await;
    assert!(is_forbidden(&res), "{res:?}");
    let res = billing_of.set(billing("重ねる")).await;
    assert!(is_forbidden(&res), "{res:?}");
    let res = billing_of.delete().await;
    assert!(is_forbidden(&res), "{res:?}");
    let res = billing_of.nullify().await;
    assert!(is_forbidden(&res), "{res:?}");
    assert!(edit.finish().await.is_err());
    assert!(
        customer_billings::Entity::find()
            .all(&*db)
            .await
            .unwrap()
            .is_empty()
    );

    let mut edit = customers_repo
        .insert_relations(new_customer("次の顧客"))
        .await
        .unwrap();
    let added = edit
        .has_one(Customers::BILLING)
        .set(billing("請求先"))
        .await
        .unwrap();
    let saved = edit.finish().await.unwrap();
    assert_eq!(billings_of(&db, saved.id).await, [added]);
}

#[tokio::test]
async fn the_row_needs_its_own_permissions_and_the_parent_edit() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;

    let no_add = without(
        ALL,
        "customer_billings",
        &[
            "entity.customer_billings.view",
            "entity.customer_billings.edit",
            "entity.customer_billings.delete",
        ],
    );
    let (ctx, _) = single_context(&db, &no_add);
    let res = ctx
        .repo::<Customers>()
        .has_one(Customers::BILLING, customer.id)
        .insert(billing("請求先"))
        .await;
    assert!(is_forbidden(&res), "{res:?}");

    let no_parent_edit = without(ALL, "customers", &["entity.customers.view"]);
    let (ctx, _) = single_context(&db, &no_parent_edit);
    let res = ctx
        .repo::<Customers>()
        .has_one(Customers::BILLING, customer.id)
        .insert(billing("請求先"))
        .await;
    assert!(is_forbidden(&res), "{res:?}");
    assert!(billings_of(&db, customer.id).await.is_empty());
}

// ---- belongsTo ----

/// Customers as a belongsTo target: `scope(View)` hides "secret".
struct People;

impl Repo for People {
    type Entity = customers::Entity;
}

#[async_trait]
impl TablePolicy for People {
    async fn scope(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::View => Condition::all().add(customers::Column::Name.ne("secret")),
            _ => Condition::all(),
        })
    }
}

impl EntityPolicy for People {}

fn open_people(_ctx: &Context, q: LoadQuery<People>) -> FinderFuture<'_, People> {
    Box::pin(async move { Ok(q.filter(customers::Column::Name.ne("closed"))) })
}

/// Orders (NOT NULL foreign key) point at a customer that is not "closed".
struct Orders;

impl Orders {
    const CUSTOMER: BelongsToOf<Self, People> =
        BelongsToOf::new("customer", orders::Column::CustomerId).finder(open_people);
}

impl Repo for Orders {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.conventions().association(Self::CUSTOMER)
    }
}

impl TablePolicy for Orders {}
impl EntityPolicy for Orders {}

/// Notes point at their customer through a nullable foreign key.
struct OwnedNotes;

impl OwnedNotes {
    const OWNER: BelongsToOf<Self, People> =
        BelongsToOf::new("owner", customer_notes::Column::CustomerId);
}

impl Repo for OwnedNotes {
    type Entity = customer_notes::Entity;

    fn initialize(
        e: RepoConfig<'_, customer_notes::Entity>,
    ) -> RepoConfig<'_, customer_notes::Entity> {
        e.conventions().association(Self::OWNER)
    }
}

impl TablePolicy for OwnedNotes {}
impl EntityPolicy for OwnedNotes {}

fn belongs_context(db: &DatabaseConnection, patterns: &[&str]) -> (Context, Log) {
    let changes = Log::default();
    let mut r = registry();
    r.add(Orders);
    r.add(OwnedNotes);
    r.add(People).conventions();
    r.observe(Changes(changes.clone()));
    r.verify();
    (context(db, identity(patterns), r), changes)
}

#[tokio::test]
async fn select_points_the_parent_at_a_chosen_row() {
    let mut db = db().await;
    let order = insert_order(&db, "注文").await;
    let next = insert_customer(&db, "次の顧客", true).await;
    let sql = record_sql(&mut db);
    let (ctx, changes) = belongs_context(&db, ALL);
    let orders_repo = ctx.repo::<Orders>();

    let mut edit = orders_repo
        .edit_relations_if(order.id, orders::Column::Modified.eq(order.modified))
        .await
        .unwrap();
    let chosen = edit
        .belongs_to(Orders::CUSTOMER)
        .select(next.id)
        .await
        .unwrap();
    assert_eq!(chosen.customer_id, next.id);
    assert_ne!(chosen.modified, past());
    let saved = edit.finish().await.unwrap();
    assert_eq!(saved, chosen);
    assert_eq!(raw_order(&db, order.id).await, saved);
    assert_eq!(
        writes(&sql.take()).len(),
        1,
        "the parent is written once, without a touch"
    );
    assert_eq!(changes.take(), ["orders:edit"]);

    let again = orders_repo
        .belongs_to(Orders::CUSTOMER, order.id)
        .select(next.id)
        .await
        .unwrap();
    assert_eq!(again, saved, "the same row writes nothing");
    assert!(writes(&sql.take()).is_empty());
    assert!(changes.take().is_empty());
}

#[tokio::test]
async fn select_takes_only_a_row_the_association_can_point_at() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let deleted = insert_customer(&db, "削除済み", false).await;
    let secret = insert_customer(&db, "secret", true).await;
    let closed = insert_customer(&db, "closed", true).await;
    let (ctx, changes) = belongs_context(&db, ALL);
    let customer_of = ctx.repo::<Orders>().belongs_to(Orders::CUSTOMER, order.id);
    for id in [deleted.id, secret.id, closed.id, closed.id + 100] {
        assert_eq!(
            codes(customer_of.select(id).await),
            [("customer".to_string(), "invalid_ref")],
            "{id}"
        );
    }
    assert_eq!(raw_order(&db, order.id).await, order);
    assert!(changes.take().is_empty());

    let next = insert_customer(&db, "次の顧客", true).await;
    let no_edit = without(ALL, "orders", &["entity.orders.view"]);
    let (ctx, _) = belongs_context(&db, &no_edit);
    let res = ctx
        .repo::<Orders>()
        .belongs_to(Orders::CUSTOMER, order.id)
        .select(next.id)
        .await;
    assert!(is_forbidden(&res), "{res:?}");
    assert_eq!(raw_order(&db, order.id).await, order);
}

#[tokio::test]
async fn clear_sets_a_nullable_key_to_null() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let owned = insert_note(&db, customer.id, "メモ").await;
    let order = insert_order(&db, "注文").await;
    let (ctx, changes) = belongs_context(&db, ALL);
    let owner_of = ctx
        .repo::<OwnedNotes>()
        .belongs_to(OwnedNotes::OWNER, owned.id);

    let cleared = owner_of.clear().await.unwrap();
    assert_eq!(cleared.customer_id, None);
    assert_eq!(note(&db, owned.id).await, cleared);
    assert_eq!(changes.take(), ["customer_notes:edit"]);
    let again = owner_of.clear().await.unwrap();
    assert_eq!(again, cleared, "a null key writes nothing");
    assert!(changes.take().is_empty());
    let back = owner_of.select(customer.id).await.unwrap();
    assert_eq!(back.customer_id, Some(customer.id));

    let res = ctx
        .repo::<Orders>()
        .belongs_to(Orders::CUSTOMER, order.id)
        .clear()
        .await;
    assert_eq!(codes(res), [("customer".to_string(), "required")]);
    assert_eq!(raw_order(&db, order.id).await, order);
}

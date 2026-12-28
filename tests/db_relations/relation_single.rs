//! hasOne and belongsTo operations: the one current row of a hasOne, and the row a belongsTo
//! points at.

use crate::common::Conventions;
use crate::common::PlainDome;
use cakedome::Context;
use cakedome::association::{BelongsToOf, FinderFuture, HasOneOf, LoadQuery};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::FieldErrors;
use cakedome::policy::Action;
use cakedome::repo::{FindOptions, FindQuery, RepoError};
use cakedome::validate::ValidationInput;
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, IntoActiveModel,
    QueryFilter, QueryOrder,
};

use crate::common::registry;
use crate::entities::{customer_billings, customer_notes, customers, orders};
use crate::relation_edit::{Changes, codes, writes};
use crate::support::{
    Log, context, db, insert_billing, insert_customer, insert_note, insert_order_of_new_customer,
    is_usage_error_with, past, raw_customer, raw_order, record_sql, user,
};

/// Billing addresses (hard delete, NOT NULL foreign key): `row_access(View)` hides "secret",
/// `before_find` hides "other_tenant" and `validate` refuses "ng".
struct Billings;

#[async_trait]
impl Dome for Billings {
    type Entity = customer_billings::Entity;

    crate::common::can_by_user!();

    async fn validate(
        &self,
        input: &ValidationInput<'_, customer_billings::Entity>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        if matches!(&input.after.billing_name, Set(name) if name == "ng") {
            errors.add("billing_name", "ng", "使えない名前");
        }
        Ok(())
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

    async fn row_access(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::View => {
                Condition::all().add(customer_billings::Column::BillingName.ne("secret"))
            }
            _ => Condition::all(),
        })
    }
}

type Notes = PlainDome<customer_notes::Entity>;

/// Customers (soft delete): the billing address (hard delete, NOT NULL foreign key) and a note
/// (hard delete, nullable foreign key).
struct Customers;

impl Customers {
    const BILLING: HasOneOf<Self, Billings> =
        HasOneOf::new("billing", customer_billings::Column::CustomerId);
    const NOTE: HasOneOf<Self, Notes> = HasOneOf::new("note", customer_notes::Column::CustomerId);
}

impl Dome for Customers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.conventions()
            .association(Self::BILLING)
            .association(Self::NOTE)
    }
}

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
    (context(db, user(patterns), r), changes)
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

async fn billings_of(db: &DatabaseConnection, customer_id: i64) -> Vec<customer_billings::Model> {
    customer_billings::Entity::find()
        .filter(customer_billings::Column::CustomerId.eq(customer_id))
        .order_by_asc(customer_billings::Column::Id)
        .all(db)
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
    insert_note(&db, customer.id, "1").await;
    insert_note(&db, customer.id, "2").await;
    let (ctx, _) = single_context(&db, ALL);
    let note_of = ctx
        .repo::<Customers>()
        .has_one(Customers::NOTE, customer.id);

    let res = note_of
        .update(customer_notes::ActiveModel {
            body: Set("3".to_string()),
            ..Default::default()
        })
        .await;
    assert!(is_usage_error_with(&res, "more than one row"), "{res:?}");
    let res = note_of.delete().await;
    assert!(is_usage_error_with(&res, "more than one row"), "{res:?}");
}

#[tokio::test]
async fn insert_adds_the_row_with_the_parent_key() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let (ctx, changes) = single_context(&db, ALL);
    let billing_of = ctx
        .repo::<Customers>()
        .has_one(Customers::BILLING, customer.id);

    let mut keyed = billing("請求先");
    keyed.customer_id = Set(customer.id + 1);
    let res = billing_of.insert(keyed.clone()).await;
    assert!(
        matches!(&res, Err(RepoError::ManagedColumn(c)) if c == "customer_id"),
        "{res:?}"
    );
    keyed.customer_id = Set(customer.id);
    let added = billing_of.insert(keyed).await.unwrap();
    assert_eq!(added.customer_id, customer.id);
    assert_eq!(
        billings_of(&db, customer.id).await,
        std::slice::from_ref(&added)
    );
    assert_eq!(changes.take(), ["customer_billings:add"]);
    assert_eq!(
        raw_customer(&db, customer.id).await.unwrap().modified,
        past(),
        "the parent is not written"
    );

    match billing_of.insert(billing("二つ目")).await {
        Err(RepoError::Validation(errors)) => {
            let error = &errors.0["billing"][0];
            assert_eq!(error.code, "duplicate");
            assert_eq!(error.message, "This is a duplicate");
        }
        other => panic!("expected Validation: {other:?}"),
    }
    assert_eq!(billings_of(&db, customer.id).await, [added]);
    assert!(changes.take().is_empty());
}

#[tokio::test]
async fn the_foreign_key_can_only_be_that_of_the_parent() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let empty = insert_customer(&db, "メモの無い顧客", true).await;
    let someone = insert_customer(&db, "別の顧客", true).await;
    let own = insert_note(&db, customer.id, "メモ").await;
    let other = insert_note(&db, someone.id, "別のメモ").await;
    let (ctx, changes) = single_context(&db, ALL);
    let repo = ctx.repo::<Customers>();
    let of_customer = repo.has_one(Customers::NOTE, customer.id);
    let of_empty = repo.has_one(Customers::NOTE, empty.id);
    let moved = |customer_id| customer_notes::ActiveModel {
        customer_id: Set(customer_id),
        body: Set("変更".to_string()),
        ..Default::default()
    };

    for wrong in [Some(someone.id), Some(someone.id + 500), None] {
        for res in [
            of_customer.update(moved(wrong)).await,
            of_empty.insert(moved(wrong)).await,
        ] {
            assert!(
                matches!(&res, Err(RepoError::ManagedColumn(c)) if c == "customer_id"),
                "{wrong:?}: {res:?}"
            );
        }
    }
    let rows = customer_notes::Entity::find().order_by_asc(customer_notes::Column::Id);
    assert_eq!(rows.all(&*db).await.unwrap(), [own.clone(), other]);
    assert!(changes.take().is_empty());

    let updated = of_customer.update(moved(Some(customer.id))).await.unwrap();
    assert_eq!(
        (updated.id, updated.customer_id),
        (own.id, Some(customer.id))
    );
}

#[tokio::test]
async fn an_insert_with_a_taken_key_never_updates_that_row() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let (ctx, changes) = single_context(&db, ALL);
    for name in ["別の請求先", "secret"] {
        let someone = insert_customer(&db, "別の顧客", true).await;
        let other = insert_billing(&db, someone.id, name).await;
        let taken = customer_billings::ActiveModel {
            id: Set(other.id),
            ..billing("請求先")
        };

        let res = ctx
            .repo::<Customers>()
            .has_one(Customers::BILLING, customer.id)
            .insert(taken)
            .await;

        assert!(matches!(res, Err(RepoError::Duplicate)), "{name}: {res:?}");
        assert_eq!(billings_of(&db, someone.id).await, [other]);
        assert!(billings_of(&db, customer.id).await.is_empty());
        assert!(changes.take().is_empty());
    }
}

#[tokio::test]
async fn a_row_error_is_keyed_by_the_column_name() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let (ctx, _) = single_context(&db, ALL);
    let billing_of = ctx
        .repo::<Customers>()
        .has_one(Customers::BILLING, customer.id);

    assert_eq!(
        codes(billing_of.insert(billing("ng")).await),
        [("billing_name".to_string(), "ng")]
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
    let tx = ctx.begin().await.unwrap();
    let in_tx = tx.repo::<Customers>();
    let res = in_tx
        .has_one(Customers::BILLING, customer.id)
        .update(elsewhere)
        .await;
    assert!(
        matches!(&res, Err(RepoError::ManagedColumn(c)) if c == "id"),
        "{res:?}"
    );
    tx.commit().await.unwrap();
    assert_eq!(
        billings_of(&db, customer.id).await,
        std::slice::from_ref(&current)
    );

    let updated = billing_of.update(billing("新しい請求先")).await.unwrap();
    assert_eq!(
        (updated.id, updated.billing_name.as_str()),
        (current.id, "新しい請求先")
    );
    assert_eq!(changes.take(), ["customer_billings:edit"]);
    assert_eq!(
        raw_customer(&db, customer.id).await.unwrap().modified,
        past(),
        "the parent is not written"
    );
    assert_eq!(billings_of(&db, someone.id).await, [other]);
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

        let res = billing_of.insert(billing("請求先")).await;
        assert!(is_forbidden(&res), "{hidden}: {res:?}");
        let res = billing_of.update(billing("変更")).await;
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
async fn the_row_needs_its_own_permissions_and_the_parents_view() {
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

    let no_parent_view = without(ALL, "customers", &["entity.customers.edit"]);
    let (ctx, _) = single_context(&db, &no_parent_view);
    let res = ctx
        .repo::<Customers>()
        .has_one(Customers::BILLING, customer.id)
        .insert(billing("請求先"))
        .await;
    assert!(is_forbidden(&res), "{res:?}");
    assert!(billings_of(&db, customer.id).await.is_empty());

    let parent_view = without(ALL, "customers", &["entity.customers.view"]);
    let (ctx, _) = single_context(&db, &parent_view);
    ctx.repo::<Customers>()
        .has_one(Customers::BILLING, customer.id)
        .insert(billing("請求先"))
        .await
        .unwrap();
    assert_eq!(billings_of(&db, customer.id).await.len(), 1);
}

// ---- belongsTo ----

/// Customers as a belongsTo target: `row_access(View)` hides "secret".
struct People;

#[async_trait]
impl Dome for People {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    async fn row_access(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::View => Condition::all().add(customers::Column::Name.ne("secret")),
            _ => Condition::all(),
        })
    }
}

fn open_people(_ctx: &Context, q: LoadQuery<People>) -> FinderFuture<'_, People> {
    Box::pin(async move { Ok(q.filter(customers::Column::Name.ne("closed"))) })
}

/// Orders (NOT NULL foreign key) point at a customer that is not "closed".
struct Orders;

impl Orders {
    const CUSTOMER: BelongsToOf<Self, People> =
        BelongsToOf::new("customer", orders::Column::CustomerId).finder(open_people);
}

impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::CUSTOMER)
    }
}

/// Notes point at their customer through a nullable foreign key.
struct OwnedNotes;

impl OwnedNotes {
    const OWNER: BelongsToOf<Self, People> =
        BelongsToOf::new("owner", customer_notes::Column::CustomerId);
}

impl Dome for OwnedNotes {
    type Entity = customer_notes::Entity;

    crate::common::can_by_user!();

    fn initialize(
        e: DomeConfig<'_, customer_notes::Entity>,
    ) -> DomeConfig<'_, customer_notes::Entity> {
        e.conventions().association(Self::OWNER)
    }
}

fn belongs_context(db: &DatabaseConnection, patterns: &[&str]) -> (Context, Log) {
    let changes = Log::default();
    let mut r = registry();
    r.add(Orders);
    r.add(OwnedNotes);
    r.add(People).conventions();
    r.observe(Changes(changes.clone()));
    r.verify();
    (context(db, user(patterns), r), changes)
}

#[tokio::test]
async fn select_points_the_parent_at_a_chosen_row() {
    let mut db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
    let next = insert_customer(&db, "次の顧客", true).await;
    let sql = record_sql(&mut db);
    let (ctx, changes) = belongs_context(&db, ALL);
    let orders_repo = ctx.repo::<Orders>();

    let customer_of = orders_repo.belongs_to(Orders::CUSTOMER, order.id);
    let saved = customer_of.select(next.id).await.unwrap();
    assert_eq!(saved.customer_id, next.id);
    assert_ne!(saved.modified, past());
    assert_eq!(raw_order(&db, order.id).await, saved);
    assert_eq!(writes(&sql.take()).len(), 1, "the row is written once");
    assert_eq!(changes.take(), ["orders:edit"]);

    let again = customer_of.select(next.id).await.unwrap();
    assert_eq!(again, saved, "the same row writes nothing");
    assert!(writes(&sql.take()).is_empty());
    assert!(changes.take().is_empty());
}

#[tokio::test]
async fn select_takes_only_a_row_the_association_can_point_at() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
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

/// Orders that share their primary key with a customer.
struct KeyedOrders;

impl KeyedOrders {
    const CUSTOMER: BelongsToOf<Self, People> = BelongsToOf::new("customer", orders::Column::Id);
}

impl Dome for KeyedOrders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::CUSTOMER)
    }
}

#[tokio::test]
async fn select_does_not_change_a_primary_key_that_is_also_the_foreign_key() {
    let db = db().await;
    let mut orders = Vec::new();
    for name in ["1", "2"] {
        let order = insert_order_of_new_customer(&db, name).await;
        assert_eq!(order.customer_id, order.id);
        orders.push(order);
    }
    let mut r = registry();
    r.add(People).conventions();
    r.add(KeyedOrders);
    r.verify();
    let ctx = context(&db, user(ALL), r);
    let repo = ctx.repo::<KeyedOrders>();
    let customer_of = repo.belongs_to(KeyedOrders::CUSTOMER, orders[0].id);

    let moved = customer_of.select(orders[1].id).await;
    let same = customer_of.select(orders[0].id).await.unwrap();
    let read = repo
        .find()
        .order_by_asc(orders::Column::Id)
        .contain(KeyedOrders::CUSTOMER)
        .all()
        .await
        .unwrap();

    assert!(
        matches!(&moved, Err(RepoError::ManagedColumn(column)) if column == "id"),
        "{moved:?}"
    );
    assert_eq!(same, orders[0]);
    assert_eq!(read.len(), orders.len());
    for (row, order) in read.iter().zip(&orders) {
        assert_eq!(**row, *order);
        let customer = row.related(KeyedOrders::CUSTOMER).unwrap();
        assert_eq!(customer.unwrap().id, order.id);
    }
}

/// Notes that refer to a customer by its account number, which several customers can share.
struct NumberedNotes;

fn trading(_ctx: &Context, q: LoadQuery<Numbered>) -> FinderFuture<'_, Numbered> {
    Box::pin(async move { Ok(q.filter(customers::Column::Name.eq("trading"))) })
}

type Numbered = PlainDome<customers::Entity>;

impl NumberedNotes {
    const TRADING: BelongsToOf<Self, Numbered> =
        BelongsToOf::new("trading", customer_notes::Column::CustomerId)
            .binding_key(customers::Column::AccountNo)
            .finder(trading);
}

impl Dome for NumberedNotes {
    type Entity = customer_notes::Entity;

    crate::common::can_by_user!();

    fn initialize(
        e: DomeConfig<'_, customer_notes::Entity>,
    ) -> DomeConfig<'_, customer_notes::Entity> {
        e.conventions().association(Self::TRADING)
    }
}

#[tokio::test]
async fn select_checks_the_chosen_row_and_not_another_with_the_same_binding_value() {
    let db = db().await;
    let numbered = async |name: &str, active: bool| {
        let mut row = insert_customer(&db, name, active).await.into_active_model();
        row.account_no = Set(Some(42));
        row.update(&*db).await.unwrap().id
    };
    let stopped = numbered("stopped", true).await;
    let deleted = numbered("trading", false).await;
    let note = customer_notes::ActiveModel {
        body: Set("note".to_string()),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    };
    let note = note.insert(&*db).await.unwrap();
    let mut r = registry();
    r.add(Numbered::new()).conventions();
    r.add(NumberedNotes);
    r.verify();
    let ctx = context(&db, user(ALL), r);
    let customer_of = ctx
        .repo::<NumberedNotes>()
        .belongs_to(NumberedNotes::TRADING, note.id);

    for id in [stopped, deleted] {
        let refused = customer_of.select(id).await;
        assert_eq!(
            codes(refused),
            [("trading".to_string(), "invalid_ref")],
            "{id}"
        );
    }
    let open = numbered("trading", true).await;
    let saved = customer_of.select(open).await.unwrap();
    assert_eq!(saved.customer_id, Some(42));
}

#[tokio::test]
async fn clear_sets_a_nullable_key_to_null() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let owned = insert_note(&db, customer.id, "メモ").await;
    let order = insert_order_of_new_customer(&db, "注文").await;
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

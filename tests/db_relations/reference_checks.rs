//! A save checks a belongsTo foreign key once against the target's own visibility, without the
//! `finder` of any association on the column. `belongs_to(..).select` also applies the `finder` of
//! the association it was given, and only that one.

use crate::common::{Conventions, PlainDome};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use cakedome::Context;
use cakedome::association::{BelongsToOf, FinderFuture, HasManyOf, LoadQuery};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::policy::Action;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::Query;
use sea_orm::{ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, EntityTrait};

use crate::common::registry;
use crate::entities::{customers, orders};
use crate::support::{context, db, in_transaction, insert_customer, insert_order, user};

const ALL: &[&str] = &["entity.*"];

/// Counts the calls of `corporate`.
#[derive(Clone, Default)]
struct FinderCalls(Arc<AtomicUsize>);

/// Customers named "法人…".
fn corporate(ctx: &Context, q: LoadQuery<Customers>) -> FinderFuture<'_, Customers> {
    Box::pin(async move {
        if let Some(calls) = ctx.extension::<FinderCalls>() {
            calls.0.fetch_add(1, Ordering::SeqCst);
        }
        Ok(q.filter(customers::Column::Name.like("法人%")))
    })
}

/// Customers; "secret" is outside `row_access(View)`.
struct Customers;

#[async_trait]
impl Dome for Customers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        t.conventions()
    }

    async fn row_access(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::View => Condition::all().add(customers::Column::Name.ne("secret")),
            _ => Condition::all(),
        })
    }
}

/// Orders with only the corporate customer on `customer_id`.
struct CorporateOrders;

impl CorporateOrders {
    const CORPORATE_CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("corporate_customer", orders::Column::CustomerId).finder(corporate);
}

impl Dome for CorporateOrders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions().association(Self::CORPORATE_CUSTOMER)
    }
}

/// Orders with the corporate customer and the plain customer on `customer_id`.
struct Orders;

impl Orders {
    const CORPORATE_CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("corporate_customer", orders::Column::CustomerId).finder(corporate);
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
}

impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions()
            .association(Self::CORPORATE_CUSTOMER)
            .association(Self::CUSTOMER)
    }
}

/// Extension: the customer who gets the order between the read and the write of a save, as from
/// another connection.
struct MovesTo(i64);

struct MovedOrders;

impl MovedOrders {
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    const OF_CUSTOMER: HasManyOf<Customers, Self> =
        HasManyOf::new("orders", orders::Column::CustomerId);
}

#[async_trait]
impl Dome for MovedOrders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions().association(Self::CUSTOMER)
    }

    async fn before_save(
        &self,
        ctx: &Context,
        _am: &mut orders::ActiveModel,
        _mode: WriteMode,
        _before: Option<&orders::Model>,
    ) -> Result<(), RepoError> {
        if let Some(MovesTo(customer)) = ctx.extension() {
            let moves = format!("UPDATE orders SET customer_id = {customer}");
            ctx.conn().execute_unprepared(&moves).await?;
        }
        Ok(())
    }
}

fn counted_context<D: Dome>(db: &DatabaseConnection, dome: D) -> (Context, FinderCalls) {
    let calls = FinderCalls::default();
    let mut r = registry();
    r.add(Customers);
    r.add(dome);
    r.verify();
    let ctx = context(db, user(ALL), r).with_extension(calls.clone());
    (ctx, calls)
}

fn order_for(customer: i64) -> orders::ActiveModel {
    orders::ActiveModel {
        customer_id: Set(customer),
        title: Set("注文".to_string()),
        ..Default::default()
    }
}

fn customer_of(customer: i64) -> orders::ActiveModel {
    orders::ActiveModel {
        customer_id: Set(customer),
        ..Default::default()
    }
}

/// The error codes by key of a validation error.
fn codes<T: std::fmt::Debug>(res: Result<T, RepoError>) -> Vec<(String, &'static str)> {
    match res {
        Err(RepoError::Validation(errors)) => errors
            .0
            .into_iter()
            .flat_map(|(key, list)| list.into_iter().map(move |e| (key.clone(), e.code)))
            .collect(),
        other => panic!("expected a validation error: {other:?}"),
    }
}

async fn customer_ids(db: &DatabaseConnection) -> Vec<i64> {
    orders::Entity::find()
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|o| o.customer_id)
        .collect()
}

#[tokio::test]
async fn a_save_with_only_a_finder_association_does_not_apply_the_finder() {
    let db = db().await;
    let person = insert_customer(&db, "個人", true).await;
    let other = insert_customer(&db, "別の個人", true).await;
    let secret = insert_customer(&db, "secret", true).await;
    let (ctx, calls) = counted_context(&db, CorporateOrders);
    let repo = ctx.repo::<CorporateOrders>();

    let order = repo.insert(order_for(person.id)).await.unwrap();
    repo.update(order.id, customer_of(other.id)).await.unwrap();
    let hidden = repo.update(order.id, customer_of(secret.id)).await;

    assert_eq!(codes(hidden), [("customer_id".to_string(), "invalid_ref")]);
    assert_eq!(customer_ids(&db).await, [other.id]);
    assert_eq!(calls.0.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_save_with_two_associations_on_the_key_checks_it_once_without_a_finder() {
    let db = db().await;
    let person = insert_customer(&db, "個人", true).await;
    let other = insert_customer(&db, "別の個人", true).await;
    let secret = insert_customer(&db, "secret", true).await;
    let (ctx, calls) = counted_context(&db, Orders);
    let repo = ctx.repo::<Orders>();

    let order = repo.insert(order_for(person.id)).await.unwrap();
    repo.update(order.id, customer_of(other.id)).await.unwrap();
    let hidden = repo.update(order.id, customer_of(secret.id)).await;
    let missing = repo.insert(order_for(secret.id + 100)).await;

    assert_eq!(codes(hidden), [("customer_id".to_string(), "invalid_ref")]);
    assert_eq!(codes(missing), [("customer_id".to_string(), "invalid_ref")]);
    assert_eq!(customer_ids(&db).await, [other.id]);
    assert_eq!(calls.0.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn select_applies_the_finder_of_the_given_association_only() {
    let db = db().await;
    let person = insert_customer(&db, "個人", true).await;
    let other = insert_customer(&db, "別の個人", true).await;
    let company = insert_customer(&db, "法人A", true).await;
    let (ctx, calls) = counted_context(&db, Orders);
    let repo = ctx.repo::<Orders>();
    let order = repo.insert(order_for(person.id)).await.unwrap();

    let plain = repo
        .belongs_to(Orders::CUSTOMER, order.id)
        .select(other.id)
        .await
        .unwrap();
    assert_eq!(plain.customer_id, other.id);
    assert_eq!(calls.0.load(Ordering::SeqCst), 0);

    let refused = repo
        .belongs_to(Orders::CORPORATE_CUSTOMER, order.id)
        .select(person.id)
        .await;
    assert_eq!(
        codes(refused),
        [("corporate_customer".to_string(), "invalid_ref")]
    );
    assert_eq!(customer_ids(&db).await, [other.id]);

    let chosen = repo
        .belongs_to(Orders::CORPORATE_CUSTOMER, order.id)
        .select(company.id)
        .await
        .unwrap();
    assert_eq!(chosen.customer_id, company.id);
    assert!(calls.0.load(Ordering::SeqCst) > 0);
}

/// Customers that declare their orders.
struct Owners;

impl Owners {
    const ORDERS: HasManyOf<Self, PlainOrders> =
        HasManyOf::new("orders", orders::Column::CustomerId);
}

impl Dome for Owners {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        t.conventions().association(Self::ORDERS)
    }
}

type PlainOrders = PlainDome<orders::Entity>;

#[tokio::test]
async fn an_association_of_the_parent_adds_no_check_to_a_save_of_the_child() {
    let db = db().await;
    let mut r = registry();
    r.add(Owners);
    r.add(PlainOrders::new()).conventions();
    r.verify();
    let ctx = context(&db, user(ALL), r);

    ctx.repo::<PlainOrders>()
        .insert(order_for(999))
        .await
        .unwrap();

    assert_eq!(customer_ids(&db).await, [999]);
}

/// Orders whose `before_save` writes the customer of the current row again.
struct SameCustomerOrders;

#[async_trait]
impl Dome for SameCustomerOrders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions()
            .association(BelongsToOf::<Self, Customers>::new(
                "customer",
                orders::Column::CustomerId,
            ))
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut orders::ActiveModel,
        _mode: WriteMode,
        before: Option<&orders::Model>,
    ) -> Result<(), RepoError> {
        if let Some(before) = before {
            am.customer_id = Set(before.customer_id);
        }
        Ok(())
    }
}

#[tokio::test]
async fn a_hook_can_write_the_current_reference_to_a_row_no_longer_selectable() {
    let db = db().await;
    let (ctx, _calls) = counted_context(&db, SameCustomerOrders);
    for (name, active) in [("削除済み", false), ("secret", true)] {
        let customer = insert_customer(&db, name, active).await;
        let order = insert_order(&db, customer.id, "注文").await;
        let changes = orders::ActiveModel {
            title: Set("変更".to_string()),
            ..Default::default()
        };

        let updated = ctx
            .repo::<SameCustomerOrders>()
            .update(order.id, changes)
            .await
            .unwrap();

        assert_eq!(
            (updated.title.as_str(), updated.customer_id),
            ("変更", customer.id)
        );
    }
}

/// The key has a value that the save neither read nor wrote. It could also be computed by the
/// database, so it is checked like one.
#[tokio::test]
async fn a_key_that_another_save_changes_meanwhile_is_checked_after_the_write() {
    for through_parent in [false, true] {
        for hidden in [false, true] {
            let db = db().await;
            let customer = insert_customer(&db, "customer", true).await;
            let other = if hidden { "secret" } else { "other" };
            let other = insert_customer(&db, other, true).await;
            let order = insert_order(&db, customer.id, "before").await;
            let mut r = registry();
            r.add(Customers).association(MovedOrders::OF_CUSTOMER);
            r.add(MovedOrders);
            r.verify();
            let ctx = context(&db, user(ALL), r).with_extension(MovesTo(other.id));

            let changes = orders::ActiveModel {
                title: Set("after".to_string()),
                ..Default::default()
            };
            let saved = in_transaction(&ctx, async |tx| {
                if through_parent {
                    let customers = tx.repo::<Customers>();
                    let orders = customers.has_many(MovedOrders::OF_CUSTOMER, customer.id);
                    orders.update(order.id, changes).await
                } else {
                    tx.repo::<MovedOrders>().update(order.id, changes).await
                }
            })
            .await;

            let case = format!("through the parent: {through_parent}, hidden: {hidden}");
            let expected = if hidden {
                let refused = codes(saved);
                assert_eq!(
                    refused,
                    [("customer_id".to_string(), "invalid_ref")],
                    "{case}"
                );
                (customer.id, "before")
            } else {
                saved.unwrap();
                (other.id, "after")
            };
            let left = orders::Entity::find_by_id(order.id)
                .one(&*db)
                .await
                .unwrap();
            let left = left.unwrap();
            assert_eq!((left.customer_id, left.title.as_str()), expected, "{case}");
        }
    }
}

/// Customers that can be viewed until they have an order.
struct NewCustomers;

#[async_trait]
impl Dome for NewCustomers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        let mut with_order = Query::select();
        with_order
            .column(orders::Column::CustomerId)
            .from(orders::Entity);
        Ok(Condition::all().add(customers::Column::Id.not_in_subquery(with_order)))
    }
}

struct FirstOrders;

impl Dome for FirstOrders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions()
            .association(BelongsToOf::<Self, NewCustomers>::new(
                "customer",
                orders::Column::CustomerId,
            ))
    }
}

#[tokio::test]
async fn a_given_key_is_not_checked_again_after_the_write() {
    let db = db().await;
    let first = insert_customer(&db, "first", true).await;
    let second = insert_customer(&db, "second", true).await;
    let mut r = registry();
    r.add(NewCustomers).conventions();
    r.add(FirstOrders);
    r.verify();
    let ctx = context(&db, user(ALL), r);
    let repo = ctx.repo::<FirstOrders>();

    // The order itself hides its customer.
    let order = repo.insert(order_for(first.id)).await.unwrap();
    let again = repo.insert(order_for(first.id)).await;
    assert_eq!(codes(again), [("customer_id".to_string(), "invalid_ref")]);
    repo.update(order.id, customer_of(second.id)).await.unwrap();

    assert_eq!(customer_ids(&db).await, [second.id]);
}

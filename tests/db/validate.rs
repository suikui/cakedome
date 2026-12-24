//! `Dome::validate` can read the database, and its errors are returned together.

use crate::common::Conventions;
use crate::common::PlainDome;

use cakedome::Context;
use cakedome::association::BelongsToOf;
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::FieldErrors;
use cakedome::repo::RepoError;
use cakedome::validate::ValidationInput;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, PaginatorTrait, Set};

use crate::common::registry;
use crate::entities::{customers, orders};
use crate::support::{
    context, customer_row, db, insert_customer, insert_order, new_customer, raw_order, user,
};

type Customers = PlainDome<customers::Entity>;

/// Refuses an empty title, and a new customer whose account is closed (`account_no` is 0).
struct Orders;

impl Orders {
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
}

#[async_trait]
impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .unique([orders::Column::Title])
            .association(Self::CUSTOMER)
    }

    async fn validate(
        &self,
        input: &ValidationInput<'_, orders::Entity>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        if input.after.title.try_as_ref().is_some_and(String::is_empty) {
            errors.add("title", "required", "Enter a title");
        }
        if let Set(id) = input.after.customer_id {
            let customer = input.ctx.repo::<Customers>().get(id).await?;
            if customer.account_no == Some(0) {
                errors.add("customer_id", "closed", "The account is closed");
            }
        }
        Ok(())
    }
}

fn orders_context(db: &DatabaseConnection) -> Context {
    let mut r = registry();
    r.add(Customers::new()).conventions();
    r.add(Orders);
    r.verify();
    context(db, user(&["entity.*"]), r)
}

async fn insert_closed(db: &DatabaseConnection) -> customers::Model {
    customers::ActiveModel {
        account_no: Set(Some(0)),
        ..customer_row("closed")
    }
    .insert(db)
    .await
    .unwrap()
}

fn order(customer_id: i64, title: &str) -> orders::ActiveModel {
    orders::ActiveModel {
        customer_id: Set(customer_id),
        title: Set(title.to_string()),
        ..Default::default()
    }
}

fn codes<T: std::fmt::Debug>(res: Result<T, RepoError>) -> Vec<(String, &'static str)> {
    match res {
        Err(RepoError::Validation(errors)) => errors
            .0
            .iter()
            .flat_map(|(field, list)| list.iter().map(move |e| (field.clone(), e.code)))
            .collect(),
        other => panic!("expected Validation: {other:?}"),
    }
}

#[tokio::test]
async fn errors_that_need_the_database_are_returned_with_the_others() {
    let db = db().await;
    let open = insert_customer(&db, "open", true).await;
    let closed = insert_closed(&db).await;
    insert_order(&db, open.id, "").await;
    let current = insert_order(&db, open.id, "current").await;
    let ctx = orders_context(&db);
    let repo = ctx.repo::<Orders>();
    let all = [
        ("customer_id".to_string(), "closed"),
        ("title".to_string(), "required"),
        ("title".to_string(), "unique"),
    ];

    assert_eq!(codes(repo.insert(order(closed.id, "")).await), all);
    let refused = repo.update(current.id, order(closed.id, "")).await;
    assert_eq!(codes(refused), all);

    assert_eq!(orders::Entity::find().count(&*db).await.unwrap(), 2);
    assert_eq!(raw_order(&db, current.id).await, current);
    repo.insert(order(open.id, "new")).await.unwrap();
}

#[tokio::test]
async fn an_err_is_returned_as_it_is_and_fails_the_transaction() {
    let db = db().await;
    let ctx = orders_context(&db);
    let tx = ctx.begin().await.unwrap();

    let res = tx.repo::<Orders>().insert(order(9999, "")).await;

    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    assert!(tx.commit().await.is_err());
    assert_eq!(orders::Entity::find().count(&*db).await.unwrap(), 0);
}

#[tokio::test]
async fn it_reads_the_rows_its_transaction_has_written() {
    let db = db().await;
    let ctx = orders_context(&db);
    let tx = ctx.begin().await.unwrap();
    let mut closing = new_customer("closing");
    closing.account_no = Set(Some(0));
    let customer = tx.repo::<Customers>().insert(closing).await.unwrap();

    let res = tx.repo::<Orders>().insert(order(customer.id, "a")).await;

    assert_eq!(codes(res), [("customer_id".to_string(), "closed")]);
}

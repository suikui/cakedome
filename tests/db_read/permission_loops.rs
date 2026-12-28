//! A permission method that reads its own Dome is asked again by that read. A loop that never ends is
//! an error instead of a stack overflow, which would end the whole process.

use std::sync::Arc;

use cakedome::Context;
use cakedome::dome::Dome;
use cakedome::policy::{Action, ColumnAccess};
use cakedome::registry::Registry;
use cakedome::repo::{Loaded, RepoError};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, Condition, DatabaseConnection, Set};

use crate::common::Conventions;
use crate::entities::{customers, master_tags, orders};
use crate::support::{context, db, insert_customer, is_usage_error_with, new_customer, user};

/// Asks its own table whether the user may do something.
struct CanReadsItself;

#[async_trait]
impl Dome for CanReadsItself {
    type Entity = customers::Entity;

    async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(ctx.repo::<Self>().find().count().await? > 0)
    }
}

/// The same in a transaction of its own.
struct CanReadsItselfInTransaction;

#[async_trait]
impl Dome for CanReadsItselfInTransaction {
    type Entity = customers::Entity;

    async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        let tx = ctx.begin().await?;
        let count = tx.repo::<Self>().find().count().await?;
        tx.commit().await?;
        Ok(count > 0)
    }
}

struct RowsReadItself;

#[async_trait]
impl Dome for RowsReadItself {
    type Entity = customers::Entity;

    async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(true)
    }

    async fn row_access(&self, ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        let first = ctx.repo::<Self>().find().first().await?;
        Ok(Condition::all().add(customers::Column::Id.gte(first.map_or(0, |row| row.id))))
    }
}

struct ColumnsReadItself;

#[async_trait]
impl Dome for ColumnsReadItself {
    type Entity = customers::Entity;

    async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(true)
    }

    async fn column_access(
        &self,
        ctx: &Context,
    ) -> Result<ColumnAccess<customers::Entity>, RepoError> {
        let repo = ctx.repo::<Self>();
        let rows = repo.find().all().await?;
        repo.to_json(&rows).await?;
        Ok(ColumnAccess::all())
    }
}

/// `CustomersOfTags` and `TagsOfCustomers` ask each other.
struct CustomersOfTags;

#[async_trait]
impl Dome for CustomersOfTags {
    type Entity = customers::Entity;

    async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(ctx.repo::<TagsOfCustomers>().find().count().await? > 0)
    }
}

struct TagsOfCustomers;

#[async_trait]
impl Dome for TagsOfCustomers {
    type Entity = master_tags::Entity;

    async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(ctx.repo::<CustomersOfTags>().find().count().await? > 0)
    }
}

/// The Context the permission methods look things up with.
struct Lookups(Context);

/// Reads itself with a Context that may read everything, so the loop ends.
struct CanLooksUp;

#[async_trait]
impl Dome for CanLooksUp {
    type Entity = customers::Entity;

    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        match ctx.extension::<Lookups>() {
            // Only for View, which is answered before a save takes the one connection of SQLite.
            Some(Lookups(all)) if action == Action::View => {
                Ok(all.repo::<Self>().find().count().await? > 0)
            }
            _ => Ok(true),
        }
    }

    // The question for one action may ask the one for another.
    async fn row_access(&self, ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        if action == Action::View {
            return Ok(Condition::all());
        }
        let first = ctx.repo::<Self>().find().first().await?;
        Ok(Condition::all().add(customers::Column::Id.eq(first.map_or(0, |row| row.id))))
    }
}

/// Readable when there is a customer.
struct OrdersOfCustomers;

#[async_trait]
impl Dome for OrdersOfCustomers {
    type Entity = orders::Entity;

    async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(ctx.repo::<CanLooksUp>().find().count().await? > 0)
    }
}

fn of<D: Dome>(db: &DatabaseConnection, dome: D) -> Context {
    let mut r = Registry::new();
    r.add(dome).conventions();
    context(db, user(&[]), r)
}

fn with_lookups(db: &DatabaseConnection) -> Context {
    let mut r = Registry::new();
    r.add(CanLooksUp).conventions();
    r.add(OrdersOfCustomers).conventions();
    let registry = Arc::new(r);
    let lookups = Context::new(db.clone(), registry.clone());
    Context::new(db.clone(), registry).with_extension(Lookups(lookups))
}

fn is_loop<T>(res: &Result<T, RepoError>, method: &str) -> bool {
    is_usage_error_with(res, &format!("customers: {method}"))
}

#[tokio::test]
async fn can_that_reads_its_own_dome_is_an_error() {
    let db = db().await;
    let c = insert_customer(&db, "a", true).await;
    let ctx = of(&db, CanReadsItself);
    let repo = ctx.repo::<CanReadsItself>();

    let read = repo.get(c.id).await;
    assert!(is_loop(&read, "can(view)"), "{read:?}");
    let asked = repo.can(Action::Delete).await;
    // The read inside asks for View, whatever the first question was.
    assert!(is_loop(&asked, "can(view)"), "{asked:?}");
    let saved = repo.insert(new_customer("b")).await;
    assert!(is_loop(&saved, "can(view)"), "{saved:?}");
    // The answer is not kept: the next read is refused in the same way.
    let again = repo.find().all().await;
    assert!(is_loop(&again, "can(view)"), "{again:?}");
}

#[tokio::test]
async fn a_loop_through_a_transaction_inside_can_ends() {
    let db = db().await;
    let ctx = of(&db, CanReadsItselfInTransaction);

    let read = ctx
        .repo::<CanReadsItselfInTransaction>()
        .find()
        .count()
        .await;

    // The second one would begin in the transaction of the first.
    let Err(RepoError::Db(error)) = read else {
        panic!("{read:?}");
    };
    assert!(
        error.to_string().contains("transactions do not nest"),
        "{error}"
    );
}

#[tokio::test]
async fn row_access_that_reads_its_own_dome_is_an_error() {
    let db = db().await;
    let c = insert_customer(&db, "a", true).await;
    let ctx = of(&db, RowsReadItself);
    let repo = ctx.repo::<RowsReadItself>();

    let read = repo.get(c.id).await;
    assert!(is_loop(&read, "row_access(view)"), "{read:?}");
    let changes = customers::ActiveModel {
        name: Set("b".to_string()),
        ..Default::default()
    };
    let saved = repo.update(c.id, changes).await;
    assert!(is_loop(&saved, "row_access(view)"), "{saved:?}");
}

#[tokio::test]
async fn column_access_that_reads_its_own_dome_is_an_error() {
    let db = db().await;
    let c = insert_customer(&db, "a", true).await;
    let ctx = of(&db, ColumnsReadItself);

    let json = ctx
        .repo::<ColumnsReadItself>()
        .to_json_one(&Loaded::from(c))
        .await;

    assert!(is_loop(&json, "column_access"), "{json:?}");
}

#[tokio::test]
async fn two_domes_that_ask_each_other_are_an_error() {
    let db = db().await;
    let mut r = Registry::new();
    r.add(CustomersOfTags).conventions();
    r.add(TagsOfCustomers).conventions();
    let ctx = context(&db, user(&[]), r);

    let read = ctx.repo::<CustomersOfTags>().find().all().await;
    assert!(is_loop(&read, "can(view)"), "{read:?}");
    let read = ctx.repo::<TagsOfCustomers>().find().all().await;
    assert!(
        is_usage_error_with(&read, "master_tags: can(view)"),
        "{read:?}"
    );
}

#[tokio::test]
async fn a_lookup_that_ends_is_allowed() {
    let db = db().await;
    let first = insert_customer(&db, "a", true).await;
    let second = insert_customer(&db, "b", true).await;
    let ctx = with_lookups(&db);
    let repo = ctx.repo::<CanLooksUp>();
    let changes = || customers::ActiveModel {
        name: Set("c".to_string()),
        ..Default::default()
    };

    assert_eq!(repo.find().count().await.unwrap(), 2);
    assert_eq!(repo.update(first.id, changes()).await.unwrap().name, "c");
    let outside = repo.update(second.id, changes()).await;
    assert!(matches!(outside, Err(RepoError::NotFound)), "{outside:?}");
}

#[tokio::test]
async fn reads_at_the_same_time_are_not_a_loop() {
    let db = db().await;
    insert_customer(&db, "a", true).await;
    let ctx = with_lookups(&db);
    let count = || async { ctx.repo::<OrdersOfCustomers>().find().count().await };

    let counts = tokio::join!(count(), count(), count(), count(), count(), count());

    for count in [counts.0, counts.1, counts.2, counts.3, counts.4, counts.5] {
        assert_eq!(count.unwrap(), 0);
    }
}

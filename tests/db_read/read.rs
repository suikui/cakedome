//! Conditions always applied on read (permission, soft delete, row_access), and `Find` order/count.

use crate::common::Conventions;
use crate::common::PlainDome;
use cakedome::Context;
use cakedome::dome::Dome;
use cakedome::policy::Action;
use cakedome::repo::{Loaded, RepoError};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter};

use crate::common::registry;
use crate::entities::customers;
use crate::support::{context, db, insert_customer, record_sql, user};

type Customers = PlainDome<customers::Entity>;

fn customers_registry() -> cakedome::registry::Registry {
    let mut r = registry();
    r.add(Customers::new()).conventions();
    r
}

fn names(rows: &[Loaded<customers::Model>]) -> Vec<&str> {
    rows.iter().map(|r| r.name.as_str()).collect()
}

struct ScopedCustomers;

#[async_trait]
impl Dome for ScopedCustomers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all().add(customers::Column::Name.starts_with("a")))
    }
}

#[tokio::test]
async fn find_requires_view_permission() {
    let db = db().await;
    let ctx = context(&db, user(&["entity.customers.edit"]), customers_registry());

    let all = ctx.repo::<Customers>().find().all().await;
    let count = ctx.repo::<Customers>().find().count().await;
    let subquery = ctx
        .repo::<Customers>()
        .find()
        .subquery(customers::Column::Id)
        .await;

    assert!(matches!(all, Err(RepoError::Forbidden)), "{all:?}");
    assert!(matches!(count, Err(RepoError::Forbidden)), "{count:?}");
    assert!(
        matches!(subquery, Err(RepoError::Forbidden)),
        "{subquery:?}"
    );
}

#[tokio::test]
async fn soft_deleted_rows_are_not_read() {
    let db = db().await;
    insert_customer(&db, "b", true).await;
    insert_customer(&db, "a", true).await;
    let deleted = insert_customer(&db, "c", false).await;
    let ctx = context(&db, user(&["entity.customers.view"]), customers_registry());
    let repo = ctx.repo::<Customers>();

    let rows = repo
        .find()
        .order_by_asc(customers::Column::Name)
        .all()
        .await
        .unwrap();
    assert_eq!(names(&rows), ["a", "b"]);
    assert_eq!(repo.find().count().await.unwrap(), 2);
    let res = repo.get(deleted.id).await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
}

#[tokio::test]
async fn row_access_applies_to_find_count_and_get() {
    let db = db().await;
    let apple = insert_customer(&db, "apple", true).await;
    let banana = insert_customer(&db, "banana", true).await;
    let mut r = registry();
    r.add(ScopedCustomers).conventions();
    let ctx = context(&db, user(&["entity.customers.view"]), r);
    let repo = ctx.repo::<ScopedCustomers>();

    assert_eq!(names(&repo.find().all().await.unwrap()), ["apple"]);
    assert_eq!(repo.find().count().await.unwrap(), 1);
    assert_eq!(repo.get(apple.id).await.unwrap(), apple);
    let res = repo.get(banana.id).await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
}

#[tokio::test]
async fn caller_or_condition_cannot_escape_row_access() {
    let db = db().await;
    insert_customer(&db, "apple", true).await;
    insert_customer(&db, "banana", true).await;
    let mut r = registry();
    r.add(ScopedCustomers).conventions();
    let ctx = context(&db, user(&["entity.customers.view"]), r);

    let rows = ctx
        .repo::<ScopedCustomers>()
        .find()
        .filter(
            Condition::any()
                .add(customers::Column::Name.eq("apple"))
                .add(customers::Column::Name.eq("banana")),
        )
        .all()
        .await
        .unwrap();

    assert_eq!(names(&rows), ["apple"]);
}

#[tokio::test]
async fn all_count_and_subquery_select_the_same_rows() {
    let db = db().await;
    let apple = insert_customer(&db, "apple", true).await;
    insert_customer(&db, "avocado", true).await;
    insert_customer(&db, "apricot", false).await;
    insert_customer(&db, "banana", true).await;
    let mut r = registry();
    r.add(ScopedCustomers).conventions();
    let ctx = context(&db, user(&["entity.customers.view"]), r);
    let find = || {
        ctx.repo::<ScopedCustomers>()
            .find()
            .filter(customers::Column::Name.ne("avocado"))
    };

    let all: Vec<i64> = find().all().await.unwrap().iter().map(|c| c.id).collect();
    let count = find().count().await.unwrap();
    let sub = find().subquery(customers::Column::Id).await.unwrap();
    let mut by_subquery: Vec<i64> = customers::Entity::find()
        .filter(customers::Column::Id.in_subquery(sub))
        .all(&*db)
        .await
        .unwrap()
        .iter()
        .map(|c| c.id)
        .collect();
    by_subquery.sort();

    assert_eq!(all, [apple.id]);
    assert_eq!(count, 1);
    assert_eq!(by_subquery, [apple.id]);
}

#[tokio::test]
async fn an_offset_without_a_limit_reads_all_the_rows_after_it() {
    let db = db().await;
    for name in ["n1", "n2", "n3"] {
        insert_customer(&db, name, true).await;
    }
    let ctx = context(&db, user(&["entity.customers.view"]), customers_registry());
    let find = || {
        let repo = ctx.repo::<Customers>();
        repo.find().order_by_asc(customers::Column::Name)
    };

    assert_eq!(names(&find().offset(1).all().await.unwrap()), ["n2", "n3"]);
    assert!(find().offset(3).all().await.unwrap().is_empty());
}

/// SQLite and PostgreSQL take them as signed integers.
#[tokio::test]
async fn a_limit_or_offset_past_the_largest_signed_integer_reads_as_that_integer() {
    let db = db().await;
    for name in ["n1", "n2", "n3"] {
        insert_customer(&db, name, true).await;
    }
    let ctx = context(&db, user(&["entity.customers.view"]), customers_registry());
    let find = || {
        let repo = ctx.repo::<Customers>();
        repo.find().order_by_asc(customers::Column::Name)
    };

    let rest = find().limit(u64::MAX).offset(1).all().await.unwrap();
    assert_eq!(names(&rest), ["n2", "n3"]);
    for offset in [1 << 63, u64::MAX] {
        assert!(find().offset(offset).all().await.unwrap().is_empty());
        assert!(find().offset(offset).first().await.unwrap().is_none());
    }
}

#[tokio::test]
async fn count_ignores_limit_and_offset() {
    let db = db().await;
    for name in ["n1", "n2", "n3", "n4", "n5"] {
        insert_customer(&db, name, true).await;
    }
    let ctx = context(&db, user(&["entity.customers.view"]), customers_registry());
    let repo = ctx.repo::<Customers>();

    let rows = repo
        .find()
        .order_by_desc(customers::Column::Name)
        .limit(2)
        .offset(1)
        .all()
        .await
        .unwrap();
    let count = repo.find().limit(2).offset(1).count().await.unwrap();

    assert_eq!(names(&rows), ["n4", "n3"]);
    assert_eq!(count, 5);
}

#[tokio::test]
async fn first_reads_one_row_of_what_all_reads() {
    let mut db = db().await;
    for name in ["a1", "a2", "a3"] {
        insert_customer(&db, name, true).await;
    }
    insert_customer(&db, "a0", false).await;
    insert_customer(&db, "b1", true).await;
    let sql = record_sql(&mut db);
    let mut r = registry();
    r.add(ScopedCustomers).conventions();
    let ctx = context(&db, user(&["entity.customers.view"]), r);
    let repo = ctx.repo::<ScopedCustomers>();
    let find = || repo.find().order_by_asc(customers::Column::Name);
    let name = |row: Option<Loaded<customers::Model>>| row.map(|row| row.into_model().name);

    assert_eq!(name(find().first().await.unwrap()).as_deref(), Some("a1"));
    let read = sql.take();
    assert_eq!(read.len(), 1, "{read:?}");
    assert!(read[0].contains("LIMIT"), "{read:?}");

    let last = repo.find().order_by_desc(customers::Column::Name);
    assert_eq!(name(last.first().await.unwrap()).as_deref(), Some("a3"));
    let second = find().offset(1).first().await.unwrap();
    assert_eq!(name(second).as_deref(), Some("a2"));
    let deleted = find().with_deleted().first().await.unwrap();
    assert_eq!(name(deleted).as_deref(), Some("a0"));
    for limit in [0, 2] {
        let row = find().limit(limit).first().await.unwrap();
        assert_eq!(name(row).as_deref(), Some("a1"), "limit {limit}");
    }
    let none = find().filter(customers::Column::Name.eq("b1"));
    let none = none.first().await.unwrap();
    assert_eq!(none.map(Loaded::into_model), None);
}

#[tokio::test]
async fn first_requires_view_permission() {
    let db = db().await;
    let ctx = context(&db, user(&["entity.customers.edit"]), customers_registry());

    let first = ctx.repo::<Customers>().find().first().await;

    assert!(matches!(first, Err(RepoError::Forbidden)), "{first:?}");
}

//! Queries that `Find::into_select` and `Repo::scope` hand to SeaORM keep the permissions of the
//! rows.

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::policy::Action;
use cakedome::registry::Registry;
use cakedome::repo::{FindOptions, FindQuery, Repo, RepoError};
use sea_orm::entity::prelude::*;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::{Expr, ExprTrait};
use sea_orm::{
    Condition, DatabaseConnection, DbBackend, DerivePartialModel, JoinType, QueryOrder,
    QuerySelect, Set,
};
use std::sync::Arc;

use crate::support::{Log, create_table, db, is_usage_error_with};

mod orders {
    use super::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "sq_orders")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub customer_id: i64,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub sales: String,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub status: String,
        pub total: i64,
        pub is_archived: bool,
        pub is_deleted: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::customers::Entity",
            from = "Column::CustomerId",
            to = "super::customers::Column::Id"
        )]
        Customer,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

mod customers {
    use super::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "sq_customers")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub name: String,
        pub is_secret: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

#[derive(DerivePartialModel, Debug, PartialEq)]
#[sea_orm(entity = "orders::Entity")]
struct Short {
    id: i64,
    status: String,
}

/// The user, by the name in `orders.sales`.
struct Sales(&'static str);

/// Read the archived orders too.
#[derive(Clone, Copy)]
struct Archived;

/// A user sees their own orders, edits those in draft and deletes those that were cancelled.
struct Orders(Log);

impl Orders {
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
}

#[async_trait]
impl Dome for Orders {
    type Entity = orders::Entity;

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.soft_deleted_when_true(orders::Column::IsDeleted)
            .association(Self::CUSTOMER)
    }

    async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(ctx.extension::<Sales>().is_some())
    }

    async fn row_access(&self, ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        self.0.push(action.as_str());
        let sales = ctx.extension::<Sales>().map(|sales| sales.0);
        let own = Condition::all().add(orders::Column::Sales.eq(sales));
        Ok(match action {
            Action::Edit => own.add(orders::Column::Status.eq("draft")),
            Action::Delete => own.add(orders::Column::Status.eq("cancelled")),
            _ => own,
        })
    }

    async fn before_find(
        &self,
        _ctx: &Context,
        query: &mut FindQuery<orders::Entity>,
        options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        if options.get::<Archived>().is_none() {
            query.filter(orders::Column::IsArchived.eq(false));
        }
        query.order_by_desc(orders::Column::Total);
        Ok(())
    }
}

struct Customers;

impl Customers {
    const ORDERS: HasManyOf<Self, Orders> = HasManyOf::new("orders", orders::Column::CustomerId);
}

#[async_trait]
impl Dome for Customers {
    type Entity = customers::Entity;

    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.association(Self::ORDERS)
    }

    async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(true)
    }

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all().add(customers::Column::IsSecret.eq(false)))
    }
}

/// Orders 1 to 4 are open to Ann: 1 and 3 in draft, 2 sent, 4 cancelled. Of the others, which are
/// all in draft, 5 is deleted, 6 is archived and 7 is Bob's.
async fn orders_of_ann(db: &DatabaseConnection) -> (Context, Log) {
    create_table(db, customers::Entity).await;
    create_table(db, orders::Entity).await;
    let customers = [("Acme", false), ("Secret", true)];
    for (name, is_secret) in customers {
        let row = customers::ActiveModel {
            name: Set(name.to_string()),
            is_secret: Set(is_secret),
            ..Default::default()
        };
        row.insert(db).await.unwrap();
    }
    for (id, customer_id, status) in [
        (1, 1, "draft"),
        (2, 1, "sent"),
        (3, 2, "draft"),
        (4, 1, "cancelled"),
        (5, 1, "draft"),
        (6, 1, "draft"),
        (7, 1, "draft"),
    ] {
        let row = orders::ActiveModel {
            customer_id: Set(customer_id),
            sales: Set(if id == 7 { "bob" } else { "ann" }.to_string()),
            status: Set(status.to_string()),
            total: Set(10 * id),
            is_archived: Set(id == 6),
            is_deleted: Set(id == 5),
            ..Default::default()
        };
        assert_eq!(row.insert(db).await.unwrap().id, id);
    }
    let (r, log) = domes();
    let ctx = Context::new(db.clone(), r).with_extension(Sales("ann"));
    (ctx, log)
}

fn domes() -> (Arc<Registry>, Log) {
    let log = Log::default();
    let mut r = Registry::new();
    r.add(Orders(log.clone()));
    r.add(Customers);
    r.verify();
    (Arc::new(r), log)
}

/// The id and the total of every order in the table.
async fn totals(db: &DatabaseConnection) -> Vec<(i64, i64)> {
    let rows = orders::Entity::find().order_by_asc(orders::Column::Id);
    let rows = rows.all(db).await.unwrap();
    rows.iter().map(|row| (row.id, row.total)).collect()
}

fn ids(rows: &[orders::Model]) -> Vec<i64> {
    rows.iter().map(|row| row.id).collect()
}

#[tokio::test]
async fn sums_groups_and_partial_rows_take_only_the_visible_ones() {
    let db = db().await;
    let (ctx, _) = orders_of_ann(&db).await;
    let repo = ctx.repo::<Orders>();
    let conn = ctx.conn();

    // The sum of a BIGINT is a decimal on PostgreSQL and MySQL.
    let integer = match db.get_database_backend() {
        DbBackend::MySql => "SIGNED",
        _ => "BIGINT",
    };
    let total = Expr::col((orders::Entity, orders::Column::Total));
    let sums: Vec<(i64, i64, i64)> = repo
        .find()
        .into_select()
        .await
        .unwrap()
        .select_only()
        .column(orders::Column::CustomerId)
        .column_as(orders::Column::Id.count(), "orders")
        .column_as(total.sum().cast_as(integer), "total")
        .group_by(orders::Column::CustomerId)
        .order_by_asc(orders::Column::CustomerId)
        .into_tuple()
        .all(&conn)
        .await
        .unwrap();
    assert_eq!(sums, [(1, 3, 70), (2, 1, 30)]);

    let select = repo.find().filter(orders::Column::Status.eq("draft"));
    let short: Vec<Short> = select
        .into_select()
        .await
        .unwrap()
        .order_by_asc(orders::Column::Id)
        .into_partial_model()
        .all(&conn)
        .await
        .unwrap();
    let draft = |id| Short {
        id,
        status: "draft".to_string(),
    };
    assert_eq!(short, [draft(1), draft(3)]);

    let select = repo.find().into_select().await.unwrap();
    let pages = select.order_by_asc(orders::Column::Id).paginate(&conn, 3);
    assert_eq!(pages.num_items().await.unwrap(), 4);
    assert_eq!(ids(&pages.fetch_page(1).await.unwrap()), [4]);
}

#[tokio::test]
async fn into_select_keeps_the_conditions_of_the_find_and_not_its_order_and_limit() {
    let db = db().await;
    let (ctx, _) = orders_of_ann(&db).await;
    let conn = ctx.conn();
    let repo = ctx.repo::<Orders>();
    let read = async |find: cakedome::repo::Find<'_, Orders>| {
        let select = find.into_select().await.unwrap();
        let rows = select.order_by_asc(orders::Column::Id).all(&conn).await;
        ids(&rows.unwrap())
    };

    let limited = repo.find().order_by_desc(orders::Column::Id);
    assert_eq!(read(limited.limit(1).offset(1)).await, [1, 2, 3, 4]);
    assert_eq!(read(repo.find().lock_exclusive()).await, [1, 2, 3, 4]);
    assert_eq!(read(repo.find().has(Orders::CUSTOMER)).await, [1, 2, 4]);
    assert_eq!(read(repo.find().only_deleted()).await, [5]);
    assert_eq!(read(repo.find().with_deleted()).await, [1, 2, 3, 4, 5]);
    let archived = ctx.repo::<Orders>().option(Archived);
    assert_eq!(read(archived.find()).await, [1, 2, 3, 4, 6]);

    let contained = repo.find().contain(Orders::CUSTOMER).into_select().await;
    assert_eq!(contained.unwrap().all(&conn).await.unwrap().len(), 4);
}

#[tokio::test]
async fn a_condition_added_later_reaches_no_other_row() {
    let db = db().await;
    let (ctx, _) = orders_of_ann(&db).await;
    let conn = ctx.conn();
    let repo = ctx.repo::<Orders>();
    let every = || Condition::any().add(orders::Column::Id.is_in(1..=7));

    let select = repo.find().into_select().await.unwrap();
    let rows = select.filter(every()).all(&conn).await.unwrap();
    assert_eq!(rows.len(), 4);

    let update = orders::Entity::update_many()
        .col_expr(orders::Column::Total, Expr::value(0))
        .filter(every())
        .filter(repo.scope(Action::Edit).await.unwrap());
    assert_eq!(update.exec(&conn).await.unwrap().rows_affected, 2);
    assert_eq!(
        totals(&db).await,
        [(1, 0), (2, 20), (3, 0), (4, 40), (5, 50), (6, 60), (7, 70)]
    );
}

#[tokio::test]
async fn scope_has_the_rows_of_its_action() {
    let db = db().await;
    let (ctx, log) = orders_of_ann(&db).await;
    let conn = ctx.conn();
    let repo = ctx.repo::<Orders>();
    let read = async |repo: &Repo<'_, Orders>, action: Action| {
        let found = orders::Entity::find().filter(repo.scope(action).await.unwrap());
        let rows = found.order_by_asc(orders::Column::Id).all(&conn).await;
        ids(&rows.unwrap())
    };

    assert_eq!(read(&repo, Action::View).await, [1, 2, 3, 4]);
    assert_eq!(read(&repo, Action::Edit).await, [1, 3]);
    assert_eq!(read(&repo, Action::Delete).await, [4]);
    assert_eq!(log.take(), ["view", "edit", "delete"]);
    let archived = ctx.repo::<Orders>().option(Archived);
    assert_eq!(read(&archived, Action::Edit).await, [1, 3, 6]);

    let add = repo.scope(Action::Add).await;
    assert!(is_usage_error_with(&add, "can(Action::Add)"), "{add:?}");
}

#[tokio::test]
async fn an_update_and_a_delete_of_many_rows_join_the_transaction() {
    let db = db().await;
    let (ctx, _) = orders_of_ann(&db).await;

    let add_one = async |ctx: &Context| {
        let editable = ctx.repo::<Orders>().scope(Action::Edit).await.unwrap();
        let total = Expr::col(orders::Column::Total);
        let update = orders::Entity::update_many()
            .col_expr(orders::Column::Total, total.add(1))
            .filter(editable);
        update.exec(&ctx.conn()).await.unwrap().rows_affected
    };
    let before = totals(&db).await;
    let tx = ctx.begin().await.unwrap();
    assert_eq!(add_one(&tx).await, 2);
    tx.rollback().await.unwrap();
    assert_eq!(totals(&db).await, before);

    let tx = ctx.begin().await.unwrap();
    assert_eq!(add_one(&tx).await, 2);
    let gone = tx.repo::<Orders>().scope(Action::Delete).await.unwrap();
    let delete = orders::Entity::delete_many().filter(gone);
    assert_eq!(delete.exec(&tx.conn()).await.unwrap().rows_affected, 1);
    tx.commit().await.unwrap();
    assert_eq!(
        totals(&db).await,
        [(1, 11), (2, 20), (3, 31), (5, 50), (6, 60), (7, 70)]
    );
}

#[tokio::test]
async fn the_scope_of_a_joined_table_leaves_out_its_rows() {
    let db = db().await;
    let (ctx, _) = orders_of_ann(&db).await;
    let conn = ctx.conn();
    let joined = async || {
        let select = ctx.repo::<Orders>().find().into_select().await.unwrap();
        select
            .join(JoinType::InnerJoin, orders::Relation::Customer.def())
            .select_only()
            .column(customers::Column::Name)
            .group_by(customers::Column::Name)
            .order_by_asc(customers::Column::Name)
    };

    let names: Vec<String> = joined().await.into_tuple().all(&conn).await.unwrap();
    assert_eq!(
        names,
        ["Acme", "Secret"],
        "the Dome of a joined table is not asked"
    );
    let visible = ctx.repo::<Customers>().scope(Action::View).await.unwrap();
    let names = joined().await.filter(visible).into_tuple::<String>();
    assert_eq!(names.all(&conn).await.unwrap(), ["Acme"]);
}

#[tokio::test]
async fn the_visible_keys_narrow_a_table_joined_under_another_name() {
    let db = db().await;
    let (ctx, _) = orders_of_ann(&db).await;
    let customers = ctx.repo::<Customers>().find();
    let visible = customers.subquery(customers::Column::Id).await.unwrap();
    let buyer = |column: customers::Column| Expr::col(("buyer", column));

    let select = ctx.repo::<Orders>().find().into_select().await.unwrap();
    let names = select
        .join_as(
            JoinType::InnerJoin,
            orders::Relation::Customer.def(),
            "buyer",
        )
        .filter(buyer(customers::Column::Id).in_subquery(visible))
        .select_only()
        .column_as(buyer(customers::Column::Name), "buyer_name")
        .group_by(buyer(customers::Column::Name))
        .into_tuple::<String>();
    assert_eq!(names.all(&ctx.conn()).await.unwrap(), ["Acme"]);
}

#[tokio::test]
async fn without_can_neither_is_handed_out() {
    let db = db().await;
    let (r, log) = domes();
    let ctx = Context::new(db.clone(), r);
    let repo = ctx.repo::<Orders>();

    let select = repo.find().into_select().await.map(drop);
    assert!(matches!(select, Err(RepoError::Forbidden)), "{select:?}");
    for action in [Action::View, Action::Edit, Action::Delete] {
        let scope = repo.scope(action).await;
        assert!(matches!(scope, Err(RepoError::Forbidden)), "{scope:?}");
    }
    assert!(log.take().is_empty());
}

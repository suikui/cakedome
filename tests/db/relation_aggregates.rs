//! Counting children per parent: `with_count`, `with_exists`, and reading them in a transaction.

use crate::common::Conventions;
use std::sync::{Arc, Mutex};

use cakedome::Context;
use cakedome::association::{HasManyOf, HasOneOf};
use cakedome::policy::{Action, BasicIdentity, EntityPolicy, TablePolicy};
use cakedome::registry::{Registry, RepoConfig};
use cakedome::repo::{FindOptions, FindQuery, Loaded, Repo, RepoError};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, IsolationLevel,
    QueryFilter, Set,
};

use crate::common::registry;
use crate::entities::{countries, customer_notes, customers, documents, order_items, orders};
use crate::support::{Log, TestDb, context, db, identity, insert_customer, past};

const ALL: &[&str] = &[
    "entity.customers.*",
    "entity.customer_notes.*",
    "entity.orders.*",
    "entity.order_items.*",
    "entity.countries.*",
    "entity.documents.*",
];

/// The order (id, new customer id) that the next child read updates, as a concurrent change would.
type Reassign = Arc<Mutex<Option<(i64, i64)>>>;

/// Items named "secret" are hidden by the scope; `before_find` drops those named "bf_hidden",
/// logs `primary` and, when reading for an association, applies `reassign`.
struct ItemsRepo {
    log: Log,
    reassign: Reassign,
}

#[async_trait]
impl Repo for ItemsRepo {
    type Entity = order_items::Entity;

    async fn before_find(
        &self,
        ctx: &Context,
        query: &mut FindQuery<order_items::Entity>,
        _options: &FindOptions,
        primary: bool,
    ) -> Result<(), RepoError> {
        self.log.push(format!("items:{primary}"));
        query.filter(order_items::Column::Name.ne("bf_hidden"));
        let reassign = self.reassign.lock().unwrap().take();
        if let (false, Some((id, customer))) = (primary, reassign) {
            orders::Entity::update_many()
                .col_expr(orders::Column::CustomerId, Expr::value(customer))
                .filter(orders::Column::Id.eq(id))
                .exec(&ctx.conn())
                .await?;
        }
        Ok(())
    }
}

#[async_trait]
impl TablePolicy for ItemsRepo {
    async fn scope(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all().add(order_items::Column::Name.ne("secret")))
    }
}

impl EntityPolicy for ItemsRepo {}

fn not_done() -> Condition {
    Condition::all().add(order_items::Column::Name.ne("done"))
}

struct OrdersRepo;

impl OrdersRepo {
    const ITEMS: HasManyOf<Self, ItemsRepo> = HasManyOf::new("items", order_items::Column::OrderId);
    const PENDING: HasManyOf<Self, ItemsRepo> =
        HasManyOf::new("pending", order_items::Column::OrderId).filter(not_done);
    const FIRST_ITEM: HasOneOf<Self, ItemsRepo> =
        HasOneOf::new("first_item", order_items::Column::OrderId);
    /// Items whose order id matches the customer number.
    const CUSTOMER_ITEMS: HasManyOf<Self, ItemsRepo> =
        HasManyOf::new("customer_items", order_items::Column::OrderId)
            .binding_key(orders::Column::CustomerId);
    const SAME_CUSTOMER: HasManyOf<Self, OrdersRepo> =
        HasManyOf::new("same_customer", orders::Column::CustomerId)
            .binding_key(orders::Column::CustomerId);
    /// Not registered: the name of `ITEMS` with other types.
    const ITEMS_AS_NOTES: HasManyOf<Self, NotesRepo> =
        HasManyOf::new("items", customer_notes::Column::CustomerId);
    const ITEMS_AS_ONE: HasOneOf<Self, ItemsRepo> =
        HasOneOf::new("items", order_items::Column::OrderId);
}

impl Repo for OrdersRepo {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::ITEMS)
            .association(Self::PENDING)
            .association(Self::FIRST_ITEM)
            .association(Self::CUSTOMER_ITEMS)
            .association(Self::SAME_CUSTOMER)
    }
}

impl TablePolicy for OrdersRepo {}
impl EntityPolicy for OrdersRepo {}

struct NotesRepo;

impl Repo for NotesRepo {
    type Entity = customer_notes::Entity;
}

impl TablePolicy for NotesRepo {}
impl EntityPolicy for NotesRepo {}

struct CustomersRepo;

impl CustomersRepo {
    const NOTES: HasManyOf<Self, NotesRepo> =
        HasManyOf::new("notes", customer_notes::Column::CustomerId);
    const ACCOUNT_NOTES: HasManyOf<Self, NotesRepo> =
        HasManyOf::new("account_notes", customer_notes::Column::CustomerId)
            .binding_key(customers::Column::AccountNo);
}

impl Repo for CustomersRepo {
    type Entity = customers::Entity;

    fn initialize(e: RepoConfig<'_, customers::Entity>) -> RepoConfig<'_, customers::Entity> {
        e.conventions()
            .association(Self::NOTES)
            .association(Self::ACCOUNT_NOTES)
    }
}

impl TablePolicy for CustomersRepo {}
impl EntityPolicy for CustomersRepo {}

/// An integer primary key: countries in the same region.
struct CountriesRepo;

impl CountriesRepo {
    const SAME_REGION: HasManyOf<Self, CountriesRepo> =
        HasManyOf::new("same_region", countries::Column::RegionId)
            .binding_key(countries::Column::RegionId);
}

impl Repo for CountriesRepo {
    type Entity = countries::Entity;

    fn initialize(e: RepoConfig<'_, countries::Entity>) -> RepoConfig<'_, countries::Entity> {
        e.conventions().association(Self::SAME_REGION)
    }
}

impl TablePolicy for CountriesRepo {}
impl EntityPolicy for CountriesRepo {}

/// A UUID primary key with a different UUID as the binding key.
struct DocumentsRepo;

impl DocumentsRepo {
    const SAME_FOLDER: HasManyOf<Self, DocumentsRepo> =
        HasManyOf::new("same_folder", documents::Column::FolderId)
            .binding_key(documents::Column::FolderId);
}

impl Repo for DocumentsRepo {
    type Entity = documents::Entity;

    fn initialize(e: RepoConfig<'_, documents::Entity>) -> RepoConfig<'_, documents::Entity> {
        e.conventions().association(Self::SAME_FOLDER)
    }
}

impl TablePolicy for DocumentsRepo {}
impl EntityPolicy for DocumentsRepo {}

struct Setup {
    ctx: Context,
    log: Log,
    reassign: Reassign,
}

fn setup(db: &DatabaseConnection, patterns: &[&str]) -> Setup {
    setup_as(db, identity(patterns))
}

fn setup_as(db: &DatabaseConnection, identity: BasicIdentity) -> Setup {
    let log = Log::default();
    let reassign = Reassign::default();
    let mut r: Registry = registry();
    r.add(ItemsRepo {
        log: log.clone(),
        reassign: reassign.clone(),
    })
    .conventions();
    r.add(OrdersRepo);
    r.add(NotesRepo).conventions();
    r.add(CustomersRepo);
    r.add(CountriesRepo);
    r.add(DocumentsRepo);
    r.verify();
    Setup {
        ctx: context(db, identity, r),
        log,
        reassign,
    }
}

/// A DB whose statements are counted.
async fn counted_db() -> (TestDb, Arc<Mutex<usize>>) {
    let mut db = db().await;
    let count = Arc::new(Mutex::new(0));
    let seen = count.clone();
    db.set_metric_callback(move |_| *seen.lock().unwrap() += 1);
    (db, count)
}

fn take(count: &Arc<Mutex<usize>>) -> usize {
    std::mem::take(&mut *count.lock().unwrap())
}

/// A DB that records how many values each statement binds.
async fn bind_counted_db() -> (TestDb, Arc<Mutex<Vec<usize>>>) {
    let mut db = db().await;
    let binds = Arc::new(Mutex::new(Vec::new()));
    let seen = binds.clone();
    db.set_metric_callback(move |info| {
        let values = info.statement.values.as_ref().map_or(0, |v| v.0.len());
        seen.lock().unwrap().push(values);
    });
    (db, binds)
}

async fn insert_order(db: &DatabaseConnection, customer: i64, title: &str) -> orders::Model {
    orders::ActiveModel {
        customer_id: Set(customer),
        title: Set(title.to_string()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn insert_item(db: &DatabaseConnection, order: i64, name: &str, active: bool) {
    order_items::ActiveModel {
        order_id: Set(order),
        name: Set(name.to_string()),
        is_active: Set(active),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
}

/// The orders of the permission table, all of one customer:
/// - "two_visible": pending items "a" and "b", and a hidden "secret"
/// - "secret_only": only a hidden "secret"
/// - "deleted_only": only a soft-deleted "gone"
/// - "done_only": only "done", which PENDING leaves out
/// - "none": no items
async fn insert_table(db: &DatabaseConnection) {
    let c = insert_customer(db, "c", true).await;
    let two = insert_order(db, c.id, "two_visible").await;
    for name in ["a", "b", "secret"] {
        insert_item(db, two.id, name, true).await;
    }
    let secret = insert_order(db, c.id, "secret_only").await;
    insert_item(db, secret.id, "secret", true).await;
    let deleted = insert_order(db, c.id, "deleted_only").await;
    insert_item(db, deleted.id, "gone", false).await;
    let done = insert_order(db, c.id, "done_only").await;
    insert_item(db, done.id, "done", true).await;
    insert_order(db, c.id, "none").await;
}

fn by_title<T>(
    rows: &[Loaded<orders::Model>],
    f: impl Fn(&Loaded<orders::Model>) -> T,
) -> Vec<(String, T)> {
    let mut out: Vec<(String, T)> = rows.iter().map(|r| (r.title.clone(), f(r))).collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn pairs<T: Clone>(expected: &[(&str, T)]) -> Vec<(String, T)> {
    expected
        .iter()
        .map(|(t, v)| (t.to_string(), v.clone()))
        .collect()
}

#[tokio::test]
async fn with_count_and_with_exists_follow_the_permission_table() {
    let db = db().await;
    insert_table(&db).await;
    let s = setup(&db, ALL);

    let rows = s
        .ctx
        .repo::<OrdersRepo>()
        .find()
        .with_count(OrdersRepo::PENDING)
        .with_exists(OrdersRepo::PENDING)
        .all()
        .await
        .unwrap();

    let got = by_title(&rows, |r| {
        (
            r.count(OrdersRepo::PENDING).unwrap(),
            r.exists(OrdersRepo::PENDING).unwrap(),
        )
    });
    assert_eq!(
        got,
        pairs(&[
            ("deleted_only", (0, false)),
            ("done_only", (0, false)),
            ("none", (0, false)),
            ("secret_only", (0, false)),
            ("two_visible", (2, true)),
        ])
    );
}

#[tokio::test]
async fn the_aggregates_agree_with_contain_and_has() {
    let db = db().await;
    insert_table(&db).await;
    let s = setup(&db, ALL);
    let repo = || s.ctx.repo::<OrdersRepo>();

    let rows = repo()
        .find()
        .contain(OrdersRepo::PENDING)
        .with_count(OrdersRepo::PENDING)
        .with_exists(OrdersRepo::PENDING)
        .all()
        .await
        .unwrap();
    let mut with_children: Vec<String> = repo()
        .find()
        .has(OrdersRepo::PENDING)
        .all()
        .await
        .unwrap()
        .into_iter()
        .map(|o| o.title)
        .collect();
    with_children.sort();

    for row in &rows {
        let read = row.related(OrdersRepo::PENDING).unwrap().len() as u64;
        assert_eq!(
            row.count(OrdersRepo::PENDING).unwrap(),
            read,
            "{}",
            row.title
        );
        assert_eq!(
            row.exists(OrdersRepo::PENDING).unwrap(),
            with_children.contains(&row.title),
            "{}",
            row.title
        );
    }
    assert_eq!(rows.len(), 5);
}

#[tokio::test]
async fn an_unusable_association_is_forbidden_even_without_parents() {
    let db = db().await;
    let s = setup(&db, &["entity.orders.*"]);
    let repo = || s.ctx.repo::<OrdersRepo>();

    let count = repo().find().with_count(OrdersRepo::PENDING).all().await;
    let exists = repo()
        .find()
        .contain_default()
        .with_exists(OrdersRepo::FIRST_ITEM)
        .all()
        .await;

    assert!(matches!(count, Err(RepoError::Forbidden)), "{count:?}");
    assert!(matches!(exists, Err(RepoError::Forbidden)), "{exists:?}");
}

#[tokio::test]
async fn an_anonymous_caller_is_unauthenticated_before_the_association_is_checked() {
    let db = db().await;
    let s = setup_as(&db, BasicIdentity::anonymous());
    let repo = || s.ctx.repo::<OrdersRepo>();

    let count = repo().find().with_count(OrdersRepo::ITEMS).all().await;
    let exists = repo()
        .find()
        .contain(OrdersRepo::ITEMS)
        .with_exists(OrdersRepo::FIRST_ITEM)
        .all()
        .await;
    let has = repo().find().has(OrdersRepo::ITEMS).count().await;

    assert!(
        matches!(count, Err(RepoError::Unauthenticated)),
        "{count:?}"
    );
    assert!(
        matches!(exists, Err(RepoError::Unauthenticated)),
        "{exists:?}"
    );
    assert!(matches!(has, Err(RepoError::Unauthenticated)), "{has:?}");
}

#[tokio::test]
async fn only_the_requested_aggregates_are_loaded() {
    let db = db().await;
    insert_table(&db).await;
    let s = setup(&db, ALL);

    let rows = s
        .ctx
        .repo::<OrdersRepo>()
        .find()
        .with_count(OrdersRepo::ITEMS)
        .with_exists(OrdersRepo::FIRST_ITEM)
        .all()
        .await
        .unwrap();

    let row = &rows[0];
    assert!(row.count(OrdersRepo::ITEMS).is_ok());
    assert!(row.exists(OrdersRepo::FIRST_ITEM).is_ok());
    assert!(row.count(OrdersRepo::PENDING).is_err());
    assert!(row.exists(OrdersRepo::ITEMS).is_err(), "only counted");
    assert!(row.exists(OrdersRepo::PENDING).is_err());
    assert!(row.related(OrdersRepo::ITEMS).is_err(), "not contained");
}

#[tokio::test]
async fn has_one_exists_agrees_with_contain() {
    let db = db().await;
    let c = insert_customer(&db, "c", true).await;
    for (title, n) in [("zero", 0), ("one", 1), ("three", 3)] {
        let o = insert_order(&db, c.id, title).await;
        for i in 0..n {
            insert_item(&db, o.id, &format!("i{i}"), true).await;
        }
    }
    let s = setup(&db, ALL);

    let rows = s
        .ctx
        .repo::<OrdersRepo>()
        .find()
        .contain(OrdersRepo::FIRST_ITEM)
        .with_exists(OrdersRepo::FIRST_ITEM)
        .all()
        .await
        .unwrap();

    let got = by_title(&rows, |r| {
        (
            r.related(OrdersRepo::FIRST_ITEM).unwrap().is_some(),
            r.exists(OrdersRepo::FIRST_ITEM).unwrap(),
        )
    });
    assert_eq!(
        got,
        pairs(&[
            ("one", (true, true)),
            ("three", (true, true)),
            ("zero", (false, false)),
        ])
    );
}

#[tokio::test]
async fn one_statement_per_association_whatever_the_number_of_parents() {
    let (db, count) = counted_db().await;
    let c = insert_customer(&db, "c", true).await;
    let mut ids = Vec::new();
    for i in 0..12 {
        let o = insert_order(&db, c.id, &format!("o{i:02}")).await;
        insert_item(&db, o.id, "a", true).await;
        ids.push(o.id);
    }
    let s = setup(&db, ALL);
    let read = |n: usize| {
        let ids = ids[..n].to_vec();
        let ctx = &s.ctx;
        async move {
            ctx.repo::<OrdersRepo>()
                .find()
                .filter(orders::Column::Id.is_in(ids))
                .with_count(OrdersRepo::ITEMS)
                .with_exists(OrdersRepo::ITEMS)
                .with_count(OrdersRepo::PENDING)
                .all()
                .await
                .unwrap()
        }
    };
    take(&count);

    let two = read(2).await;
    let two_statements = take(&count);
    let twelve = read(12).await;
    let twelve_statements = take(&count);

    assert_eq!((two.len(), twelve.len()), (2, 12));
    assert_eq!(two_statements, twelve_statements);
    assert_eq!(
        twelve_statements, 3,
        "the parents, then one per association: {twelve_statements}"
    );
    assert!(
        twelve
            .iter()
            .all(|r| r.count(OrdersRepo::ITEMS).unwrap() == 1)
    );
}

#[tokio::test]
async fn no_aggregate_statement_runs_without_parents() {
    let (db, count) = counted_db().await;
    let s = setup(&db, ALL);
    take(&count);

    let rows = s
        .ctx
        .repo::<OrdersRepo>()
        .find()
        .with_count(OrdersRepo::ITEMS)
        .all()
        .await
        .unwrap();

    assert!(rows.is_empty());
    assert_eq!(take(&count), 1, "only the parents are read");
}

#[tokio::test]
async fn unchecked_counts_children_the_policy_hides_but_keeps_the_other_conditions() {
    let db = db().await;
    let c = insert_customer(&db, "c", true).await;
    let o = insert_order(&db, c.id, "o").await;
    for (name, active) in [
        ("a", true),
        ("secret", true),
        ("gone", false),
        ("bf_hidden", true),
        ("done", true),
    ] {
        insert_item(&db, o.id, name, active).await;
    }
    let s = setup(&db, &[]);
    s.log.take();

    let rows = s
        .ctx
        .repo::<OrdersRepo>()
        .unchecked()
        .find()
        .with_count(OrdersRepo::PENDING)
        .all()
        .await
        .unwrap();

    assert_eq!(
        rows[0].count(OrdersRepo::PENDING).unwrap(),
        2,
        "a and secret"
    );
    assert_eq!(s.log.take(), ["items:false"]);
}

#[tokio::test]
async fn null_and_non_key_binding_columns_count_as_no_children() {
    let db = db().await;
    let numbered = customers::ActiveModel {
        name: Set("numbered".to_string()),
        account_no: Set(Some(42)),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(&*db)
    .await
    .unwrap();
    insert_customer(&db, "unnumbered", true).await;
    for (customer, body) in [
        (Some(numbered.id), "by id"),
        (Some(numbered.id), "by id"),
        (Some(42), "by number"),
        (Some(42), "by number"),
        (Some(42), "by number"),
        (None, "orphan"),
    ] {
        customer_notes::ActiveModel {
            customer_id: Set(customer),
            body: Set(body.to_string()),
            created: Set(past()),
            modified: Set(past()),
            ..Default::default()
        }
        .insert(&*db)
        .await
        .unwrap();
    }
    let s = setup(&db, ALL);

    let rows = s
        .ctx
        .repo::<CustomersRepo>()
        .find()
        .with_count(CustomersRepo::NOTES)
        .with_count(CustomersRepo::ACCOUNT_NOTES)
        .all()
        .await
        .unwrap();

    let mut got: Vec<(String, u64, u64)> = rows
        .iter()
        .map(|r| {
            (
                r.name.clone(),
                r.count(CustomersRepo::NOTES).unwrap(),
                r.count(CustomersRepo::ACCOUNT_NOTES).unwrap(),
            )
        })
        .collect();
    got.sort();
    assert_eq!(
        got,
        [
            ("numbered".to_string(), 2, 3),
            ("unnumbered".to_string(), 0, 0)
        ]
    );
}

#[tokio::test]
async fn a_page_counts_only_its_own_parents_and_has_still_filters() {
    let db = db().await;
    insert_table(&db).await;
    let s = setup(&db, ALL);

    let page = s
        .ctx
        .repo::<OrdersRepo>()
        .find()
        .order_by_asc(orders::Column::Title)
        .limit(2)
        .offset(3)
        .with_count(OrdersRepo::ITEMS)
        .all()
        .await
        .unwrap();
    let filtered = s
        .ctx
        .repo::<OrdersRepo>()
        .find()
        .with_count(OrdersRepo::ITEMS)
        .has(OrdersRepo::PENDING)
        .all()
        .await
        .unwrap();

    assert_eq!(
        by_title(&page, |r| r.count(OrdersRepo::ITEMS).unwrap()),
        pairs(&[("secret_only", 0), ("two_visible", 2)])
    );
    assert_eq!(
        by_title(&filtered, |r| r.count(OrdersRepo::ITEMS).unwrap()),
        pairs(&[("two_visible", 2)])
    );
}

#[tokio::test]
async fn a_transaction_counts_its_own_uncommitted_children() {
    let db = db().await;
    let c = insert_customer(&db, "c", true).await;
    let o = insert_order(&db, c.id, "o").await;
    insert_item(&db, o.id, "a", true).await;
    let s = setup(&db, ALL);

    let tx = s.ctx.begin().await.unwrap();
    tx.repo::<ItemsRepo>()
        .save(order_items::ActiveModel {
            order_id: Set(o.id),
            name: Set("b".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let inside = tx
        .repo::<OrdersRepo>()
        .find()
        .with_count(OrdersRepo::ITEMS)
        .all()
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    let after = s
        .ctx
        .repo::<OrdersRepo>()
        .find()
        .with_count(OrdersRepo::ITEMS)
        .all()
        .await
        .unwrap();

    assert_eq!(inside[0].count(OrdersRepo::ITEMS).unwrap(), 2);
    assert_eq!(after[0].count(OrdersRepo::ITEMS).unwrap(), 1);
}

#[tokio::test]
async fn begin_with_inside_a_transaction_is_an_error_and_the_outer_one_goes_on() {
    let db = db().await;
    let s = setup(&db, ALL);
    let c = insert_customer(&db, "c", true).await;

    let outer = s.ctx.begin().await.unwrap();
    let nested = outer.begin_with(IsolationLevel::RepeatableRead).await;
    assert!(nested.is_err());
    outer
        .repo::<OrdersRepo>()
        .save(orders::ActiveModel {
            customer_id: Set(c.id),
            title: Set("kept".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let savepoint = outer.begin().await.unwrap();
    savepoint.commit().await.unwrap();
    outer.commit().await.unwrap();

    let titles: Vec<String> = s
        .ctx
        .repo::<OrdersRepo>()
        .find()
        .all()
        .await
        .unwrap()
        .into_iter()
        .map(|o| o.title)
        .collect();
    assert_eq!(titles, ["kept"]);
}

#[tokio::test]
async fn shared_binding_keys_agree_across_count_has_and_contain() {
    let db = db().await;
    let first = insert_order(&db, 11, "A").await;
    let second = insert_order(&db, 11, "A").await;
    let third = insert_order(&db, 22, "a").await;
    let other = insert_order(&db, 33, "b").await;
    for id in [22, 11, 22] {
        insert_item(&db, id, "item", true).await;
    }
    let s = setup(&db, ALL);
    let repo = || s.ctx.repo::<OrdersRepo>();

    let rows = repo()
        .find()
        .order_by_asc(orders::Column::Id)
        .with_count(OrdersRepo::CUSTOMER_ITEMS)
        .with_exists(OrdersRepo::CUSTOMER_ITEMS)
        .with_count(OrdersRepo::SAME_CUSTOMER)
        .all()
        .await
        .unwrap();
    let with_items: Vec<i64> = repo()
        .find()
        .has(OrdersRepo::CUSTOMER_ITEMS)
        .order_by_asc(orders::Column::Id)
        .all()
        .await
        .unwrap()
        .into_iter()
        .map(|o| o.id)
        .collect();

    let got: Vec<(i64, u64, bool, u64)> = rows
        .iter()
        .map(|o| {
            (
                o.id,
                o.count(OrdersRepo::CUSTOMER_ITEMS).unwrap(),
                o.exists(OrdersRepo::CUSTOMER_ITEMS).unwrap(),
                o.count(OrdersRepo::SAME_CUSTOMER).unwrap(),
            )
        })
        .collect();
    let expected = [
        (first.id, 1, true, 2),
        (second.id, 1, true, 2),
        (third.id, 2, true, 1),
        (other.id, 0, false, 1),
    ];
    assert_eq!(got, expected);
    let counted: Vec<i64> = got
        .iter()
        .filter(|(_, _, exists, _)| *exists)
        .map(|(id, ..)| *id)
        .collect();
    assert_eq!(counted, with_items);
    let contained = repo()
        .find()
        .order_by_asc(orders::Column::Id)
        .contain(OrdersRepo::CUSTOMER_ITEMS)
        .contain(OrdersRepo::SAME_CUSTOMER)
        .all()
        .await
        .unwrap();
    for row in contained {
        let &(_, count, _, peers) = expected.iter().find(|(id, ..)| *id == row.id).unwrap();
        assert_eq!(
            u64::try_from(row.related(OrdersRepo::CUSTOMER_ITEMS).unwrap().len()).unwrap(),
            count
        );
        assert_eq!(
            u64::try_from(row.related(OrdersRepo::SAME_CUSTOMER).unwrap().len()).unwrap(),
            peers
        );
    }
}

#[tokio::test]
async fn a_declaration_of_another_type_or_name_reads_no_aggregate() {
    let db = db().await;
    let c = insert_customer(&db, "c", true).await;
    let order = insert_order(&db, c.id, "one").await;
    insert_item(&db, order.id, "a", true).await;
    let empty = insert_order(&db, c.id, "empty").await;
    let s = setup(&db, ALL);

    let rows = s
        .ctx
        .repo::<OrdersRepo>()
        .find()
        .order_by_asc(orders::Column::Id)
        .with_count(OrdersRepo::ITEMS)
        .with_exists(OrdersRepo::ITEMS)
        .all()
        .await
        .unwrap();

    assert_eq!(
        rows.iter().map(|o| o.id).collect::<Vec<_>>(),
        [order.id, empty.id]
    );
    assert_eq!(rows[0].count(OrdersRepo::ITEMS), Ok(1));
    assert_eq!(rows[0].exists(OrdersRepo::ITEMS), Ok(true));
    assert_eq!(rows[1].count(OrdersRepo::ITEMS), Ok(0));
    assert_eq!(rows[1].exists(OrdersRepo::ITEMS), Ok(false));
    for row in &rows {
        assert!(row.count(OrdersRepo::ITEMS_AS_NOTES).is_err());
        assert!(row.exists(OrdersRepo::ITEMS_AS_ONE).is_err());
        assert!(row.count(OrdersRepo::PENDING).is_err());
        assert!(row.exists(OrdersRepo::PENDING).is_err());
    }
}

#[tokio::test]
async fn integer_and_uuid_primary_keys_carry_the_counts_back_to_their_rows() {
    let db = db().await;
    for (id, region) in [(3, 10), (2, 10), (4, 20), (1, 30)] {
        countries::ActiveModel {
            id: Set(id),
            region_id: Set(Some(region)),
            name: Set(format!("country{id}")),
        }
        .insert(&*db)
        .await
        .unwrap();
    }
    let mut documents = Vec::new();
    for folder in [1, 1, 2, 3] {
        let id = uuid::Uuid::new_v4();
        documents::ActiveModel {
            id: Set(id),
            folder_id: Set(Some(uuid::Uuid::from_u128(folder))),
            title: Set(format!("doc{folder}")),
        }
        .insert(&*db)
        .await
        .unwrap();
        documents.push(id);
    }
    let s = setup(&db, ALL);

    let countries: Vec<(i64, u64)> = s
        .ctx
        .repo::<CountriesRepo>()
        .find()
        .order_by_asc(countries::Column::Id)
        .with_count(CountriesRepo::SAME_REGION)
        .all()
        .await
        .unwrap()
        .iter()
        .map(|c| (c.id, c.count(CountriesRepo::SAME_REGION).unwrap()))
        .collect();
    let read = s
        .ctx
        .repo::<DocumentsRepo>()
        .find()
        .with_count(DocumentsRepo::SAME_FOLDER)
        .all()
        .await
        .unwrap();
    let by_id: std::collections::HashMap<uuid::Uuid, u64> = read
        .iter()
        .map(|d| (d.id, d.count(DocumentsRepo::SAME_FOLDER).unwrap()))
        .collect();
    let documents: Vec<u64> = documents.iter().map(|id| by_id[id]).collect();

    assert_eq!(countries, [(1, 1), (2, 2), (3, 2), (4, 1)]);
    assert_eq!(documents, [2, 2, 1, 1]);
}

#[tokio::test]
async fn a_binding_key_changed_after_the_rows_are_read_is_counted_with_its_new_value() {
    let db = db().await;
    let c = insert_customer(&db, "c", true).await;
    let order = insert_order(&db, c.id, "A").await;
    insert_item(&db, 42, "B", true).await;
    let s = setup(&db, ALL);
    *s.reassign.lock().unwrap() = Some((order.id, 42));

    let rows = s
        .ctx
        .repo::<OrdersRepo>()
        .find()
        .filter(orders::Column::Id.eq(order.id))
        .with_count(OrdersRepo::CUSTOMER_ITEMS)
        .with_exists(OrdersRepo::CUSTOMER_ITEMS)
        .all()
        .await
        .unwrap();

    assert!(s.reassign.lock().unwrap().is_none());
    assert_eq!(rows[0].customer_id, c.id);
    assert_eq!(rows[0].count(OrdersRepo::CUSTOMER_ITEMS), Ok(1));
    assert_eq!(rows[0].exists(OrdersRepo::CUSTOMER_ITEMS), Ok(true));
}

#[tokio::test]
async fn the_aggregate_binds_each_parent_once() {
    let (db, binds) = bind_counted_db().await;
    let c = insert_customer(&db, "c", true).await;
    let mut ids = Vec::new();
    for i in 0..12 {
        let o = insert_order(&db, c.id, &format!("o{i:02}")).await;
        insert_item(&db, o.id, "a", true).await;
        ids.push(o.id);
    }
    let s = setup(&db, ALL);
    let aggregate_binds = |n: usize| {
        let ids = ids[..n].to_vec();
        let ctx = &s.ctx;
        let binds = binds.clone();
        async move {
            binds.lock().unwrap().clear();
            let rows = ctx
                .repo::<OrdersRepo>()
                .find()
                .filter(orders::Column::Id.is_in(ids))
                .with_count(OrdersRepo::ITEMS)
                .all()
                .await
                .unwrap();
            assert_eq!(rows.len(), n);
            let statements = binds.lock().unwrap().clone();
            assert_eq!(statements.len(), 2, "the parents, then the aggregate");
            statements[1]
        }
    };

    let two = aggregate_binds(2).await;
    let twelve = aggregate_binds(12).await;

    assert_eq!(
        twelve - two,
        10,
        "one value per parent: {two} for 2, {twelve} for 12"
    );
}

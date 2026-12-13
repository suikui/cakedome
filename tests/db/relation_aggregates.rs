//! Counting children per parent: `with_count`, `with_exists`, and reading them in a transaction.

use std::sync::{Arc, Mutex};

use cakedome::Context;
use cakedome::association::{HasManyOf, HasOneOf};
use cakedome::policy::{Action, BasicIdentity, EntityPolicy, TablePolicy};
use cakedome::registry::{Registry, RepoConfig};
use cakedome::repo::{FindOptions, FindQuery, Loaded, Repo, RepoError};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, DbBackend, EntityTrait,
    IsolationLevel, QueryFilter, Set,
};

use crate::common::registry;
use crate::entities::{countries, customer_notes, customers, documents, order_items, orders};
use crate::support::{Log, context, db, identity, insert_customer, past};

const ALL: &[&str] = &[
    "entity.customers.*",
    "entity.customer_notes.*",
    "entity.orders.*",
    "entity.order_items.*",
    "entity.countries.*",
    "entity.documents.*",
];

/// The order (id, new title) that the next child read renames, as a concurrent change would.
type Retitle = Arc<Mutex<Option<(i64, String)>>>;

/// Items named "secret" are hidden by the scope; `before_find` drops those named "bf_hidden",
/// logs `primary` and, when reading for an association, applies `retitle`.
struct ItemsRepo {
    log: Log,
    retitle: Retitle,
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
        let retitle = self.retitle.lock().unwrap().take();
        if let (false, Some((id, title))) = (primary, retitle) {
            orders::Entity::update_many()
                .col_expr(orders::Column::Title, Expr::value(title))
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
    /// Items whose name is the order's title.
    const NAMED_ITEMS: HasManyOf<Self, ItemsRepo, String> =
        HasManyOf::new("named_items", order_items::Column::Name).binding_key(orders::Column::Title);
    /// Orders with the same title, the order itself included.
    const SAME_TITLE: HasManyOf<Self, OrdersRepo, String> =
        HasManyOf::new("same_title", orders::Column::Title).binding_key(orders::Column::Title);
    /// Not registered: the name of `ITEMS` with other types.
    const ITEMS_AS_NOTES: HasManyOf<Self, NotesRepo> =
        HasManyOf::new("items", customer_notes::Column::CustomerId);
    const ITEMS_AS_ONE: HasOneOf<Self, ItemsRepo> =
        HasOneOf::new("items", order_items::Column::OrderId);
}

impl Repo for OrdersRepo {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.association(Self::ITEMS)
            .association(Self::PENDING)
            .association(Self::FIRST_ITEM)
            .association(Self::NAMED_ITEMS)
            .association(Self::SAME_TITLE)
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
    const EMAIL_NOTES: HasManyOf<Self, NotesRepo, String> =
        HasManyOf::new("email_notes", customer_notes::Column::Body)
            .binding_key(customers::Column::Email);
}

impl Repo for CustomersRepo {
    type Entity = customers::Entity;

    fn initialize(e: RepoConfig<'_, customers::Entity>) -> RepoConfig<'_, customers::Entity> {
        e.association(Self::NOTES).association(Self::EMAIL_NOTES)
    }
}

impl TablePolicy for CustomersRepo {}
impl EntityPolicy for CustomersRepo {}

/// A String primary key: countries with the same name.
struct CountriesRepo;

impl CountriesRepo {
    const SAME_NAME: HasManyOf<Self, CountriesRepo, String> =
        HasManyOf::new("same_name", countries::Column::Name).binding_key(countries::Column::Name);
}

impl Repo for CountriesRepo {
    type Entity = countries::Entity;

    fn initialize(e: RepoConfig<'_, countries::Entity>) -> RepoConfig<'_, countries::Entity> {
        e.association(Self::SAME_NAME)
    }
}

impl TablePolicy for CountriesRepo {}
impl EntityPolicy for CountriesRepo {}

/// A Uuid primary key: documents with the same title.
struct DocumentsRepo;

impl DocumentsRepo {
    const SAME_TITLE: HasManyOf<Self, DocumentsRepo, String> =
        HasManyOf::new("same_title", documents::Column::Title)
            .binding_key(documents::Column::Title);
}

impl Repo for DocumentsRepo {
    type Entity = documents::Entity;

    fn initialize(e: RepoConfig<'_, documents::Entity>) -> RepoConfig<'_, documents::Entity> {
        e.association(Self::SAME_TITLE)
    }
}

impl TablePolicy for DocumentsRepo {}
impl EntityPolicy for DocumentsRepo {}

struct Setup {
    ctx: Context,
    log: Log,
    retitle: Retitle,
}

fn setup(db: &DatabaseConnection, patterns: &[&str]) -> Setup {
    setup_as(db, identity(patterns))
}

fn setup_as(db: &DatabaseConnection, identity: BasicIdentity) -> Setup {
    let log = Log::default();
    let retitle = Retitle::default();
    let mut r: Registry = registry();
    r.add(ItemsRepo {
        log: log.clone(),
        retitle: retitle.clone(),
    });
    r.add(OrdersRepo);
    r.add(NotesRepo);
    r.add(CustomersRepo);
    r.add(CountriesRepo);
    r.add(DocumentsRepo);
    r.verify();
    Setup {
        ctx: context(db, identity, r),
        log,
        retitle,
    }
}

/// A DB whose statements are counted.
async fn counted_db() -> (DatabaseConnection, Arc<Mutex<usize>>) {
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
async fn bind_counted_db() -> (DatabaseConnection, Arc<Mutex<Vec<usize>>>) {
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
    let mailed = customers::ActiveModel {
        name: Set("mailed".to_string()),
        email: Set(Some("m@example.com".to_string())),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(&db)
    .await
    .unwrap();
    insert_customer(&db, "unmailed", true).await;
    for (customer, body) in [
        (Some(mailed.id), "m@example.com"),
        (Some(mailed.id), "m@example.com"),
        (None, "m@example.com"),
        (None, "orphan"),
    ] {
        customer_notes::ActiveModel {
            customer_id: Set(customer),
            body: Set(body.to_string()),
            created: Set(past()),
            modified: Set(past()),
            ..Default::default()
        }
        .insert(&db)
        .await
        .unwrap();
    }
    let s = setup(&db, ALL);

    let rows = s
        .ctx
        .repo::<CustomersRepo>()
        .find()
        .with_count(CustomersRepo::NOTES)
        .with_count(CustomersRepo::EMAIL_NOTES)
        .all()
        .await
        .unwrap();

    let mut got: Vec<(String, u64, u64)> = rows
        .iter()
        .map(|r| {
            (
                r.name.clone(),
                r.count(CustomersRepo::NOTES).unwrap(),
                r.count(CustomersRepo::EMAIL_NOTES).unwrap(),
            )
        })
        .collect();
    got.sort();
    assert_eq!(
        got,
        [("mailed".to_string(), 2, 3), ("unmailed".to_string(), 0, 0)]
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
async fn keys_that_differ_only_in_case_are_counted_as_the_db_compares_them() {
    let db = db().await;
    let c = insert_customer(&db, "c", true).await;
    let upper = insert_order(&db, c.id, "A").await;
    let upper_too = insert_order(&db, c.id, "A").await;
    let lower = insert_order(&db, c.id, "a").await;
    let other = insert_order(&db, c.id, "b").await;
    for name in ["a", "A", "a"] {
        insert_item(&db, other.id, name, true).await;
    }
    let s = setup(&db, ALL);
    let repo = || s.ctx.repo::<OrdersRepo>();

    let rows = repo()
        .find()
        .order_by_asc(orders::Column::Id)
        .with_count(OrdersRepo::NAMED_ITEMS)
        .with_exists(OrdersRepo::NAMED_ITEMS)
        .with_count(OrdersRepo::SAME_TITLE)
        .all()
        .await
        .unwrap();
    let with_items: Vec<i64> = repo()
        .find()
        .has(OrdersRepo::NAMED_ITEMS)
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
                o.count(OrdersRepo::NAMED_ITEMS).unwrap(),
                o.exists(OrdersRepo::NAMED_ITEMS).unwrap(),
                o.count(OrdersRepo::SAME_TITLE).unwrap(),
            )
        })
        .collect();
    // The MySQL test DB compares case-insensitively; SQLite and PostgreSQL do not.
    let expected = if db.get_database_backend() == DbBackend::MySql {
        [
            (upper.id, 3, true, 3),
            (upper_too.id, 3, true, 3),
            (lower.id, 3, true, 3),
            (other.id, 0, false, 1),
        ]
    } else {
        [
            (upper.id, 1, true, 2),
            (upper_too.id, 1, true, 2),
            (lower.id, 2, true, 1),
            (other.id, 0, false, 1),
        ]
    };
    assert_eq!(got, expected);
    let counted: Vec<i64> = got
        .iter()
        .filter(|(_, _, exists, _)| *exists)
        .map(|(id, ..)| *id)
        .collect();
    assert_eq!(counted, with_items);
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
async fn string_and_uuid_primary_keys_carry_the_counts_back_to_their_rows() {
    let db = db().await;
    for (code, name) in [
        ("jp", "Japan"),
        ("jj", "Japan"),
        ("us", "japan"),
        ("fr", "France"),
    ] {
        countries::ActiveModel {
            id: Set(code.to_string()),
            name: Set(name.to_string()),
        }
        .insert(&db)
        .await
        .unwrap();
    }
    let mut documents = Vec::new();
    for title in ["T", "T", "t", "x"] {
        let id = uuid::Uuid::new_v4();
        documents::ActiveModel {
            id: Set(id),
            title: Set(title.to_string()),
        }
        .insert(&db)
        .await
        .unwrap();
        documents.push(id);
    }
    let s = setup(&db, ALL);

    let countries: Vec<(String, u64)> = s
        .ctx
        .repo::<CountriesRepo>()
        .find()
        .order_by_asc(countries::Column::Id)
        .with_count(CountriesRepo::SAME_NAME)
        .all()
        .await
        .unwrap()
        .iter()
        .map(|c| (c.id.clone(), c.count(CountriesRepo::SAME_NAME).unwrap()))
        .collect();
    let read = s
        .ctx
        .repo::<DocumentsRepo>()
        .find()
        .with_count(DocumentsRepo::SAME_TITLE)
        .all()
        .await
        .unwrap();
    let by_id: std::collections::HashMap<uuid::Uuid, u64> = read
        .iter()
        .map(|d| (d.id, d.count(DocumentsRepo::SAME_TITLE).unwrap()))
        .collect();
    let documents: Vec<u64> = documents.iter().map(|id| by_id[id]).collect();

    // The MySQL test DB compares case-insensitively; SQLite and PostgreSQL do not.
    let ignores_case = db.get_database_backend() == DbBackend::MySql;
    let same = |sensitive: u64, insensitive: u64| {
        if ignores_case { insensitive } else { sensitive }
    };
    assert_eq!(
        countries,
        [
            ("fr".to_string(), 1),
            ("jj".to_string(), same(2, 3)),
            ("jp".to_string(), same(2, 3)),
            ("us".to_string(), same(1, 3)),
        ]
    );
    assert_eq!(documents, [same(2, 3), same(2, 3), same(1, 3), 1]);
}

#[tokio::test]
async fn a_binding_key_changed_after_the_rows_are_read_is_counted_with_its_new_value() {
    let db = db().await;
    let c = insert_customer(&db, "c", true).await;
    let order = insert_order(&db, c.id, "A").await;
    let holder = insert_order(&db, c.id, "holder").await;
    for name in ["A", "B"] {
        insert_item(&db, holder.id, name, true).await;
    }
    let s = setup(&db, ALL);
    *s.retitle.lock().unwrap() = Some((order.id, "B".to_string()));

    let rows = s
        .ctx
        .repo::<OrdersRepo>()
        .find()
        .filter(orders::Column::Id.eq(order.id))
        .with_count(OrdersRepo::NAMED_ITEMS)
        .with_exists(OrdersRepo::NAMED_ITEMS)
        .all()
        .await
        .unwrap();

    assert!(s.retitle.lock().unwrap().is_none());
    assert_eq!(rows[0].title, "A");
    assert_eq!(rows[0].count(OrdersRepo::NAMED_ITEMS), Ok(1));
    assert_eq!(rows[0].exists(OrdersRepo::NAMED_ITEMS), Ok(true));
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

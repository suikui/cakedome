//! Counting children per parent: `with_count`, `with_exists`, and reading them in a transaction.

use crate::common::Conventions;
use crate::common::User;
use std::sync::{Arc, Mutex};

use cakedome::Context;
use cakedome::association::{HasManyOf, HasOneOf};
use cakedome::dome::{Dome, DomeConfig, VirtualField};
use cakedome::policy::Action;
use cakedome::registry::Registry;
use cakedome::repo::{FindOptions, FindQuery, Loaded, RepoError};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, IsolationLevel,
    QueryFilter, Set,
};
use serde_json::{Value, json};

use crate::common::registry;
use crate::entities::{countries, customer_notes, customers, documents, order_items, orders};
use crate::support::{
    Log, TestDb, context, create_table, customer_row, db, insert_customer, insert_note,
    insert_order, item_row, system_context, user,
};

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

/// Items named "secret" are hidden by `row_access`; `before_find` drops those named "bf_hidden",
/// logs `primary` and, when reading for an association, applies `reassign`.
struct ItemsDome {
    log: Log,
    reassign: Reassign,
}

#[async_trait]
impl Dome for ItemsDome {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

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

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all().add(order_items::Column::Name.ne("secret")))
    }
}

fn not_done() -> Condition {
    Condition::all().add(order_items::Column::Name.ne("done"))
}

struct OrdersDome;

impl OrdersDome {
    const ITEMS: HasManyOf<Self, ItemsDome> = HasManyOf::new("items", order_items::Column::OrderId);
    const PENDING: HasManyOf<Self, ItemsDome> =
        HasManyOf::new("pending", order_items::Column::OrderId).filter(not_done);
    const FIRST_ITEM: HasOneOf<Self, ItemsDome> =
        HasOneOf::new("first_item", order_items::Column::OrderId);
    /// Not registered: the name of `ITEMS` with other types.
    const ITEMS_AS_NOTES: HasManyOf<Self, NotesDome> =
        HasManyOf::new("items", customer_notes::Column::CustomerId);
    const ITEMS_AS_ONE: HasOneOf<Self, ItemsDome> =
        HasOneOf::new("items", order_items::Column::OrderId);
}

impl Dome for OrdersDome {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::ITEMS)
            .association(Self::PENDING)
            .association(Self::FIRST_ITEM)
    }
}

/// Orders whose items hold the customer number.
struct NumberedOrders;

impl NumberedOrders {
    const ITEMS: HasManyOf<Self, ItemsDome> = HasManyOf::new("items", order_items::Column::OrderId)
        .binding_key(orders::Column::CustomerId);
    const SAME_CUSTOMER: HasManyOf<Self, NumberedOrders> =
        HasManyOf::new("same_customer", orders::Column::CustomerId)
            .binding_key(orders::Column::CustomerId);
}

impl Dome for NumberedOrders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::ITEMS)
            .association(Self::SAME_CUSTOMER)
    }
}

struct NotesDome;

impl Dome for NotesDome {
    type Entity = customer_notes::Entity;

    crate::common::can_by_user!();
}

struct CustomersDome;

impl CustomersDome {
    const NOTES: HasManyOf<Self, NotesDome> =
        HasManyOf::new("notes", customer_notes::Column::CustomerId);
}

impl Dome for CustomersDome {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.conventions().association(Self::NOTES)
    }
}

/// Customers whose notes hold the account number.
struct NumberedCustomers;

impl NumberedCustomers {
    const NOTES: HasManyOf<Self, NotesDome> =
        HasManyOf::new("notes", customer_notes::Column::CustomerId)
            .binding_key(customers::Column::AccountNo);
}

impl Dome for NumberedCustomers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.conventions().association(Self::NOTES)
    }
}

/// An integer primary key: countries in the same region.
struct CountriesDome;

impl CountriesDome {
    const SAME_REGION: HasManyOf<Self, CountriesDome> =
        HasManyOf::new("same_region", countries::Column::RegionId)
            .binding_key(countries::Column::RegionId);
}

impl Dome for CountriesDome {
    type Entity = countries::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, countries::Entity>) -> DomeConfig<'_, countries::Entity> {
        e.conventions().association(Self::SAME_REGION)
    }
}

/// A UUID primary key with a different UUID as the binding key.
struct DocumentsDome;

impl DocumentsDome {
    const SAME_FOLDER: HasManyOf<Self, DocumentsDome> =
        HasManyOf::new("same_folder", documents::Column::FolderId)
            .binding_key(documents::Column::FolderId);
}

impl Dome for DocumentsDome {
    type Entity = documents::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, documents::Entity>) -> DomeConfig<'_, documents::Entity> {
        e.conventions().association(Self::SAME_FOLDER)
    }
}

struct Setup {
    ctx: Context,
    log: Log,
    reassign: Reassign,
}

fn setup(db: &DatabaseConnection, patterns: &[&str]) -> Setup {
    setup_as(db, user(patterns))
}

/// The Domes bound to a column other than the primary key.
fn numbered_setup(db: &DatabaseConnection) -> Setup {
    let log = Log::default();
    let reassign = Reassign::default();
    let mut r: Registry = registry();
    r.add(ItemsDome {
        log: log.clone(),
        reassign: reassign.clone(),
    })
    .conventions();
    r.add(NumberedOrders);
    r.add(NotesDome).conventions();
    r.add(NumberedCustomers);
    r.verify();
    Setup {
        ctx: context(db, user(ALL), r),
        log,
        reassign,
    }
}

fn setup_as(db: &DatabaseConnection, user: User) -> Setup {
    let log = Log::default();
    let reassign = Reassign::default();
    let mut r: Registry = registry();
    r.add(ItemsDome {
        log: log.clone(),
        reassign: reassign.clone(),
    })
    .conventions();
    r.add(OrdersDome);
    r.add(NotesDome).conventions();
    r.add(CustomersDome);
    r.add(CountriesDome);
    r.add(DocumentsDome);
    r.verify();
    Setup {
        ctx: context(db, user, r),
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

async fn insert_item(db: &DatabaseConnection, order: i64, name: &str, active: bool) {
    order_items::ActiveModel {
        is_active: Set(active),
        ..item_row(order, name, 0)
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
        .repo::<OrdersDome>()
        .find()
        .with_count(OrdersDome::PENDING)
        .with_exists(OrdersDome::PENDING)
        .all()
        .await
        .unwrap();

    let got = by_title(&rows, |r| {
        (
            r.count(OrdersDome::PENDING).unwrap(),
            r.exists(OrdersDome::PENDING).unwrap(),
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
    let repo = || s.ctx.repo::<OrdersDome>();

    let rows = repo()
        .find()
        .contain(OrdersDome::PENDING)
        .with_count(OrdersDome::PENDING)
        .with_exists(OrdersDome::PENDING)
        .all()
        .await
        .unwrap();
    let mut with_children: Vec<String> = repo()
        .find()
        .has(OrdersDome::PENDING)
        .all()
        .await
        .unwrap()
        .into_iter()
        .map(|o| o.into_model().title)
        .collect();
    with_children.sort();

    for row in &rows {
        let read = row.related(OrdersDome::PENDING).unwrap().len() as u64;
        assert_eq!(
            row.count(OrdersDome::PENDING).unwrap(),
            read,
            "{}",
            row.title
        );
        assert_eq!(
            row.exists(OrdersDome::PENDING).unwrap(),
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
    let repo = || s.ctx.repo::<OrdersDome>();

    let count = repo().find().with_count(OrdersDome::PENDING).all().await;
    let exists = repo()
        .find()
        .contain_default()
        .with_exists(OrdersDome::FIRST_ITEM)
        .all()
        .await;

    assert!(matches!(count, Err(RepoError::Forbidden)), "{count:?}");
    assert!(matches!(exists, Err(RepoError::Forbidden)), "{exists:?}");
    let total = repo().find().with_count(OrdersDome::PENDING).count().await;
    assert!(matches!(total, Err(RepoError::Forbidden)), "{total:?}");
}

#[tokio::test]
async fn only_the_requested_aggregates_are_loaded() {
    let db = db().await;
    insert_table(&db).await;
    let s = setup(&db, ALL);

    let rows = s
        .ctx
        .repo::<OrdersDome>()
        .find()
        .with_count(OrdersDome::ITEMS)
        .with_exists(OrdersDome::FIRST_ITEM)
        .all()
        .await
        .unwrap();

    let row = &rows[0];
    assert!(row.count(OrdersDome::ITEMS).is_ok());
    assert!(row.exists(OrdersDome::FIRST_ITEM).is_ok());
    assert!(row.count(OrdersDome::PENDING).is_err());
    assert!(row.exists(OrdersDome::ITEMS).is_err(), "only counted");
    assert!(row.exists(OrdersDome::PENDING).is_err());
    assert!(row.related(OrdersDome::ITEMS).is_err(), "not contained");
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
        .repo::<OrdersDome>()
        .find()
        .contain(OrdersDome::FIRST_ITEM)
        .with_exists(OrdersDome::FIRST_ITEM)
        .all()
        .await
        .unwrap();

    let got = by_title(&rows, |r| {
        (
            r.related(OrdersDome::FIRST_ITEM).unwrap().is_some(),
            r.exists(OrdersDome::FIRST_ITEM).unwrap(),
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
            ctx.repo::<OrdersDome>()
                .find()
                .filter(orders::Column::Id.is_in(ids))
                .with_count(OrdersDome::ITEMS)
                .with_exists(OrdersDome::ITEMS)
                .with_count(OrdersDome::PENDING)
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
            .all(|r| r.count(OrdersDome::ITEMS).unwrap() == 1)
    );
}

#[tokio::test]
async fn no_aggregate_statement_runs_without_parents() {
    let (db, count) = counted_db().await;
    let s = setup(&db, ALL);
    take(&count);

    let rows = s
        .ctx
        .repo::<OrdersDome>()
        .find()
        .with_count(OrdersDome::ITEMS)
        .all()
        .await
        .unwrap();

    assert!(rows.is_empty());
    assert_eq!(take(&count), 1, "only the parents are read");
}

#[tokio::test]
async fn the_system_counts_children_within_row_access_and_the_other_conditions() {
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
    let s = setup_as(&db, User::system());
    s.log.take();

    let rows = s
        .ctx
        .repo::<OrdersDome>()
        .find()
        .with_count(OrdersDome::PENDING)
        .all()
        .await
        .unwrap();

    assert_eq!(rows[0].count(OrdersDome::PENDING).unwrap(), 1, "a");
    assert_eq!(s.log.take(), ["items:false"]);
}

#[tokio::test]
async fn null_and_non_key_binding_columns_count_as_no_children() {
    let db = db().await;
    let numbered = customers::ActiveModel {
        account_no: Set(Some(42)),
        ..customer_row("numbered")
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
        insert_note(&db, customer, body).await;
    }
    let by_id = setup(&db, ALL)
        .ctx
        .repo::<CustomersDome>()
        .find()
        .order_by_asc(customers::Column::Name)
        .with_count(CustomersDome::NOTES)
        .all()
        .await
        .unwrap();
    let by_number = numbered_setup(&db)
        .ctx
        .repo::<NumberedCustomers>()
        .find()
        .order_by_asc(customers::Column::Name)
        .with_count(NumberedCustomers::NOTES)
        .all()
        .await
        .unwrap();

    let names: Vec<&str> = by_id.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["numbered", "unnumbered"]);
    let by_id = by_id.iter().map(|c| c.count(CustomersDome::NOTES).unwrap());
    assert_eq!(by_id.collect::<Vec<_>>(), [2, 0]);
    let by_number = by_number
        .iter()
        .map(|c| c.count(NumberedCustomers::NOTES).unwrap());
    assert_eq!(by_number.collect::<Vec<_>>(), [3, 0]);
}

#[tokio::test]
async fn a_page_counts_only_its_own_parents_and_has_still_filters() {
    let db = db().await;
    insert_table(&db).await;
    let s = setup(&db, ALL);

    let page = s
        .ctx
        .repo::<OrdersDome>()
        .find()
        .order_by_asc(orders::Column::Title)
        .limit(2)
        .offset(3)
        .with_count(OrdersDome::ITEMS)
        .all()
        .await
        .unwrap();
    let filtered = s
        .ctx
        .repo::<OrdersDome>()
        .find()
        .with_count(OrdersDome::ITEMS)
        .has(OrdersDome::PENDING)
        .all()
        .await
        .unwrap();

    assert_eq!(
        by_title(&page, |r| r.count(OrdersDome::ITEMS).unwrap()),
        pairs(&[("secret_only", 0), ("two_visible", 2)])
    );
    assert_eq!(
        by_title(&filtered, |r| r.count(OrdersDome::ITEMS).unwrap()),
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
    tx.repo::<ItemsDome>()
        .insert(order_items::ActiveModel {
            order_id: Set(o.id),
            name: Set("b".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let inside = tx
        .repo::<OrdersDome>()
        .find()
        .with_count(OrdersDome::ITEMS)
        .all()
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    let after = s
        .ctx
        .repo::<OrdersDome>()
        .find()
        .with_count(OrdersDome::ITEMS)
        .all()
        .await
        .unwrap();

    assert_eq!(inside[0].count(OrdersDome::ITEMS).unwrap(), 2);
    assert_eq!(after[0].count(OrdersDome::ITEMS).unwrap(), 1);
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
        .repo::<OrdersDome>()
        .insert(orders::ActiveModel {
            customer_id: Set(c.id),
            title: Set("kept".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    outer.commit().await.unwrap();

    let titles: Vec<String> = s
        .ctx
        .repo::<OrdersDome>()
        .find()
        .all()
        .await
        .unwrap()
        .into_iter()
        .map(|o| o.into_model().title)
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
    let s = numbered_setup(&db);
    let repo = || s.ctx.repo::<NumberedOrders>();

    let rows = repo()
        .find()
        .order_by_asc(orders::Column::Id)
        .with_count(NumberedOrders::ITEMS)
        .with_exists(NumberedOrders::ITEMS)
        .with_count(NumberedOrders::SAME_CUSTOMER)
        .all()
        .await
        .unwrap();
    let with_items: Vec<i64> = repo()
        .find()
        .has(NumberedOrders::ITEMS)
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
                o.count(NumberedOrders::ITEMS).unwrap(),
                o.exists(NumberedOrders::ITEMS).unwrap(),
                o.count(NumberedOrders::SAME_CUSTOMER).unwrap(),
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
        .contain(NumberedOrders::ITEMS)
        .contain(NumberedOrders::SAME_CUSTOMER)
        .all()
        .await
        .unwrap();
    for row in contained {
        let &(_, count, _, peers) = expected.iter().find(|(id, ..)| *id == row.id).unwrap();
        assert_eq!(
            u64::try_from(row.related(NumberedOrders::ITEMS).unwrap().len()).unwrap(),
            count
        );
        assert_eq!(
            u64::try_from(row.related(NumberedOrders::SAME_CUSTOMER).unwrap().len()).unwrap(),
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
        .repo::<OrdersDome>()
        .find()
        .order_by_asc(orders::Column::Id)
        .with_count(OrdersDome::ITEMS)
        .with_exists(OrdersDome::ITEMS)
        .all()
        .await
        .unwrap();

    assert_eq!(
        rows.iter().map(|o| o.id).collect::<Vec<_>>(),
        [order.id, empty.id]
    );
    assert_eq!(rows[0].count(OrdersDome::ITEMS), Ok(1));
    assert_eq!(rows[0].exists(OrdersDome::ITEMS), Ok(true));
    assert_eq!(rows[1].count(OrdersDome::ITEMS), Ok(0));
    assert_eq!(rows[1].exists(OrdersDome::ITEMS), Ok(false));
    for row in &rows {
        assert!(row.count(OrdersDome::ITEMS_AS_NOTES).is_err());
        assert!(row.exists(OrdersDome::ITEMS_AS_ONE).is_err());
        assert!(row.count(OrdersDome::PENDING).is_err());
        assert!(row.exists(OrdersDome::PENDING).is_err());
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
        .repo::<CountriesDome>()
        .find()
        .order_by_asc(countries::Column::Id)
        .with_count(CountriesDome::SAME_REGION)
        .all()
        .await
        .unwrap()
        .iter()
        .map(|c| (c.id, c.count(CountriesDome::SAME_REGION).unwrap()))
        .collect();
    let read = s
        .ctx
        .repo::<DocumentsDome>()
        .find()
        .with_count(DocumentsDome::SAME_FOLDER)
        .all()
        .await
        .unwrap();
    let by_id: std::collections::HashMap<uuid::Uuid, u64> = read
        .iter()
        .map(|d| (d.id, d.count(DocumentsDome::SAME_FOLDER).unwrap()))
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
    let s = numbered_setup(&db);
    *s.reassign.lock().unwrap() = Some((order.id, 42));

    let rows = s
        .ctx
        .repo::<NumberedOrders>()
        .find()
        .filter(orders::Column::Id.eq(order.id))
        .with_count(NumberedOrders::ITEMS)
        .with_exists(NumberedOrders::ITEMS)
        .all()
        .await
        .unwrap();

    assert!(s.reassign.lock().unwrap().is_none());
    assert_eq!(rows[0].customer_id, c.id);
    assert_eq!(rows[0].count(NumberedOrders::ITEMS), Ok(1));
    assert_eq!(rows[0].exists(NumberedOrders::ITEMS), Ok(true));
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
                .repo::<OrdersDome>()
                .find()
                .filter(orders::Column::Id.is_in(ids))
                .with_count(OrdersDome::ITEMS)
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

#[tokio::test]
async fn the_json_has_the_counts_and_the_answers_that_were_asked_for() {
    let db = db().await;
    insert_table(&db).await;
    let s = setup(&db, ALL);
    let orders = s.ctx.repo::<OrdersDome>();

    let rows = orders
        .find()
        .order_by_asc(orders::Column::Id)
        .with_count(OrdersDome::ITEMS)
        .with_exists(OrdersDome::ITEMS)
        .with_exists(OrdersDome::FIRST_ITEM)
        .all()
        .await
        .unwrap();
    let json = orders.to_json(&rows).await.unwrap();

    let read: Vec<Value> = json
        .iter()
        .map(|row| json!([row["title"], row["items_count"], row["items_exists"]]))
        .collect();
    assert_eq!(
        read,
        [
            json!(["two_visible", 2, true]),
            json!(["secret_only", 0, false]),
            json!(["deleted_only", 0, false]),
            json!(["done_only", 1, true]),
            json!(["none", 0, false]),
        ]
    );
    for row in &json {
        assert_eq!(row["first_item_exists"], row["items_exists"]);
        for name in ["items", "pending_count", "pending_exists"] {
            assert_eq!(row.get(name), None, "{name}");
        }
    }
}

#[tokio::test]
async fn a_count_is_next_to_the_rows_of_the_same_association() {
    let db = db().await;
    insert_table(&db).await;
    let s = setup(&db, ALL);
    let orders = s.ctx.repo::<OrdersDome>();

    let row = orders
        .find()
        .filter(orders::Column::Title.eq("two_visible"))
        .contain(OrdersDome::ITEMS)
        .with_count(OrdersDome::ITEMS)
        .first()
        .await
        .unwrap()
        .unwrap();
    let json = orders.to_json_one(&row).await.unwrap();

    assert_eq!(json["items"].as_array().unwrap().len(), 2);
    assert_eq!(json["items_count"], 2);
    assert_eq!(json["items"][0].get("items_count"), None);
}

#[tokio::test]
async fn rows_of_which_only_some_were_counted_are_a_usage_error() {
    let db = db().await;
    insert_table(&db).await;
    let s = setup(&db, ALL);
    let orders = s.ctx.repo::<OrdersDome>();
    let find = || orders.find().limit(1);

    for counted in [
        find().with_count(OrdersDome::ITEMS),
        find().with_exists(OrdersDome::ITEMS),
    ] {
        let mut rows = counted.all().await.unwrap();
        rows.extend(find().all().await.unwrap());
        match orders.to_json(&rows).await {
            Err(RepoError::Usage(e)) => assert!(e.to_string().contains("items"), "{e}"),
            other => panic!("expected Usage: {other:?}"),
        }
    }
}

mod boards {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "counted_boards")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub parent_id: Option<i64>,
        #[serde(rename = "posts_count")]
        pub post_total: i64,
        pub secrets_count: i64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// Boards whose columns, associations and virtual fields have the names of counts.
struct Boards;

type Children = HasManyOf<Boards, Boards>;

impl Boards {
    const POSTS: Children = HasManyOf::new("posts", boards::Column::ParentId);
    const SECRETS: Children = HasManyOf::new("secrets", boards::Column::ParentId);
    const LINKS: Children = HasManyOf::new("links", boards::Column::ParentId);
    const LINKS_COUNT: Children = HasManyOf::new("links_count", boards::Column::ParentId);
    const NOTES: Children = HasManyOf::new("notes", boards::Column::ParentId);
    const NOTES_EXISTS: VirtualField<boards::Entity, bool> = VirtualField::new("notes_exists");
}

impl Dome for Boards {
    type Entity = boards::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, boards::Entity>) -> DomeConfig<'_, boards::Entity> {
        e.hidden(boards::Column::SecretsCount)
            .association(Self::POSTS)
            .association(Self::SECRETS)
            .association(Self::LINKS)
            .association(Self::LINKS_COUNT)
            .association(Self::NOTES)
            .virtual_field(Self::NOTES_EXISTS, |f| {
                f.value(|_, _| Box::pin(async { Ok(true) }))
            })
    }
}

#[tokio::test]
async fn a_count_with_the_name_of_something_else_is_a_usage_error_of_the_json_only() {
    let db = db().await;
    create_table(&db, boards::Entity).await;
    let mut r = Registry::new();
    r.add(Boards);
    r.verify();
    let ctx = system_context(&db, r);
    let boards = ctx.repo::<Boards>();
    let parent = boards.insert(board(None)).await.unwrap().id;
    boards.insert(board(Some(parent))).await.unwrap();
    let find = || boards.find().filter(boards::Column::Id.eq(parent));

    for (association, key) in [
        (Boards::POSTS, "posts_count"),
        (Boards::SECRETS, "secrets_count"),
        (Boards::LINKS, "links_count"),
    ] {
        let rows = find().with_count(association).all().await.unwrap();
        assert_eq!(rows[0].count(association), Ok(1), "{key}");
        assert_taken(boards.to_json(&rows).await, key);
    }
    let rows = find().with_exists(Boards::NOTES).all().await.unwrap();
    assert_eq!(rows[0].exists(Boards::NOTES), Ok(true));
    assert_taken(boards.to_json(&rows).await, "notes_exists");

    // The other value of the same association has a name of its own.
    let rows = find().with_count(Boards::NOTES).all().await.unwrap();
    let json = boards.to_json(&rows).await.unwrap();
    assert_eq!(json[0]["notes_count"], 1);
    assert_eq!(json[0]["notes_exists"], true);
}

fn board(parent_id: Option<i64>) -> boards::ActiveModel {
    boards::ActiveModel {
        parent_id: Set(parent_id),
        post_total: Set(9),
        secrets_count: Set(9),
        ..Default::default()
    }
}

fn assert_taken<T: std::fmt::Debug>(result: Result<T, RepoError>, key: &str) {
    match result {
        Err(RepoError::Usage(e)) => assert!(e.to_string().contains(key), "{e}"),
        other => panic!("expected Usage for {key}: {other:?}"),
    }
}

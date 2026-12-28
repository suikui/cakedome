//! Typed `contain` (nested `with`, `contain_default`, `query`) and the JSON of loaded rows
//! (`to_json`, `_joinData`).

use crate::common::Conventions;
use cakedome::Context;

use cakedome::association::{BelongsToOf, HasManyOf, HasOneOf, LoadQuery, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::policy::{Action, ColumnAccess};
use cakedome::registry::Registry;
use cakedome::repo::{Containable, Find, Loaded, NotLoaded, RepoError};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, Set};
use serde_json::{Value, json};

use crate::common::registry;
use crate::entities::{
    customer_billings, customers, master_tags, order_items, orders, setting_order_tags,
};
use crate::support::{
    context, customer_row, db, insert_customer, insert_order, insert_tag, is_usage_error, item_row,
    past, record_sql, system_context, user,
};

const TS: &str = "2020-01-01T00:00:00Z";

const ALL: &[&str] = &[
    "entity.customers.*",
    "entity.customer_billings.*",
    "entity.orders.*",
    "entity.order_items.*",
    "entity.setting_order_tags.*",
    "entity.master_tags.*",
];

/// Switches that change the Domes of one test.
#[derive(Clone, Copy, Default)]
struct Setup {
    /// `customers.email` is unreadable at table level.
    hide_email: bool,
    /// `customers.email` is `hidden` in the registration.
    hidden_email_column: bool,
    /// `setting_order_tags.note` is unreadable.
    hide_note: bool,
}

struct TagsDome;

impl Dome for TagsDome {
    type Entity = master_tags::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, master_tags::Entity>) -> DomeConfig<'_, master_tags::Entity> {
        e.conventions()
    }
}

struct JunctionDome(Setup);

#[async_trait]
impl Dome for JunctionDome {
    type Entity = setting_order_tags::Entity;

    crate::common::can_by_user!();

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<setting_order_tags::Entity>, RepoError> {
        let access = ColumnAccess::all();
        if self.0.hide_note {
            return Ok(access.hide(setting_order_tags::Column::Note));
        }
        Ok(access)
    }
}

struct ItemsDome;

impl ItemsDome {
    const TAG: BelongsToOf<Self, TagsDome> = BelongsToOf::new("tag", order_items::Column::TagId);
}

impl Dome for ItemsDome {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, order_items::Entity>) -> DomeConfig<'_, order_items::Entity> {
        e.conventions().association(Self::TAG)
    }
}

struct BillingsDome;

impl Dome for BillingsDome {
    type Entity = customer_billings::Entity;

    crate::common::can_by_user!();

    fn initialize(
        e: DomeConfig<'_, customer_billings::Entity>,
    ) -> DomeConfig<'_, customer_billings::Entity> {
        e.conventions()
    }
}

struct CustomersDome(Setup);

impl CustomersDome {
    const ORDERS: HasManyOf<Self, OrdersDome> =
        HasManyOf::new("orders", orders::Column::CustomerId);
    const BILLING: HasOneOf<Self, BillingsDome> =
        HasOneOf::new("billing", customer_billings::Column::CustomerId);
}

#[async_trait]
impl Dome for CustomersDome {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.conventions()
            .association(Self::ORDERS)
            .association(Self::BILLING)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        vec!["orders", "orders.tags"]
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<customers::Entity>, RepoError> {
        let mut access = ColumnAccess::all();
        if self.0.hide_email {
            access = access.hide(customers::Column::Email);
        }
        Ok(access)
    }
}

struct OrdersDome;

impl OrdersDome {
    const CUSTOMER: BelongsToOf<Self, CustomersDome> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    const ITEMS: HasManyOf<Self, ItemsDome> = HasManyOf::new("items", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, JunctionDome, TagsDome> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

impl Dome for OrdersDome {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::CUSTOMER)
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        vec!["customer", "items", "items.tag", "tags"]
    }
}

type Customers = CustomersDome;
type Items = ItemsDome;
type Orders = OrdersDome;
type Tags = TagsDome;

fn build_registry(s: Setup) -> Registry {
    let mut r: Registry = registry();
    r.add(TagsDome);
    r.add(JunctionDome(s)).conventions();
    r.add(ItemsDome);
    r.add(BillingsDome);
    let c = r.add(CustomersDome(s));
    if s.hidden_email_column {
        c.hidden(customers::Column::Email);
    }
    r.add(OrdersDome);
    r.verify();
    r
}

fn ctx_with(db: &DatabaseConnection, patterns: &[&str], setup: Setup) -> Context {
    context(db, user(patterns), build_registry(setup))
}

fn ctx(db: &DatabaseConnection) -> Context {
    ctx_with(db, ALL, Setup::default())
}

async fn customer_with_email(db: &DatabaseConnection, name: &str, email: &str) -> customers::Model {
    customers::ActiveModel {
        email: Set(Some(email.to_string())),
        ..customer_row(name)
    }
    .insert(db)
    .await
    .unwrap()
}

async fn item(
    db: &DatabaseConnection,
    order_id: i64,
    name: &str,
    seq: i32,
    tag_id: Option<i64>,
    active: bool,
) -> order_items::Model {
    order_items::ActiveModel {
        tag_id: Set(tag_id),
        is_active: Set(active),
        ..item_row(order_id, name, seq)
    }
    .insert(db)
    .await
    .unwrap()
}

async fn link(
    db: &DatabaseConnection,
    order_id: i64,
    tag_id: i64,
    seq: i32,
    note: Option<&str>,
) -> setting_order_tags::Model {
    setting_order_tags::ActiveModel {
        order_id: Set(order_id),
        tag_id: Set(tag_id),
        seq: Set(seq),
        note: Set(note.map(str::to_string)),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn billing(db: &DatabaseConnection, customer_id: i64, name: &str) {
    customer_billings::ActiveModel {
        customer_id: Set(customer_id),
        billing_name: Set(name.to_string()),
        address: Set(Some("東京".to_string())),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
}

/// A customer with one order of two items (the first has a tag) and one linked tag.
async fn full_order(db: &DatabaseConnection, prefix: &str) -> orders::Model {
    let c = insert_customer(db, &format!("{prefix}_顧客"), true).await;
    let t = insert_tag(db, &format!("{prefix}_a"), true).await;
    let u = insert_tag(db, &format!("{prefix}_b"), true).await;
    let o = insert_order(db, c.id, &format!("{prefix}_注文")).await;
    item(db, o.id, "明細1", 1, Some(t.id), true).await;
    item(db, o.id, "明細2", 2, None, true).await;
    link(db, o.id, u.id, 1, None).await;
    o
}

fn tag_codes(items: &[Loaded<order_items::Model>]) -> Vec<String> {
    items
        .iter()
        .map(|i| {
            i.related(ItemsDome::TAG)
                .unwrap()
                .map(|t| t.code.clone())
                .unwrap_or_else(|| "-".to_string())
        })
        .collect()
}

fn item_names(items: &[Loaded<order_items::Model>]) -> Vec<&str> {
    items.iter().map(|i| i.name.as_str()).collect()
}

fn tag_code_list(tags: &[Loaded<master_tags::Model>]) -> Vec<&str> {
    tags.iter().map(|t| t.code.as_str()).collect()
}

async fn read_order<A: Containable<OrdersDome>>(
    ctx: &Context,
    id: i64,
    contain: A,
) -> Loaded<orders::Model> {
    ctx.repo::<OrdersDome>()
        .find()
        .filter(orders::Column::Id.eq(id))
        .contain(contain)
        .all()
        .await
        .unwrap()
        .remove(0)
}

// ---- the rows of `find` ----

fn with_details<'c>(
    mut find: Find<'c, OrdersDome>,
    customer: bool,
    items: bool,
) -> Find<'c, OrdersDome> {
    if customer {
        find = find.contain(OrdersDome::CUSTOMER);
    }
    if items {
        find = find
            .contain(OrdersDome::ITEMS)
            .with_count(OrdersDome::ITEMS);
    }
    find
}

#[tokio::test]
async fn the_associations_to_read_can_be_chosen_at_run_time() {
    let db = db().await;
    let order = full_order(&db, "x").await;
    let ctx = ctx(&db);
    let repo = ctx.repo::<OrdersDome>();
    for (customer, items) in [(false, false), (true, false), (false, true), (true, true)] {
        let rows = with_details(repo.find(), customer, items).all().await;
        let rows = rows.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, order.id);
        assert_eq!(rows[0].related(OrdersDome::CUSTOMER).is_ok(), customer);
        assert_eq!(rows[0].related(OrdersDome::ITEMS).is_ok(), items);
        assert_eq!(rows[0].count(OrdersDome::ITEMS).is_ok(), items);

        let first = with_details(repo.find(), customer, items).first().await;
        let first = first.unwrap().unwrap();
        assert_eq!(first.related(OrdersDome::ITEMS).is_ok(), items);
        assert_eq!(first.into_model(), order);
    }
}

#[tokio::test]
async fn rows_read_without_contain_go_to_json_and_load_as_they_are() {
    let mut db = db().await;
    let order = full_order(&db, "x").await;
    let sql = record_sql(&mut db);
    let ctx = ctx(&db);
    let repo = ctx.repo::<OrdersDome>();

    sql.take();
    let rows = repo.find().all().await.unwrap();
    assert_eq!(sql.take().len(), 1, "one statement without an association");

    let json = repo.to_json(&rows).await.unwrap();
    assert_eq!(json[0]["title"], order.title);
    assert!(json[0].get("items").is_none());

    let items = repo.load(&rows, OrdersDome::ITEMS).await.unwrap();
    assert_eq!(items[&order.id].len(), 2);
    let models: Vec<orders::Model> = rows.into_iter().map(Loaded::into_model).collect();
    assert_eq!(models, std::slice::from_ref(&order));
    let of_models = repo.load(&models, OrdersDome::ITEMS).await.unwrap();
    assert_eq!(of_models, items);
    let first = |q: LoadQuery<ItemsDome>| q.filter(order_items::Column::Seq.eq(1));
    let of_one = repo.load_where(&[order], OrdersDome::ITEMS, first).await;
    assert_eq!(of_one.unwrap()[&models[0].id].len(), 1);
}

// ---- conditions around `contain` ----

#[tokio::test]
async fn a_query_is_the_same_whichever_side_of_contain_it_is_written_on() {
    let mut db = db().await;
    let c = insert_customer(&db, "顧客", true).await;
    for title in ["a", "b", "c", "d"] {
        let o = insert_order(&db, c.id, title).await;
        item(&db, o.id, title, 1, None, true).await;
    }
    let sql = record_sql(&mut db);
    let ctx = ctx(&db);
    let repo = ctx.repo::<OrdersDome>();

    let before = repo
        .find()
        .filter(orders::Column::Title.ne("a"))
        .has(OrdersDome::CUSTOMER)
        .has_where(OrdersDome::ITEMS, order_items::Column::Name.ne("b"))
        .order_by_desc(orders::Column::Title)
        .limit(1)
        .offset(1)
        .lock_exclusive()
        .contain(OrdersDome::ITEMS)
        .with_count(OrdersDome::ITEMS)
        .all()
        .await
        .unwrap();
    let statements = sql.take();
    let after = repo
        .find()
        .contain(OrdersDome::ITEMS)
        .with_count(OrdersDome::ITEMS)
        .filter(orders::Column::Title.ne("a"))
        .has(OrdersDome::CUSTOMER)
        .has_where(OrdersDome::ITEMS, order_items::Column::Name.ne("b"))
        .order_by_desc(orders::Column::Title)
        .limit(1)
        .offset(1)
        .lock_exclusive()
        .all()
        .await
        .unwrap();

    assert_eq!(sql.take(), statements);
    for rows in [&before, &after] {
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "c");
        assert_eq!(rows[0].related(OrdersDome::ITEMS).unwrap()[0].name, "c");
        assert_eq!(rows[0].count(OrdersDome::ITEMS).unwrap(), 1);
    }
}

#[tokio::test]
async fn count_and_subquery_after_contain_read_no_association() {
    let mut db = db().await;
    let c = insert_customer(&db, "顧客", true).await;
    for title in ["a", "b", "c"] {
        let o = insert_order(&db, c.id, title).await;
        item(&db, o.id, title, 1, None, true).await;
    }
    let sql = record_sql(&mut db);
    let ctx = ctx(&db);
    let repo = ctx.repo::<OrdersDome>();
    let find = || {
        repo.find()
            .contain(OrdersDome::ITEMS)
            .filter(orders::Column::Title.ne("a"))
    };

    assert_eq!(find().limit(1).count().await.unwrap(), 2);
    let ids = find().subquery(orders::Column::Id).await.unwrap();
    let rows = repo
        .find()
        .filter(orders::Column::Id.in_subquery(ids))
        .all()
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    let read_items = |q: &String| q.contains("order_items");
    assert!(!sql.take().iter().any(read_items));

    let mut chunks = find().chunk_by_id(1).unwrap();
    let mut titles = Vec::new();
    while let Some(page) = chunks.next_page().await.unwrap() {
        assert_eq!(page[0].related(OrdersDome::ITEMS).unwrap().len(), 1);
        titles.push(page[0].title.clone());
    }
    assert_eq!(titles, ["b", "c"]);
}

#[tokio::test]
async fn first_after_contain_reads_the_associations_of_one_row() {
    let mut db = db().await;
    let c = insert_customer(&db, "顧客", true).await;
    let mut ids = Vec::new();
    for title in ["a", "b"] {
        let o = insert_order(&db, c.id, title).await;
        item(&db, o.id, title, 1, None, true).await;
        ids.push(o.id);
    }
    let sql = record_sql(&mut db);
    let ctx = ctx(&db);
    let repo = ctx.repo::<OrdersDome>();
    let find = || {
        repo.find()
            .order_by_desc(orders::Column::Title)
            .contain(OrdersDome::ITEMS)
            .with_count(OrdersDome::ITEMS)
    };

    let row = find().first().await.unwrap().unwrap();
    assert_eq!(row.title, "b");
    assert_eq!(
        item_names(row.related(OrdersDome::ITEMS).unwrap()),
        [row.title.as_str()]
    );
    assert_eq!(row.count(OrdersDome::ITEMS).unwrap(), 1);
    let first = sql.take();
    let all = find().limit(1).all().await.unwrap();
    assert_eq!(all[0].id, row.id);
    assert_eq!(first, sql.take());

    let none = find().filter(orders::Column::Id.is_not_in(ids));
    assert!(none.first().await.unwrap().is_none());
}

// ---- nested `with` ----

#[tokio::test]
async fn nested_belongs_to_attaches_the_tag_and_none_when_absent() {
    let db = db().await;
    let ctx = ctx(&db);
    let c = insert_customer(&db, "顧客", true).await;
    let a = insert_tag(&db, "a", true).await;
    let b = insert_tag(&db, "b", true).await;
    let o1 = insert_order(&db, c.id, "注文1").await;
    let o2 = insert_order(&db, c.id, "注文2").await;
    item(&db, o1.id, "明細1", 1, Some(a.id), true).await;
    item(&db, o1.id, "明細2", 2, None, true).await;
    item(&db, o2.id, "明細3", 1, Some(b.id), true).await;

    let rows = ctx
        .repo::<Orders>()
        .find()
        .filter(orders::Column::Id.is_in([o1.id, o2.id]))
        .order_by_asc(orders::Column::Id)
        .contain(OrdersDome::ITEMS.with(ItemsDome::TAG))
        .all()
        .await
        .unwrap();

    assert_eq!(
        tag_codes(rows[0].related(OrdersDome::ITEMS).unwrap()),
        ["a", "-"]
    );
    assert_eq!(
        tag_codes(rows[1].related(OrdersDome::ITEMS).unwrap()),
        ["b"]
    );
}

#[tokio::test]
async fn three_levels_and_two_associations_on_one_level() {
    let db = db().await;
    let ctx = ctx(&db);
    let c = insert_customer(&db, "顧客", true).await;
    let a = insert_tag(&db, "a", true).await;
    let b = insert_tag(&db, "b", true).await;
    let o1 = insert_order(&db, c.id, "注文1").await;
    let o2 = insert_order(&db, c.id, "注文2").await;
    item(&db, o1.id, "明細1", 1, Some(a.id), true).await;
    link(&db, o1.id, b.id, 1, None).await;

    let rows = ctx
        .repo::<Customers>()
        .find()
        .filter(customers::Column::Id.eq(c.id))
        .contain(
            CustomersDome::ORDERS
                .with(OrdersDome::ITEMS.with(ItemsDome::TAG))
                .with(OrdersDome::TAGS),
        )
        .all()
        .await
        .unwrap();

    let orders = rows[0].related(CustomersDome::ORDERS).unwrap();
    let ids: Vec<i64> = orders.iter().map(|o| o.id).collect();
    assert_eq!(ids, [o1.id, o2.id]);
    assert_eq!(
        tag_codes(orders[0].related(OrdersDome::ITEMS).unwrap()),
        ["a"]
    );
    assert_eq!(
        tag_code_list(orders[0].related(OrdersDome::TAGS).unwrap()),
        ["b"]
    );
    assert!(orders[1].related(OrdersDome::ITEMS).unwrap().is_empty());
    assert!(orders[1].related(OrdersDome::TAGS).unwrap().is_empty());
}

#[tokio::test]
async fn belongs_to_target_gets_its_own_nested_association() {
    let db = db().await;
    let ctx = ctx(&db);
    let c = insert_customer(&db, "顧客", true).await;
    let o1 = insert_order(&db, c.id, "注文1").await;
    let o2 = insert_order(&db, c.id, "注文2").await;

    let rows = ctx
        .repo::<Orders>()
        .find()
        .filter(orders::Column::Id.is_in([o1.id, o2.id]))
        .order_by_asc(orders::Column::Id)
        .contain(OrdersDome::CUSTOMER.with(CustomersDome::ORDERS))
        .all()
        .await
        .unwrap();

    assert_eq!(rows.len(), 2);
    for row in &rows {
        let customer = row.related(OrdersDome::CUSTOMER).unwrap().unwrap();
        let ids: Vec<i64> = customer
            .related(CustomersDome::ORDERS)
            .unwrap()
            .iter()
            .map(|o| o.id)
            .collect();
        assert_eq!(ids, [o1.id, o2.id]);
    }
}

#[tokio::test]
async fn a_level_without_with_is_not_loaded() {
    let db = db().await;
    let ctx = ctx(&db);
    let o = full_order(&db, "nl").await;

    let row = read_order(&ctx, o.id, OrdersDome::ITEMS).await;

    let items = row.related(OrdersDome::ITEMS).unwrap();
    let err = items[0].related(ItemsDome::TAG).unwrap_err();
    assert_eq!(err, NotLoaded { name: "tag" });
    assert_eq!(
        err.to_string(),
        "association tag was not loaded: read it with contain, with_count or with_exists, in the same declaration"
    );
    assert!(matches!(RepoError::from(err), RepoError::Usage(_)));
    assert_eq!(row.related(OrdersDome::TAGS).unwrap_err().name, "tags");
}

#[tokio::test]
async fn nested_target_needs_view_permission_which_the_system_has() {
    let db = db().await;
    let o = full_order(&db, "perm").await;

    let ctx = ctx_with(
        &db,
        &["entity.orders.*", "entity.order_items.*"],
        Setup::default(),
    );
    let res = ctx
        .repo::<Orders>()
        .find()
        .filter(orders::Column::Id.eq(o.id))
        .contain(OrdersDome::ITEMS.with(ItemsDome::TAG))
        .all()
        .await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");

    let system = system_context(&db, build_registry(Setup::default()));
    let rows = system
        .repo::<Orders>()
        .find()
        .filter(orders::Column::Id.eq(o.id))
        .contain(OrdersDome::ITEMS.with(ItemsDome::TAG))
        .all()
        .await
        .unwrap();
    assert_eq!(
        tag_codes(rows[0].related(OrdersDome::ITEMS).unwrap()),
        ["perm_a", "-"]
    );
}

/// The answer does not depend on the rows: none, no children, no links, only NULL foreign keys.
#[tokio::test]
async fn an_association_the_viewer_may_not_use_is_forbidden_before_any_row_is_read() {
    let mut db = db().await;
    let sql = record_sql(&mut db);
    let patterns = [
        "entity.orders.*",
        "entity.order_items.*",
        "entity.setting_order_tags.*",
    ];
    let ctx = ctx_with(&db, &patterns, Setup::default());
    let (orders, items) = (ctx.repo::<Orders>(), ctx.repo::<Items>());
    let mut stored: Vec<orders::Model> = Vec::new();

    for step in 0..3 {
        match step {
            0 => {}
            1 => stored.push(insert_order(&db, 1, "o").await),
            _ => {
                item(&db, stored[0].id, "i", 1, None, true).await;
            }
        }
        sql.take();

        let customer = orders.find().contain(OrdersDome::CUSTOMER).all().await;
        assert!(matches!(customer, Err(RepoError::Forbidden)), "{step}");
        let tags = orders.find().contain(OrdersDome::TAGS).all().await;
        assert!(matches!(tags, Err(RepoError::Forbidden)), "{step}");
        let nested = OrdersDome::ITEMS.with(ItemsDome::TAG);
        let nested = orders.find().contain(nested).all().await;
        assert!(matches!(nested, Err(RepoError::Forbidden)), "{step}");
        let tag = items.find().contain(ItemsDome::TAG).all().await;
        assert!(matches!(tag, Err(RepoError::Forbidden)), "{step}");
        let loaded = orders.load(&stored, OrdersDome::TAGS).await;
        assert!(matches!(loaded, Err(RepoError::Forbidden)), "{step}");
        assert_eq!(sql.take(), Vec::<String>::new(), "{step}");

        let rows = orders.find().contain(OrdersDome::ITEMS).all().await;
        assert_eq!(rows.unwrap().len(), stored.len());
        let counted = orders.find().contain(OrdersDome::CUSTOMER).count().await;
        assert_eq!(counted.unwrap(), stored.len() as u64);
    }
}

/// `can` fails, so its error shows that it was asked.
struct AskedTags;

#[async_trait]
impl Dome for AskedTags {
    type Entity = master_tags::Entity;

    async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Err(RepoError::app("asked"))
    }
}

struct ItemsOfAskedTags;

impl ItemsOfAskedTags {
    const TAG: BelongsToOf<Self, AskedTags> = BelongsToOf::new("tag", order_items::Column::TagId);
}

impl Dome for ItemsOfAskedTags {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, order_items::Entity>) -> DomeConfig<'_, order_items::Entity> {
        e.conventions().association(Self::TAG)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        vec!["tag"]
    }
}

#[tokio::test]
async fn the_rows_are_authorized_before_their_associations_are_asked() {
    let db = db().await;
    let ctx = |patterns: &[&str]| {
        let mut r = registry();
        r.add(AskedTags).conventions();
        r.add(ItemsOfAskedTags);
        r.verify();
        context(&db, user(patterns), r)
    };
    let read = async |ctx: &Context| {
        let repo = ctx.repo::<ItemsOfAskedTags>();
        let contained = repo.find().contain(ItemsOfAskedTags::TAG).all().await;
        [contained.map(|_| ()), repo.get_detail(1).await.map(|_| ())]
    };

    let viewer = ctx(&["entity.order_items.*"]);
    for res in read(&viewer).await {
        assert!(matches!(res, Err(RepoError::App(_))), "{res:?}");
    }
    for res in read(&ctx(&[])).await {
        assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    }
    let tx = viewer.begin().await.unwrap();
    let failed = tx
        .conn()
        .execute_unprepared("INSERT INTO no_such_table VALUES (1)")
        .await;
    assert!(failed.is_err());
    for res in read(&tx).await {
        assert!(matches!(res, Err(RepoError::Db(_))), "{res:?}");
    }
}

#[tokio::test]
async fn containing_an_association_that_is_not_registered_is_an_error_without_rows_too() {
    const OTHER: HasManyOf<OrdersDome, ItemsDome> =
        HasManyOf::new("other", order_items::Column::OrderId);
    let db = db().await;
    let ctx = ctx(&db);

    let contained = ctx.repo::<Orders>().find().contain(OTHER).all().await;
    let none: [orders::Model; 0] = [];
    let loaded = ctx.repo::<Orders>().load(&none, OTHER).await;

    assert!(is_usage_error(&contained), "{contained:?}");
    assert!(is_usage_error(&loaded), "{loaded:?}");
}

/// Also when there is nothing to query: no rows, or only NULL foreign keys.
#[tokio::test]
async fn a_load_in_a_failed_transaction_is_an_error() {
    let db = db().await;
    let ctx = ctx(&db);
    let o = insert_order(&db, 1, "o").await;
    let untagged = item(&db, o.id, "i", 1, None, true).await;
    let tx = ctx.begin().await.unwrap();
    let failed = tx
        .conn()
        .execute_unprepared("INSERT INTO no_such_table VALUES (1)")
        .await;
    assert!(failed.is_err());

    for rows in [vec![], vec![untagged]] {
        let loaded = tx.repo::<Items>().load(&rows, ItemsDome::TAG).await;
        assert!(matches!(loaded, Err(RepoError::Db(_))), "{loaded:?}");
    }
    let none: [orders::Model; 0] = [];
    let loaded = tx.repo::<Orders>().load(&none, OrdersDome::ITEMS).await;
    assert!(matches!(loaded, Err(RepoError::Db(_))), "{loaded:?}");
    let loaded = tx.repo::<Orders>().load(&none, OrdersDome::TAGS).await;
    assert!(matches!(loaded, Err(RepoError::Db(_))), "{loaded:?}");
}

/// `load` returns plain Models, which cannot hold what is nested.
#[tokio::test]
async fn a_load_refuses_a_nested_association() {
    let db = db().await;
    let ctx = ctx(&db);
    let o = full_order(&db, "nest").await;
    let repo = ctx.repo::<Orders>();

    for rows in [vec![], vec![o.clone()]] {
        let nested = OrdersDome::ITEMS.with(ItemsDome::TAG);
        let loaded = repo.load(&rows, nested).await;
        assert!(is_usage_error(&loaded), "{loaded:?}");
    }

    let first = OrdersDome::ITEMS.query(|q| q.filter(order_items::Column::Seq.eq(1)));
    let loaded = repo.load(std::slice::from_ref(&o), first).await.unwrap();
    assert_eq!(loaded[&o.id].len(), 1);
}

#[tokio::test]
async fn containing_the_same_association_twice_is_an_error() {
    let db = db().await;
    let ctx = ctx(&db);
    let o = full_order(&db, "dup").await;

    let nested = ctx
        .repo::<Orders>()
        .find()
        .filter(orders::Column::Id.eq(o.id))
        .contain(OrdersDome::ITEMS.with(ItemsDome::TAG).with(ItemsDome::TAG))
        .all()
        .await;
    assert!(is_usage_error(&nested), "{nested:?}");

    let top = ctx
        .repo::<Orders>()
        .find()
        .filter(orders::Column::Id.eq(o.id))
        .contain(OrdersDome::ITEMS)
        .contain(OrdersDome::ITEMS)
        .all()
        .await;
    assert!(is_usage_error(&top), "{top:?}");
}

// ---- defaults ----

#[tokio::test]
async fn get_detail_loads_every_default_including_nested() {
    let db = db().await;
    let ctx = ctx(&db);
    let o = full_order(&db, "gd").await;

    let d = ctx.repo::<Orders>().get_detail(o.id).await.unwrap();

    assert_eq!(d.id, o.id);
    assert_eq!(
        d.related(OrdersDome::CUSTOMER).unwrap().unwrap().name,
        "gd_顧客"
    );
    // "items" and "items.tag" are both listed; the items are read once and carry the tags.
    let items = d.related(OrdersDome::ITEMS).unwrap();
    assert_eq!(item_names(items), ["明細1", "明細2"]);
    assert_eq!(tag_codes(items), ["gd_a", "-"]);
    assert_eq!(
        tag_code_list(d.related(OrdersDome::TAGS).unwrap()),
        ["gd_b"]
    );
}

#[tokio::test]
async fn get_detail_is_not_found_or_forbidden_like_get() {
    let db = db().await;
    let ctx_all = ctx(&db);
    let err = ctx_all
        .repo::<Orders>()
        .get_detail(i64::MAX)
        .await
        .unwrap_err();
    assert!(matches!(err, RepoError::NotFound), "{err:?}");

    let o = full_order(&db, "gf").await;
    let ctx = ctx_with(&db, &["entity.customers.view"], Setup::default());
    let err = ctx.repo::<Orders>().get_detail(o.id).await.unwrap_err();
    assert!(matches!(err, RepoError::Forbidden), "{err:?}");
}

#[tokio::test]
async fn levels_the_viewer_cannot_use_are_dropped_silently() {
    let db = db().await;
    let o = full_order(&db, "drop").await;

    // No view of tags: items stay, their tag level and the many-to-many drop.
    let ctx = ctx_with(
        &db,
        &[
            "entity.orders.*",
            "entity.order_items.*",
            "entity.customers.view",
            "entity.setting_order_tags.*",
        ],
        Setup::default(),
    );
    let d = ctx.repo::<Orders>().get_detail(o.id).await.unwrap();
    assert!(d.related(OrdersDome::CUSTOMER).unwrap().is_some());
    let items = d.related(OrdersDome::ITEMS).unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].related(ItemsDome::TAG).unwrap_err().name, "tag");
    assert_eq!(d.related(OrdersDome::TAGS).unwrap_err().name, "tags");

    // No view of the join table drops the many-to-many only.
    let ctx = ctx_with(
        &db,
        &[
            "entity.orders.*",
            "entity.order_items.*",
            "entity.customers.view",
            "entity.master_tags.*",
        ],
        Setup::default(),
    );
    let d = ctx.repo::<Orders>().get_detail(o.id).await.unwrap();
    assert_eq!(
        tag_codes(d.related(OrdersDome::ITEMS).unwrap()),
        ["drop_a", "-"]
    );
    assert_eq!(d.related(OrdersDome::TAGS).unwrap_err().name, "tags");

    // A level below an unusable one goes with it, even if its own target is viewable.
    let ctx = ctx_with(
        &db,
        &[
            "entity.orders.*",
            "entity.customers.view",
            "entity.master_tags.*",
        ],
        Setup::default(),
    );
    let d = ctx.repo::<Orders>().get_detail(o.id).await.unwrap();
    assert_eq!(d.related(OrdersDome::ITEMS).unwrap_err().name, "items");
    assert!(d.related(OrdersDome::CUSTOMER).unwrap().is_some());
}

#[tokio::test]
async fn the_system_keeps_every_level() {
    let db = db().await;
    let o = full_order(&db, "sys").await;
    let system = system_context(&db, build_registry(Setup::default()));

    let d = system.repo::<Orders>().get_detail(o.id).await.unwrap();

    assert_eq!(
        tag_codes(d.related(OrdersDome::ITEMS).unwrap()),
        ["sys_a", "-"]
    );
    assert_eq!(d.related(OrdersDome::TAGS).unwrap().len(), 1);
    assert!(d.related(OrdersDome::CUSTOMER).unwrap().is_some());
}

#[tokio::test]
async fn find_contain_default_applies_to_every_row() {
    let db = db().await;
    let ctx = ctx(&db);
    let o1 = full_order(&db, "fd1").await;
    let o2 = full_order(&db, "fd2").await;

    let rows = ctx
        .repo::<Orders>()
        .find()
        .filter(orders::Column::Id.is_in([o1.id, o2.id]))
        .order_by_asc(orders::Column::Id)
        .contain_default()
        .all()
        .await
        .unwrap();
    assert_eq!(
        tag_codes(rows[0].related(OrdersDome::ITEMS).unwrap()),
        ["fd1_a", "-"]
    );
    assert_eq!(
        tag_codes(rows[1].related(OrdersDome::ITEMS).unwrap()),
        ["fd2_a", "-"]
    );

    let customers = ctx
        .repo::<Customers>()
        .find()
        .filter(customers::Column::Id.eq(o1.customer_id))
        .contain_default()
        .all()
        .await
        .unwrap();
    let orders = customers[0].related(CustomersDome::ORDERS).unwrap();
    assert_eq!(orders.len(), 1);
    assert_eq!(
        tag_code_list(orders[0].related(OrdersDome::TAGS).unwrap()),
        ["fd1_b"]
    );
    // The customers' default has no items.
    assert!(orders[0].related(OrdersDome::ITEMS).is_err());
    assert!(customers[0].related(CustomersDome::BILLING).is_err());
}

#[tokio::test]
async fn explicit_contain_adds_to_the_default_but_not_twice() {
    let db = db().await;
    let ctx = ctx(&db);
    let o = full_order(&db, "mix").await;
    billing(&db, o.customer_id, "請求先").await;

    let customers = ctx
        .repo::<Customers>()
        .find()
        .filter(customers::Column::Id.eq(o.customer_id))
        .contain_default()
        .contain(CustomersDome::BILLING)
        .all()
        .await
        .unwrap();
    assert_eq!(
        customers[0].related(CustomersDome::ORDERS).unwrap().len(),
        1
    );
    assert_eq!(
        customers[0]
            .related(CustomersDome::BILLING)
            .unwrap()
            .unwrap()
            .billing_name,
        "請求先"
    );

    let res = ctx
        .repo::<Customers>()
        .find()
        .filter(customers::Column::Id.eq(o.customer_id))
        .contain_default()
        .contain(CustomersDome::ORDERS)
        .all()
        .await;
    assert!(is_usage_error(&res), "{res:?}");

    let res = ctx
        .repo::<Orders>()
        .find()
        .filter(orders::Column::Id.eq(o.id))
        .contain(OrdersDome::CUSTOMER)
        .contain_default()
        .all()
        .await;
    assert!(is_usage_error(&res), "{res:?}");

    // A Dome without `default_contain` adds nothing, so an explicit contain is the only one.
    let items = ctx
        .repo::<Items>()
        .find()
        .filter(order_items::Column::OrderId.eq(o.id))
        .order_by_asc(order_items::Column::Seq)
        .contain_default()
        .contain(ItemsDome::TAG)
        .all()
        .await
        .unwrap();
    assert_eq!(tag_codes(&items), ["mix_a", "-"]);

    let bare = ctx
        .repo::<Items>()
        .find()
        .filter(order_items::Column::OrderId.eq(o.id))
        .contain_default()
        .all()
        .await
        .unwrap();
    assert_eq!(bare[0].related(ItemsDome::TAG).unwrap_err().name, "tag");
}

// ---- conditions ----

#[tokio::test]
async fn has_many_takes_a_condition_and_an_order() {
    let db = db().await;
    let ctx = ctx(&db);
    let c = insert_customer(&db, "顧客", true).await;
    let o = insert_order(&db, c.id, "注文").await;
    item(&db, o.id, "x", 5, None, true).await;
    item(&db, o.id, "y", 1, None, true).await;
    item(&db, o.id, "z", 7, None, true).await;

    let row = read_order(
        &ctx,
        o.id,
        OrdersDome::ITEMS.query(|q| {
            q.filter(order_items::Column::Seq.gte(5))
                .order_by_desc(order_items::Column::Seq)
        }),
    )
    .await;

    assert_eq!(
        item_names(row.related(OrdersDome::ITEMS).unwrap()),
        ["z", "x"]
    );
}

#[tokio::test]
async fn query_and_with_combine_in_either_order() {
    let db = db().await;
    let ctx = ctx(&db);
    let c = insert_customer(&db, "顧客", true).await;
    let a = insert_tag(&db, "a", true).await;
    let o = insert_order(&db, c.id, "注文").await;
    item(&db, o.id, "小", 1, Some(a.id), true).await;
    item(&db, o.id, "大", 9, Some(a.id), true).await;

    let check = |row: &Loaded<orders::Model>| {
        let items = row.related(OrdersDome::ITEMS).unwrap();
        assert_eq!(item_names(items), ["大"]);
        assert_eq!(tag_codes(items), ["a"]);
    };
    let row = read_order(
        &ctx,
        o.id,
        OrdersDome::ITEMS
            .query(|q| q.filter(order_items::Column::Seq.gte(5)))
            .with(ItemsDome::TAG),
    )
    .await;
    check(&row);
    let row = read_order(
        &ctx,
        o.id,
        OrdersDome::ITEMS
            .with(ItemsDome::TAG)
            .query(|q| q.filter(order_items::Column::Seq.gte(5))),
    )
    .await;
    check(&row);

    // A nested child takes a query too (customers, orders, items).
    let customers = ctx
        .repo::<Customers>()
        .find()
        .filter(customers::Column::Id.eq(c.id))
        .contain(
            CustomersDome::ORDERS
                .with(OrdersDome::ITEMS.query(|q| q.filter(order_items::Column::Seq.lt(5)))),
        )
        .all()
        .await
        .unwrap();
    let orders = customers[0].related(CustomersDome::ORDERS).unwrap();
    assert_eq!(
        item_names(orders[0].related(OrdersDome::ITEMS).unwrap()),
        ["小"]
    );
}

#[tokio::test]
async fn query_twice_ands_the_conditions_and_appends_the_order() {
    let db = db().await;
    let ctx = ctx(&db);
    let c = insert_customer(&db, "顧客", true).await;
    let o = insert_order(&db, c.id, "注文").await;
    item(&db, o.id, "d", 3, None, true).await;
    item(&db, o.id, "b", 5, None, true).await;
    item(&db, o.id, "a", 8, None, true).await;
    item(&db, o.id, "c", 5, None, true).await;

    let row = read_order(
        &ctx,
        o.id,
        OrdersDome::ITEMS
            .query(|q| {
                q.filter(order_items::Column::Seq.gte(4))
                    .order_by_desc(order_items::Column::Seq)
            })
            .query(|q| {
                q.filter(order_items::Column::Seq.lte(5))
                    .order_by_desc(order_items::Column::Name)
            }),
    )
    .await;

    assert_eq!(
        item_names(row.related(OrdersDome::ITEMS).unwrap()),
        ["c", "b"]
    );
}

#[tokio::test]
async fn a_query_cannot_widen_the_target_row_access() {
    let db = db().await;
    let ctx = ctx(&db);
    let c = insert_customer(&db, "顧客", true).await;
    let o = insert_order(&db, c.id, "注文").await;
    item(&db, o.id, "生きている", 1, None, true).await;
    item(&db, o.id, "消した", 2, None, false).await;

    let row = read_order(
        &ctx,
        o.id,
        OrdersDome::ITEMS.query(|q| q.filter(order_items::Column::IsActive.eq(false))),
    )
    .await;

    assert!(row.related(OrdersDome::ITEMS).unwrap().is_empty());
}

#[tokio::test]
async fn belongs_to_is_none_when_the_condition_does_not_match() {
    let db = db().await;
    let ctx = ctx(&db);
    let c = insert_customer(&db, "顧客", true).await;
    let o = insert_order(&db, c.id, "注文").await;

    let hit = read_order(
        &ctx,
        o.id,
        OrdersDome::CUSTOMER.query(|q| q.filter(customers::Column::Name.eq("顧客"))),
    )
    .await;
    assert!(hit.related(OrdersDome::CUSTOMER).unwrap().is_some());

    let miss = read_order(
        &ctx,
        o.id,
        OrdersDome::CUSTOMER.query(|q| q.filter(customers::Column::Name.eq("別の名前"))),
    )
    .await;
    assert!(miss.related(OrdersDome::CUSTOMER).unwrap().is_none());
}

#[tokio::test]
async fn many_to_many_takes_a_condition_and_an_order_over_the_join_order() {
    let db = db().await;
    let ctx = ctx(&db);
    let c = insert_customer(&db, "顧客", true).await;
    let o = insert_order(&db, c.id, "注文").await;
    let a = insert_tag(&db, "a", true).await;
    let b = insert_tag(&db, "b", true).await;
    let d = insert_tag(&db, "c", true).await;
    link(&db, o.id, b.id, 1, None).await;
    link(&db, o.id, a.id, 2, None).await;
    link(&db, o.id, d.id, 3, None).await;

    let plain = read_order(&ctx, o.id, OrdersDome::TAGS).await;
    assert_eq!(
        tag_code_list(plain.related(OrdersDome::TAGS).unwrap()),
        ["b", "a", "c"]
    );

    let row = read_order(
        &ctx,
        o.id,
        OrdersDome::TAGS.query(|q| {
            q.filter(master_tags::Column::Code.ne("b"))
                .order_by_desc(master_tags::Column::Code)
        }),
    )
    .await;

    assert_eq!(
        tag_code_list(row.related(OrdersDome::TAGS).unwrap()),
        ["c", "a"]
    );
}

#[tokio::test]
async fn load_applies_the_query_of_the_declaration() {
    let db = db().await;
    let ctx = ctx(&db);
    let c = insert_customer(&db, "顧客", true).await;
    let o = insert_order(&db, c.id, "注文").await;
    item(&db, o.id, "a", 2, None, true).await;
    item(&db, o.id, "b", 6, None, true).await;
    item(&db, o.id, "c", 9, None, true).await;

    let mut loaded = ctx
        .repo::<Orders>()
        .load(
            std::slice::from_ref(&o),
            OrdersDome::ITEMS.query(|q| {
                q.filter(order_items::Column::Seq.gte(5))
                    .order_by_desc(order_items::Column::Seq)
            }),
        )
        .await
        .unwrap();

    let names: Vec<String> = loaded
        .remove(&o.id)
        .unwrap()
        .into_iter()
        .map(|i| i.name)
        .collect();
    assert_eq!(names, ["c", "b"]);
}

// ---- JSON ----

#[tokio::test]
async fn json_of_a_row_with_nested_associations() {
    let db = db().await;
    let ctx = ctx(&db);
    let c = insert_customer(&db, "顧客A", true).await;
    let a = insert_tag(&db, "a", true).await;
    let b = insert_tag(&db, "b", true).await;
    let o = insert_order(&db, c.id, "注文1").await;
    let i1 = item(&db, o.id, "明細1", 1, Some(a.id), true).await;
    let i2 = item(&db, o.id, "明細2", 2, None, true).await;
    let i3 = item(&db, o.id, "明細3", 3, Some(b.id), true).await;
    let l = link(&db, o.id, a.id, 1, Some("メモ")).await;

    let row = ctx
        .repo::<Orders>()
        .find()
        .filter(orders::Column::Id.eq(o.id))
        .contain(OrdersDome::CUSTOMER)
        .contain(OrdersDome::ITEMS.with(ItemsDome::TAG))
        .contain(OrdersDome::TAGS)
        .all()
        .await
        .unwrap()
        .remove(0);

    let json = ctx.repo::<Orders>().to_json_one(&row).await.unwrap();

    let tag = |t: &master_tags::Model| {
        json!({
            "id": t.id, "code": t.code, "name": t.name, "is_active": true,
        })
    };
    let item_json = |i: &order_items::Model, tag_json: Value| {
        json!({
            "id": i.id, "order_id": o.id, "name": i.name, "tag_id": i.tag_id, "seq": i.seq,
            "is_active": true, "created": TS, "modified": TS,
            "tag": tag_json,
        })
    };
    let mut joined = tag(&a);
    joined["_joinData"] = json!({
        "id": l.id, "order_id": o.id, "tag_id": a.id, "seq": 1, "note": "メモ",
    });
    assert_eq!(
        json,
        json!({
            "id": o.id, "customer_id": c.id, "title": "注文1",
            "is_active": true, "created": TS, "modified": TS,
            "customer": {
                "id": c.id, "name": "顧客A", "email": null, "account_no": null,
                "is_active": true, "created": TS, "modified": TS,
            },
            "items": [
                item_json(&i1, tag(&a)),
                item_json(&i2, Value::Null),
                item_json(&i3, tag(&b)),
            ],
            "tags": [joined],
        })
    );
}

#[tokio::test]
async fn json_of_has_one_has_the_foreign_key() {
    let db = db().await;
    let ctx = ctx(&db);
    let with = insert_customer(&db, "請求あり", true).await;
    let without = insert_customer(&db, "請求なし", true).await;
    billing(&db, with.id, "請求先").await;

    let rows = ctx
        .repo::<Customers>()
        .find()
        .filter(customers::Column::Id.is_in([with.id, without.id]))
        .order_by_asc(customers::Column::Id)
        .contain(CustomersDome::BILLING)
        .all()
        .await
        .unwrap();
    let json = ctx.repo::<Customers>().to_json(&rows).await.unwrap();

    assert_eq!(json[0]["billing"]["billing_name"], "請求先");
    assert_eq!(json[0]["billing"]["customer_id"], with.id);
    assert_eq!(json[1]["billing"], Value::Null);
}

#[tokio::test]
async fn json_of_get_detail_and_of_many_rows() {
    let db = db().await;
    let ctx = ctx(&db);
    let o1 = full_order(&db, "jd1").await;
    let o2 = full_order(&db, "jd2").await;

    let detail = ctx.repo::<Orders>().get_detail(o1.id).await.unwrap();
    let json = ctx.repo::<Orders>().to_json_one(&detail).await.unwrap();
    assert_eq!(json["title"], "jd1_注文");
    assert_eq!(json["customer"]["name"], "jd1_顧客");
    assert_eq!(json["items"][0]["tag"]["code"], "jd1_a");
    assert_eq!(json["items"][1]["tag"], Value::Null);
    assert_eq!(json["tags"][0]["code"], "jd1_b");

    let rows = ctx
        .repo::<Orders>()
        .find()
        .filter(orders::Column::Id.is_in([o1.id, o2.id]))
        .order_by_asc(orders::Column::Id)
        .contain(OrdersDome::ITEMS)
        .all()
        .await
        .unwrap();
    let jsons = ctx.repo::<Orders>().to_json(&rows).await.unwrap();
    assert_eq!(jsons.len(), 2);
    assert_eq!(jsons[0]["title"], "jd1_注文");
    assert_eq!(jsons[1]["title"], "jd2_注文");
    for json in &jsons {
        assert_eq!(json["items"].as_array().unwrap().len(), 2);
        assert!(json.get("customer").is_none(), "{json}");
        assert!(json.get("tags").is_none(), "{json}");
    }
}

#[tokio::test]
async fn json_of_rows_with_an_association_loaded_for_only_some_is_an_error() {
    let db = db().await;
    let ctx = ctx(&db);
    let o1 = full_order(&db, "mix1").await;
    let o2 = full_order(&db, "mix2").await;
    let loaded = read_order(&ctx, o1.id, OrdersDome::ITEMS).await;
    let plain = Loaded::from(ctx.repo::<Orders>().get(o2.id).await.unwrap());

    let mut rows = [loaded, plain];
    for _ in 0..2 {
        let error = ctx.repo::<Orders>().to_json(&rows).await.unwrap_err();
        assert!(
            matches!(&error, RepoError::Usage(e) if e.contains("association items")),
            "{error:?}"
        );
        rows.reverse();
    }
}

#[tokio::test]
async fn unreadable_columns_are_left_out_also_for_the_system() {
    let db = db().await;
    let c = customer_with_email(&db, "顧客", "a@example.com").await;

    let ctx = ctx(&db);
    let model = ctx.repo::<Customers>().get(c.id).await.unwrap();
    let json = ctx
        .repo::<Customers>()
        .to_json_one(&Loaded::from(model.clone()))
        .await
        .unwrap();
    assert_eq!(json["email"], "a@example.com");

    let setup = Setup {
        hide_email: true,
        ..Setup::default()
    };
    let ctx = ctx_with(&db, ALL, setup);
    let json = ctx
        .repo::<Customers>()
        .to_json_one(&Loaded::from(model.clone()))
        .await
        .unwrap();
    assert_eq!(json["name"], "顧客");
    assert!(json.get("email").is_none(), "{json}");

    let system = system_context(&db, build_registry(setup));
    let json = system
        .repo::<Customers>()
        .to_json_one(&Loaded::from(model))
        .await
        .unwrap();
    assert!(json.get("email").is_none(), "{json}");
}

#[tokio::test]
async fn hidden_columns_are_never_output() {
    let db = db().await;
    let c = customer_with_email(&db, "顧客", "a@example.com").await;
    let o = insert_order(&db, c.id, "注文").await;
    let setup = Setup {
        hidden_email_column: true,
        ..Setup::default()
    };
    let ctx = ctx_with(&db, &["*"], setup);

    let row = read_order(&ctx, o.id, OrdersDome::CUSTOMER).await;
    let json = ctx.repo::<Orders>().to_json_one(&row).await.unwrap();
    assert_eq!(json["customer"]["name"], "顧客");
    assert!(json["customer"].get("email").is_none(), "{json}");

    let system = system_context(&db, build_registry(setup));
    let json = system
        .repo::<Customers>()
        .to_json_one(&Loaded::from(c))
        .await
        .unwrap();
    assert!(json.get("email").is_none(), "{json}");
    assert_eq!(json["name"], "顧客");
}

#[tokio::test]
async fn many_to_many_json_carries_the_join_row_of_each_parent() {
    let db = db().await;
    let ctx = ctx(&db);
    let c = insert_customer(&db, "顧客", true).await;
    let o1 = insert_order(&db, c.id, "注文1").await;
    let o2 = insert_order(&db, c.id, "注文2").await;
    let t = insert_tag(&db, "t", true).await;
    let u = insert_tag(&db, "u", true).await;
    let l1 = link(&db, o1.id, t.id, 1, Some("1 の組")).await;
    let l2 = link(&db, o2.id, t.id, 4, Some("2 の組")).await;
    let l3 = link(&db, o1.id, u.id, 2, None).await;

    let rows = ctx
        .repo::<Orders>()
        .find()
        .filter(orders::Column::Id.is_in([o1.id, o2.id]))
        .order_by_asc(orders::Column::Id)
        .contain(OrdersDome::TAGS)
        .all()
        .await
        .unwrap();
    let jsons = ctx.repo::<Orders>().to_json(&rows).await.unwrap();

    let first = &jsons[0]["tags"][0];
    assert_eq!(first["id"], t.id);
    assert_eq!(first["code"], "t");
    assert_eq!(
        first["_joinData"],
        json!({
            "id": l1.id, "order_id": o1.id, "tag_id": t.id, "seq": 1, "note": "1 の組",
        })
    );
    assert!(first.get("note").is_none(), "{first}");
    assert!(first.get("seq").is_none(), "{first}");
    assert_eq!(jsons[0]["tags"][1]["_joinData"]["id"], l3.id);
    assert_eq!(jsons[0]["tags"][1]["_joinData"]["note"], Value::Null);
    // The same tag under the other order carries that order's join row.
    assert_eq!(jsons[1]["tags"][0]["id"], t.id);
    assert_eq!(jsons[1]["tags"][0]["_joinData"]["id"], l2.id);
    assert_eq!(jsons[1]["tags"][0]["_joinData"]["note"], "2 の組");
    assert_eq!(jsons[1]["tags"][0]["_joinData"]["seq"], 4);
}

#[tokio::test]
async fn join_data_follows_the_column_access_of_the_join_table() {
    let db = db().await;
    let c = insert_customer(&db, "顧客", true).await;
    let o = insert_order(&db, c.id, "注文").await;
    let t = insert_tag(&db, "t", true).await;
    link(&db, o.id, t.id, 7, Some("秘密")).await;
    let setup = Setup {
        hide_note: true,
        ..Setup::default()
    };
    let ctx = ctx_with(&db, ALL, setup);

    let row = read_order(&ctx, o.id, OrdersDome::TAGS).await;
    let json = ctx.repo::<Orders>().to_json_one(&row).await.unwrap();

    let join = &json["tags"][0]["_joinData"];
    assert!(join.get("note").is_none(), "{join}");
    assert_eq!(join["seq"], 7);
    assert_eq!(join["order_id"], o.id);
}

#[tokio::test]
async fn join_data_is_the_join_row_only_when_read_through_the_many_to_many() {
    let db = db().await;
    let ctx = ctx(&db);
    let c = insert_customer(&db, "顧客", true).await;
    let o = insert_order(&db, c.id, "注文").await;
    let t = insert_tag(&db, "t", true).await;
    let l = link(&db, o.id, t.id, 4, Some("型付き")).await;

    let row = read_order(&ctx, o.id, OrdersDome::TAGS).await;
    let tags = row.related(OrdersDome::TAGS).unwrap();
    let join = tags[0].join_data(OrdersDome::TAGS).unwrap();
    assert_eq!(join, &l);

    let plain = ctx
        .repo::<Tags>()
        .find()
        .filter(master_tags::Column::Id.eq(t.id))
        .contain_default()
        .all()
        .await
        .unwrap();
    assert!(plain[0].join_data(OrdersDome::TAGS).is_none());
}

// ---- Loaded ----

#[tokio::test]
async fn loaded_gives_back_the_model_and_debug_lists_the_associations_by_name() {
    let db = db().await;
    let ctx = ctx(&db);
    let o = full_order(&db, "ld").await;

    let row = ctx
        .repo::<Orders>()
        .find()
        .filter(orders::Column::Id.eq(o.id))
        .contain(OrdersDome::TAGS)
        .contain(OrdersDome::CUSTOMER)
        .contain(OrdersDome::ITEMS)
        .all()
        .await
        .unwrap()
        .remove(0);

    let debug = format!("{row:?}");
    assert!(
        debug.contains(r#"related: ["customer", "items", "tags"]"#),
        "{debug}"
    );
    assert_eq!(row.into_model(), o);
}

//! Associations and columns chosen by name: `contain_path`, and the names that it and `order_by_path`
//! refuse. What `order_by_path` orders by is in `order_by_related`.

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, HasOneOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig, VirtualField, VirtualFuture};
use cakedome::policy::{Action, ColumnAccess};
use cakedome::repo::RepoError;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, IdenStatic,
    Iterable, Order, Set,
};

use crate::common::{Conventions, PlainDome, registry};
use crate::entities::{
    customer_billings, customers, master_tags, order_items, orders, setting_order_tags,
};
use crate::support::{
    Log, context, db, fail_a_statement, insert_billing, insert_customer, insert_link, insert_order,
    insert_tag, is_usage_error, item_row, record_sql, user,
};

type Billings = PlainDome<customer_billings::Entity>;
type Links = PlainDome<setting_order_tags::Entity>;

/// Tags with the code "hidden" are outside `row_access`.
struct Tags;

#[async_trait]
impl Dome for Tags {
    type Entity = master_tags::Entity;

    crate::common::can_by_user!();

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all().add(master_tags::Column::Code.ne("hidden")))
    }
}

/// The names of the columns that `column_access` hides.
type Hidden = &'static [&'static str];

fn access<E: EntityTrait>(hidden: Hidden) -> ColumnAccess<E> {
    E::Column::iter()
        .filter(|column| hidden.contains(&column.as_str()))
        .fold(ColumnAccess::all(), |access, column| access.hide(column))
}

/// `account_no` is `hidden` for everyone, and `caption` is a virtual field.
struct Customers(Hidden);

impl Customers {
    const BILLING: HasOneOf<Self, Billings> =
        HasOneOf::new("billing", customer_billings::Column::CustomerId);
    const CAPTION: VirtualField<customers::Entity, String> = VirtualField::new("caption");
}

fn caption<'a>(_ctx: &'a Context, row: &'a customers::Model) -> VirtualFuture<'a, String> {
    Box::pin(async move { Ok(row.name.clone()) })
}

#[async_trait]
impl Dome for Customers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.conventions()
            .hidden(customers::Column::AccountNo)
            .virtual_field(Self::CAPTION, |f| f.value(caption))
            .association(Self::BILLING)
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<customers::Entity>, RepoError> {
        Ok(access(self.0))
    }
}

struct Items(Hidden);

impl Items {
    const ORDER: BelongsToOf<Self, Orders> =
        BelongsToOf::new("order", order_items::Column::OrderId);
    const TAG: BelongsToOf<Self, Tags> = BelongsToOf::new("tag", order_items::Column::TagId);
}

#[async_trait]
impl Dome for Items {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, order_items::Entity>) -> DomeConfig<'_, order_items::Entity> {
        e.conventions()
            .association(Self::ORDER)
            .association(Self::TAG)
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<order_items::Entity>, RepoError> {
        Ok(access(self.0))
    }
}

/// Logs the calls of `row_access`.
struct Orders {
    defaults: &'static [&'static str],
    hidden: Hidden,
    log: Log,
}

impl Orders {
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, Links, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

#[async_trait]
impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::CUSTOMER)
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        self.defaults.to_vec()
    }

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        self.log.push("row_access");
        Ok(Condition::all())
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<orders::Entity>, RepoError> {
        Ok(access(self.hidden))
    }
}

const ALL: &[&str] = &["*"];

/// Everything but the tags.
const NO_TAGS: &[&str] = &[
    "entity.orders.*",
    "entity.customers.*",
    "entity.customer_billings.*",
    "entity.order_items.*",
    "entity.setting_order_tags.*",
];

struct Setup {
    permissions: &'static [&'static str],
    defaults: &'static [&'static str],
    hidden: Hidden,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            permissions: ALL,
            defaults: &[],
            hidden: &[],
        }
    }
}

impl Setup {
    fn context(self, db: &DatabaseConnection) -> (Context, Log) {
        let log = Log::default();
        let mut r = registry();
        r.add(Tags).conventions();
        r.add(Billings::new()).conventions();
        r.add(Links::new()).conventions();
        r.add(Customers(self.hidden));
        r.add(Items(self.hidden));
        r.add(Orders {
            defaults: self.defaults,
            hidden: self.hidden,
            log: log.clone(),
        });
        r.verify();
        (context(db, user(self.permissions), r), log)
    }
}

fn setup(db: &DatabaseConnection) -> Context {
    Setup::default().context(db).0
}

async fn insert_item(db: &DatabaseConnection, order: i64, name: &str, tag: Option<i64>) {
    let row = order_items::ActiveModel {
        tag_id: Set(tag),
        ..item_row(order, name, 1)
    };
    row.insert(db).await.unwrap();
}

/// The order "full" of the customer "Acme", who has the billing address "HQ". Its item "pen" has the
/// tag "red", which is also a tag of the order.
async fn insert_full(db: &DatabaseConnection) -> i64 {
    let customer = insert_customer(db, "Acme", true).await.id;
    insert_billing(db, customer, "HQ").await;
    let red = insert_tag(db, "red", true).await.id;
    let order = insert_order(db, customer, "full").await.id;
    insert_item(db, order, "pen", Some(red)).await;
    insert_link(db, order, red, 1).await;
    order
}

fn is_unknown<T>(result: &Result<T, RepoError>, path: &str) -> bool {
    matches!(result, Err(RepoError::UnknownPath(given)) if given == path)
}

// ---- contain_path ----

#[tokio::test]
async fn a_path_contains_each_of_its_associations() {
    let db = db().await;
    insert_full(&db).await;
    let ctx = setup(&db);

    let rows = ctx
        .repo::<Orders>()
        .find()
        .contain_path("customer.billing")
        .contain_path("items.tag")
        .contain_path("tags")
        .all()
        .await
        .unwrap();

    let customer = rows[0].related(Orders::CUSTOMER).unwrap().unwrap();
    assert_eq!(customer.name, "Acme");
    let billing = customer.related(Customers::BILLING).unwrap().unwrap();
    assert_eq!(billing.billing_name, "HQ");
    let items = rows[0].related(Orders::ITEMS).unwrap();
    assert_eq!(items[0].name, "pen");
    assert_eq!(items[0].related(Items::TAG).unwrap().unwrap().code, "red");
    assert_eq!(rows[0].related(Orders::TAGS).unwrap()[0].code, "red");

    let json = ctx.repo::<Orders>().to_json(&rows).await.unwrap();
    assert_eq!(json[0]["customer"]["billing"]["billing_name"], "HQ");
    assert_eq!(json[0]["items"][0]["tag"]["code"], "red");
    assert_eq!(json[0]["tags"][0]["code"], "red");
}

/// The name can come from a string made while the program runs.
#[tokio::test]
async fn a_path_need_not_be_a_literal() {
    let db = db().await;
    insert_full(&db).await;
    let ctx = setup(&db);
    let find = {
        let path = ["items", "tag"].join(".");
        ctx.repo::<Orders>().find().contain_path(&path)
    };

    let row = find.first().await.unwrap().unwrap();

    assert_eq!(row.related(Orders::ITEMS).unwrap().len(), 1);
}

#[tokio::test]
async fn paths_that_share_a_level_read_it_once() {
    let mut db = db().await;
    insert_full(&db).await;
    let sql = record_sql(&mut db);
    // The associations read: items, and the tags of the items.
    let cases: [(&'static [&'static str], &[&str]); 6] = [
        (&[], &["items.tag"]),
        (&[], &["items.tag", "items.tag"]),
        (&[], &["items", "items.tag"]),
        (&[], &["items.tag", "items"]),
        (&["items"], &["items.tag"]),
        (&["items.tag"], &["items"]),
    ];
    for (defaults, paths) in cases {
        let (ctx, _) = Setup {
            defaults,
            ..Setup::default()
        }
        .context(&db);
        // The defaults can be asked for before or after.
        for defaults_first in [true, false] {
            let mut find = ctx.repo::<Orders>().find();
            if defaults_first {
                find = find.contain_default();
            }
            for path in paths {
                find = find.contain_path(path);
            }
            if !defaults_first {
                find = find.contain_default();
            }
            sql.take();

            let rows = find.all().await.unwrap();

            let case = format!("{defaults:?} {paths:?} {defaults_first}");
            assert_eq!(sql.take().len(), 3, "{case}");
            let items = rows[0].related(Orders::ITEMS).unwrap();
            assert_eq!(items.len(), 1, "{case}");
            let tag = items[0].related(Items::TAG).unwrap().unwrap();
            assert_eq!(tag.code, "red", "{case}");
        }
    }
}

#[tokio::test]
async fn a_path_that_starts_with_a_contained_association_is_a_mistake() {
    let db = db().await;
    let ctx = setup(&db);
    let find = || ctx.repo::<Orders>().find();

    for path in ["items", "items.tag"] {
        let after = find().contain(Orders::ITEMS).contain_path(path).all().await;
        assert!(is_usage_error(&after), "{path}: {after:?}");
        let before = find().contain_path(path).contain(Orders::ITEMS).all().await;
        assert!(is_usage_error(&before), "{path}: {before:?}");
    }
    let other = find().contain(Orders::ITEMS).contain_path("customer");
    other.all().await.unwrap();
}

#[tokio::test]
async fn a_path_reads_only_the_targets_that_the_viewer_sees() {
    let db = db().await;
    let customer = insert_customer(&db, "gone", false).await.id;
    let order = insert_order(&db, customer, "x").await.id;
    let hidden = insert_tag(&db, "hidden", true).await.id;
    insert_item(&db, order, "pen", Some(hidden)).await;
    let deleted = order_items::ActiveModel {
        is_active: Set(false),
        ..item_row(order, "gone", 2)
    };
    deleted.insert(&*db).await.unwrap();
    let ctx = setup(&db);

    let find = ctx.repo::<Orders>().find().contain_path("customer");
    let rows = find.contain_path("items.tag").all().await.unwrap();

    assert!(rows[0].related(Orders::CUSTOMER).unwrap().is_none());
    let items = rows[0].related(Orders::ITEMS).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "pen");
    assert!(items[0].related(Items::TAG).unwrap().is_none());
}

#[tokio::test]
async fn a_path_is_read_by_first_and_by_each_page() {
    let db = db().await;
    let order = insert_full(&db).await;
    let ctx = setup(&db);
    let find = || ctx.repo::<Orders>().find().contain_path("items.tag");

    let first = find().first().await.unwrap().unwrap();
    assert_eq!(first.related(Orders::ITEMS).unwrap().len(), 1);

    let mut chunks = find().chunk_by_id(1).unwrap();
    let page = chunks.next_page().await.unwrap().unwrap();
    assert_eq!(page[0].id, order);
    assert_eq!(page[0].related(Orders::ITEMS).unwrap().len(), 1);
}

// ---- names that are refused ----

/// Not a path of associations, whatever the permissions.
const NO_ASSOCIATIONS: [&str; 10] = [
    "",
    ".",
    "nope",
    "title",
    ".items",
    "items.",
    "items..tag",
    "items.nope",
    "items.tag.code",
    "Items",
];

#[tokio::test]
async fn a_name_that_does_not_exist_is_refused_without_a_row() {
    let db = db().await;
    let ctx = setup(&db);

    for path in NO_ASSOCIATIONS {
        let read = ctx.repo::<Orders>().find().contain_path(path).all().await;
        assert!(is_unknown(&read, path), "{path}: {read:?}");
        let error = read.unwrap_err().to_string();
        assert_eq!(error, format!("unknown path: {path}"));
    }
}

/// Associations that refer to each other make names of any length, and the stack holds only so many
/// levels. Those of `default_contain` are written by the developer and have no limit.
#[tokio::test]
async fn a_path_has_at_most_ten_associations() {
    const ELEVEN: &str = "items.order.items.order.items.order.items.order.items.order.items";
    let db = db().await;
    insert_full(&db).await;
    let (ctx, _) = Setup {
        defaults: &[ELEVEN],
        ..Setup::default()
    }
    .context(&db);
    let find = || ctx.repo::<Orders>().find();

    let ten = ELEVEN.strip_suffix(".items").unwrap();
    let rows = find().contain_path(ten).all().await.unwrap();
    let json = ctx.repo::<Orders>().to_json(&rows).await.unwrap();
    let mut order = &json[0];
    for _ in 0..5 {
        order = &order["items"][0]["order"];
        assert_eq!(order["title"], "full");
    }
    assert!(order.get("items").is_none());

    let endless = ["items.order"; 50_000].join(".");
    for path in [ELEVEN, &endless] {
        let read = find().contain_path(path).all().await;
        assert!(is_unknown(&read, path), "{} bytes", path.len());
    }

    find().contain_default().all().await.unwrap();
}

/// Unlike `contain`, which gives `Forbidden`: a viewer who chooses the name would learn that it exists.
#[tokio::test]
async fn an_association_the_viewer_cannot_use_is_refused_as_if_it_did_not_exist() {
    let db = db().await;
    let no_tags = || Setup {
        permissions: NO_TAGS,
        ..Setup::default()
    };
    let hidden_key = || Setup {
        hidden: &["tag_id"],
        ..Setup::default()
    };
    let cases = [
        (no_tags(), "items.tag"),
        (no_tags(), "tags"),
        (hidden_key(), "items.tag"),
    ];
    for (setup, path) in cases {
        let (ctx, _) = setup.context(&db);
        let read = ctx.repo::<Orders>().find().contain_path(path).all().await;
        assert!(is_unknown(&read, path), "{path}: {read:?}");
        let usable = ctx.repo::<Orders>().find().contain_path("items");
        usable.all().await.unwrap();
    }
}

/// `contain_default` leaves out what the viewer cannot use, and a path beside it does not change that.
#[tokio::test]
async fn only_a_path_that_was_asked_for_is_refused() {
    let db = db().await;
    insert_full(&db).await;
    let (ctx, _) = Setup {
        permissions: NO_TAGS,
        defaults: &["items.tag", "tags"],
        ..Setup::default()
    }
    .context(&db);
    let find = || ctx.repo::<Orders>().find().contain_default();

    let rows = find().contain_path("items").all().await.unwrap();
    let items = rows[0].related(Orders::ITEMS).unwrap();
    assert!(items[0].related(Items::TAG).is_err());
    assert!(rows[0].related(Orders::TAGS).is_err());

    let read = find().contain_path("items.tag").all().await;
    assert!(is_unknown(&read, "items.tag"), "{read:?}");
}

/// A viewer who may not read the table learns nothing about its names, and no row is looked for.
#[tokio::test]
async fn a_name_is_refused_after_the_permission_to_read_and_before_the_rows() {
    let db = db().await;
    let (ctx, log) = Setup::default().context(&db);
    let (stranger, _) = Setup {
        permissions: &["entity.order_items.*"],
        ..Setup::default()
    }
    .context(&db);

    for path in ["items", "nope"] {
        let find = stranger.repo::<Orders>().find().contain_path(path);
        let read = find.all().await;
        assert!(
            matches!(read, Err(RepoError::Forbidden)),
            "{path}: {read:?}"
        );
    }

    let read = ctx.repo::<Orders>().find().contain_path("nope").all().await;
    assert!(is_unknown(&read, "nope"), "{read:?}");
    assert!(log.take().is_empty(), "row_access is not asked");

    let tx = ctx.begin().await.unwrap();
    fail_a_statement(&tx).await;
    let read = tx.repo::<Orders>().find().contain_path("nope").all().await;
    assert!(matches!(read, Err(RepoError::Db(_))), "{read:?}");
    tx.rollback().await.unwrap();
}

/// The mistake of containing an association twice is not to tell a viewer who chose the name that there
/// is such an association.
#[tokio::test]
async fn a_contained_name_is_a_mistake_only_after_the_permission_to_read() {
    let db = db().await;
    let (stranger, _) = Setup {
        permissions: &["entity.order_items.*", "entity.setting_*"],
        ..Setup::default()
    }
    .context(&db);
    let (no_tags, _) = Setup {
        permissions: NO_TAGS,
        ..Setup::default()
    }
    .context(&db);

    for path in ["items", "items.nope", "tags", "nope"] {
        let find = stranger.repo::<Orders>().find().contain(Orders::ITEMS);
        let read = find.contain_path(path).all().await;
        assert!(
            matches!(read, Err(RepoError::Forbidden)),
            "without the orders, {path}: {read:?}"
        );
        let find = no_tags.repo::<Orders>().find().contain(Orders::TAGS);
        let read = find.contain_path(path).all().await;
        assert!(
            matches!(read, Err(RepoError::Forbidden)),
            "without the tags, {path}: {read:?}"
        );
    }

    let (ctx, log) = Setup::default().context(&db);
    let find = ctx.repo::<Orders>().find().contain(Orders::ITEMS);
    let read = find.contain_path("items").all().await;
    assert!(is_usage_error(&read), "{read:?}");
    assert!(log.take().is_empty(), "row_access is not asked");
}

/// As with `contain`, what is read along with the rows does not matter to those that read none of it.
#[tokio::test]
async fn count_and_subquery_do_not_look_at_the_paths_to_contain() {
    let db = db().await;
    insert_full(&db).await;
    let ctx = setup(&db);
    let find = || ctx.repo::<Orders>().find().contain_path("nope");

    assert_eq!(find().count().await.unwrap(), 1);
    find().subquery(orders::Column::Id).await.unwrap();
    find().into_select().await.unwrap();
}

/// Not a path to a column, whatever the permissions.
const NO_COLUMNS: [&str; 19] = [
    "",
    ".",
    "nope",
    "Title",
    ".title",
    "title.",
    "title.name",
    "customer",
    "customer.",
    "customer..name",
    ".customer.name",
    "customer.nope",
    "customer.title",
    "customer.billing",
    "customer.billing.nope",
    "nope.name",
    // Hidden from everyone.
    "customer.account_no",
    // A virtual field has no column.
    "customer.caption",
    "orders.title",
];

/// A row has several targets of these, so none of them is the one to order by.
const SEVERAL_TARGETS: [&str; 3] = ["items.name", "items.order.title", "tags.code"];

#[tokio::test]
async fn a_column_that_does_not_exist_is_refused_without_a_row() {
    let db = db().await;
    let ctx = setup(&db);
    let find = || ctx.repo::<Orders>().find();

    for path in NO_COLUMNS.into_iter().chain(SEVERAL_TARGETS) {
        let ordered = || find().order_by_path(path, Order::Asc);
        let read = ordered().all().await;
        assert!(is_unknown(&read, path), "{path}: {read:?}");
        // Unlike a path to contain, the order is looked at by those that do not use it.
        let read = ordered().count().await;
        assert!(is_unknown(&read, path), "{path}: {read:?}");
        let read = ordered().subquery(orders::Column::Id).await;
        assert!(is_unknown(&read, path), "{path}: {read:?}");
        let read = ordered().into_select().await;
        assert!(is_unknown(&read, path), "{path}");
    }
}

/// An order tells the values of a column: with that of a hidden one, rows can be sorted by it.
#[tokio::test]
async fn a_column_the_viewer_cannot_see_is_refused_as_if_it_did_not_exist() {
    const NO_CUSTOMERS: &[&str] = &["entity.orders.*", "entity.customer_billings.*"];
    const NO_BILLINGS: &[&str] = &["entity.orders.*", "entity.customers.*"];
    let db = db().await;
    let cases: [(&'static [&'static str], Hidden, &str); 7] = [
        (ALL, &["title"], "title"),
        (ALL, &["customer_id"], "customer_id"),
        // The foreign key would be told by the customer.
        (ALL, &["customer_id"], "customer.name"),
        (ALL, &["email"], "customer.email"),
        (NO_CUSTOMERS, &[], "customer.name"),
        (NO_CUSTOMERS, &[], "customer.billing.billing_name"),
        (NO_BILLINGS, &[], "customer.billing.billing_name"),
    ];
    for (permissions, hidden, path) in cases {
        let (ctx, _) = Setup {
            permissions,
            hidden,
            ..Setup::default()
        }
        .context(&db);
        let find = || ctx.repo::<Orders>().find();
        let read = find().order_by_path(path, Order::Asc).all().await;
        assert!(is_unknown(&read, path), "{path}: {read:?}");
        let visible = find().order_by_path("created", Order::Asc);
        visible.all().await.unwrap();

        let ctx = setup(&db);
        let find = ctx.repo::<Orders>().find();
        find.order_by_path(path, Order::Asc).all().await.unwrap();
    }
}

#[tokio::test]
async fn a_column_is_refused_after_the_permission_to_read_and_before_the_rows() {
    let db = db().await;
    let (ctx, log) = Setup::default().context(&db);
    let (stranger, _) = Setup {
        permissions: &["entity.customers.*"],
        ..Setup::default()
    }
    .context(&db);

    for path in ["title", "customer.name", "nope"] {
        let find = stranger.repo::<Orders>().find();
        let read = find.order_by_path(path, Order::Asc).all().await;
        assert!(
            matches!(read, Err(RepoError::Forbidden)),
            "{path}: {read:?}"
        );
    }
    let find = ctx.repo::<Orders>().find();
    let read = find.order_by_path("nope", Order::Asc).all().await;
    assert!(is_unknown(&read, "nope"), "{read:?}");
    assert!(log.take().is_empty(), "row_access is not asked");
}

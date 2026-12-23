//! Filtering parents by their associations: `has`, `has_where` and `doesnt_have`.

use crate::common::Conventions;
use crate::common::User;
use std::any::Any;

use cakedome::association::{
    Association, AssociationType, BelongsToOf, Cardinality, Declaration, HasManyOf, HasOneOf,
    LoadQuery, Loadable, ManyToManyOf, RelationInfo,
};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::policy::Action;
use cakedome::registry::{EntityMeta, Registry};
use cakedome::repo::{FindOptions, FindQuery, RepoError};
use cakedome::{Context, Repo};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, Set};

use crate::common::registry;
use crate::entities::{
    customer_notes, customers, master_tags, order_items, orders, setting_order_tags,
};
use crate::support::{Log, context, db, insert_customer, insert_tag, past, user};

const ALL: &[&str] = &[
    "entity.customers.*",
    "entity.customer_notes.*",
    "entity.orders.*",
    "entity.order_items.*",
    "entity.setting_order_tags.*",
    "entity.master_tags.*",
];

/// Items named "secret" are hidden by `row_access`; `before_find` drops those named "bf_hidden" and
/// logs `primary`.
struct ItemsDome {
    log: Log,
}

impl ItemsDome {
    const TAG: BelongsToOf<Self, TagsDome> = BelongsToOf::new("tag", order_items::Column::TagId);
}

#[async_trait]
impl Dome for ItemsDome {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, order_items::Entity>) -> DomeConfig<'_, order_items::Entity> {
        e.conventions().association(Self::TAG)
    }

    async fn before_find(
        &self,
        _ctx: &Context,
        query: &mut FindQuery<order_items::Entity>,
        _options: &FindOptions,
        primary: bool,
    ) -> Result<(), RepoError> {
        self.log.push(format!("items:{primary}"));
        query.filter(order_items::Column::Name.ne("bf_hidden"));
        Ok(())
    }

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all().add(order_items::Column::Name.ne("secret")))
    }
}

/// Tags with code "hidden" are hidden by `row_access`.
struct TagsDome;

#[async_trait]
impl Dome for TagsDome {
    type Entity = master_tags::Entity;

    crate::common::can_by_user!();

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all().add(master_tags::Column::Code.ne("hidden")))
    }
}

/// Links with seq 9 are hidden by `row_access`; `before_find` logs `primary`.
struct LinksDome {
    log: Log,
}

#[async_trait]
impl Dome for LinksDome {
    type Entity = setting_order_tags::Entity;

    crate::common::can_by_user!();

    async fn before_find(
        &self,
        _ctx: &Context,
        _query: &mut FindQuery<setting_order_tags::Entity>,
        _options: &FindOptions,
        primary: bool,
    ) -> Result<(), RepoError> {
        self.log.push(format!("links:{primary}"));
        Ok(())
    }

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all().add(setting_order_tags::Column::Seq.ne(9)))
    }
}

/// Notes with body "secret" are hidden by `row_access`.
struct NotesDome;

#[async_trait]
impl Dome for NotesDome {
    type Entity = customer_notes::Entity;

    crate::common::can_by_user!();

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all().add(customer_notes::Column::Body.ne("secret")))
    }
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

/// Customers whose notes hold the account number, a nullable column that is no key.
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

fn not_done() -> Condition {
    Condition::all().add(order_items::Column::Name.ne("done"))
}

struct OrdersDome;

impl OrdersDome {
    const ITEMS: HasManyOf<Self, ItemsDome> = HasManyOf::new("items", order_items::Column::OrderId);
    // The same target as ITEMS under another name: items not named "done".
    const PENDING: HasManyOf<Self, ItemsDome> =
        HasManyOf::new("pending", order_items::Column::OrderId).filter(not_done);
    const FIRST_ITEM: HasOneOf<Self, ItemsDome> =
        HasOneOf::new("first_item", order_items::Column::OrderId);
    const CUSTOMER: BelongsToOf<Self, CustomersDome> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    const TAGS: ManyToManyOf<Self, LinksDome, TagsDome> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );

    // Not registered.
    const UNREGISTERED: HasManyOf<Self, ItemsDome> =
        HasManyOf::new("unregistered", order_items::Column::OrderId);
    // Registered as hasMany, declared here as hasOne.
    const PENDING_AS_ONE: HasOneOf<Self, ItemsDome> =
        HasOneOf::new("pending", order_items::Column::OrderId);
    // Same name and type as PENDING, without its filter.
    const PENDING_BARE: HasManyOf<Self, ItemsDome> =
        HasManyOf::new("pending", order_items::Column::OrderId);
}

impl Dome for OrdersDome {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::ITEMS)
            .association(Self::PENDING)
            .association(Self::FIRST_ITEM)
            .association(Self::CUSTOMER)
            .association(Self::TAGS)
            .association(CustomItems(Self::ITEMS))
    }
}

/// An association kind of the application's own: it delegates to a hasMany.
#[derive(Clone, Copy, Debug)]
struct CustomItems(HasManyOf<OrdersDome, ItemsDome>);

#[async_trait]
impl Association for CustomItems {
    fn name(&self) -> &'static str {
        "custom_items"
    }

    fn target(&self) -> &'static str {
        self.0.target()
    }

    fn info(&self) -> RelationInfo {
        self.0.info()
    }

    fn cardinality(&self) -> Cardinality {
        self.0.cardinality()
    }

    fn verify(&self, _owner: &EntityMeta, _registry: &Registry) {}

    async fn usable(&self, ctx: &Context) -> Result<bool, RepoError> {
        self.0.usable(ctx).await
    }

    fn association_type(&self) -> AssociationType {
        self.0.association_type()
    }

    async fn matching_condition(
        &self,
        ctx: &Context,
        target: Condition,
    ) -> Result<Condition, RepoError> {
        self.0.matching_condition(ctx, target).await
    }

    fn typed_contain(&self) -> Box<dyn Any + Send + Sync> {
        Box::new(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Declaration<orders::Entity> for CustomItems {}

#[async_trait]
impl Loadable<OrdersDome> for CustomItems {
    type Output = ();
    type Target = ItemsDome;

    async fn load(
        self,
        _handle: &Repo<'_, OrdersDome>,
        _rows: &[orders::Model],
        _query: LoadQuery<ItemsDome>,
    ) -> Result<(), RepoError> {
        Ok(())
    }
}

struct Setup {
    ctx: Context,
    log: Log,
}

fn setup(db: &DatabaseConnection, patterns: &[&str]) -> Setup {
    setup_as(db, user(patterns))
}

fn setup_as(db: &DatabaseConnection, user: User) -> Setup {
    let log = Log::default();
    let mut r: Registry = registry();
    r.add(TagsDome).conventions();
    r.add(LinksDome { log: log.clone() }).conventions();
    r.add(ItemsDome { log: log.clone() });
    r.add(NotesDome).conventions();
    r.add(CustomersDome);
    r.add(OrdersDome);
    r.verify();
    Setup {
        ctx: context(db, user, r),
        log,
    }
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

async fn insert_item(
    db: &DatabaseConnection,
    order: i64,
    name: &str,
    active: bool,
    tag: Option<i64>,
) -> order_items::Model {
    order_items::ActiveModel {
        order_id: Set(order),
        name: Set(name.to_string()),
        tag_id: Set(tag),
        is_active: Set(active),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn insert_link(db: &DatabaseConnection, order: i64, tag: i64, seq: i32) {
    setting_order_tags::ActiveModel {
        order_id: Set(order),
        tag_id: Set(tag),
        seq: Set(seq),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
}

async fn insert_note(db: &DatabaseConnection, customer: Option<i64>, body: &str) {
    customer_notes::ActiveModel {
        customer_id: Set(customer),
        body: Set(body.to_string()),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
}

async fn insert_customer_with_account(
    db: &DatabaseConnection,
    name: &str,
    account_no: Option<i64>,
) -> customers::Model {
    customers::ActiveModel {
        name: Set(name.to_string()),
        account_no: Set(account_no),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

/// The orders of the permission table, all of one active customer:
/// - "two_visible": pending items "a" and "b", and a hidden "secret"
/// - "secret_only": only a hidden "secret"
/// - "deleted_only": only a soft-deleted "gone"
/// - "done_only": only "done", which PENDING leaves out
/// - "none": no items
async fn insert_table(db: &DatabaseConnection) {
    let c = insert_customer(db, "c", true).await;
    let two = insert_order(db, c.id, "two_visible").await;
    for name in ["a", "b", "secret"] {
        insert_item(db, two.id, name, true, None).await;
    }
    let secret = insert_order(db, c.id, "secret_only").await;
    insert_item(db, secret.id, "secret", true, None).await;
    let deleted = insert_order(db, c.id, "deleted_only").await;
    insert_item(db, deleted.id, "gone", false, None).await;
    let done = insert_order(db, c.id, "done_only").await;
    insert_item(db, done.id, "done", true, None).await;
    insert_order(db, c.id, "none").await;
}

fn titles(rows: &[orders::Model]) -> Vec<String> {
    let mut t: Vec<String> = rows.iter().map(|o| o.title.clone()).collect();
    t.sort();
    t
}

async fn orders_matching(
    repo: Repo<'_, OrdersDome>,
    f: impl FnOnce(cakedome::repo::Find<'_, OrdersDome>) -> cakedome::repo::Find<'_, OrdersDome>,
) -> Result<Vec<String>, RepoError> {
    Ok(titles(&f(repo.find()).all().await?))
}

#[tokio::test]
async fn has_and_doesnt_have_follow_the_permission_table() {
    let db = db().await;
    insert_table(&db).await;
    let s = setup(&db, ALL);

    let has = s
        .ctx
        .repo::<OrdersDome>()
        .find()
        .has(OrdersDome::PENDING)
        .all()
        .await
        .unwrap();
    let missing = orders_matching(s.ctx.repo(), |f| f.doesnt_have(OrdersDome::PENDING))
        .await
        .unwrap();

    assert_eq!(
        titles(&has),
        ["two_visible"],
        "one row despite two children"
    );
    assert_eq!(
        missing,
        ["deleted_only", "done_only", "none", "secret_only"]
    );
}

#[tokio::test]
async fn an_unusable_association_is_forbidden_even_without_parents() {
    let db = db().await;
    let without_items = ["entity.orders.*"];
    let s = setup(&db, &without_items);
    let repo = || s.ctx.repo::<OrdersDome>();

    let has = repo().find().has(OrdersDome::PENDING).all().await;
    let missing = repo().find().doesnt_have(OrdersDome::PENDING).all().await;
    let has_where = repo()
        .find()
        .has_where(OrdersDome::ITEMS, order_items::Column::Name.eq("a"))
        .count()
        .await;
    let plain = repo().find().all().await.unwrap();

    assert!(matches!(has, Err(RepoError::Forbidden)), "{has:?}");
    assert!(matches!(missing, Err(RepoError::Forbidden)), "{missing:?}");
    assert!(
        matches!(has_where, Err(RepoError::Forbidden)),
        "{has_where:?}"
    );
    assert!(plain.is_empty());
}

#[tokio::test]
async fn has_where_adds_to_the_registered_conditions() {
    let db = db().await;
    insert_table(&db).await;
    let s = setup(&db, ALL);
    let named = |n: &'static str| order_items::Column::Name.eq(n);

    let pending_done = orders_matching(s.ctx.repo(), |f| {
        f.has_where(OrdersDome::PENDING, named("done"))
    })
    .await
    .unwrap();
    let items_done = orders_matching(s.ctx.repo(), |f| {
        f.has_where(OrdersDome::ITEMS, named("done"))
    })
    .await
    .unwrap();
    let pending_a = orders_matching(s.ctx.repo(), |f| {
        f.has_where(OrdersDome::PENDING, named("a"))
    })
    .await
    .unwrap();
    let hidden = orders_matching(s.ctx.repo(), |f| {
        f.has_where(OrdersDome::ITEMS, named("secret"))
    })
    .await
    .unwrap();

    assert!(
        pending_done.is_empty(),
        "the filter of PENDING still applies"
    );
    assert_eq!(items_done, ["done_only"]);
    assert_eq!(pending_a, ["two_visible"]);
    assert!(hidden.is_empty(), "the target row_access still applies");
}

#[tokio::test]
async fn the_registered_declaration_is_looked_up_by_name_and_type() {
    let db = db().await;
    insert_table(&db).await;
    let s = setup(&db, ALL);
    let repo = || s.ctx.repo::<OrdersDome>();

    let unregistered = repo().find().has(OrdersDome::UNREGISTERED).all().await;
    let other_kind = repo()
        .find()
        .doesnt_have(OrdersDome::PENDING_AS_ONE)
        .count()
        .await;
    let bare = orders_matching(repo(), |f| f.has(OrdersDome::PENDING_BARE))
        .await
        .unwrap();

    assert!(
        matches!(unregistered, Err(RepoError::Db(_))),
        "{unregistered:?}"
    );
    assert!(
        matches!(other_kind, Err(RepoError::Db(_))),
        "{other_kind:?}"
    );
    assert_eq!(bare, ["two_visible"], "the registered filter applies");
}

/// Orders covering every kind:
/// - "full": items "a", "b"; an active customer; tag "t1"
/// - "gone_customer": a soft-deleted customer
/// - "hidden_tag": only a link to the hidden tag "hidden"
/// - "hidden_link": only a link with the hidden seq 9 to "t1"
/// - "secret_item": only a hidden item
async fn insert_kinds(db: &DatabaseConnection) {
    let alive = insert_customer(db, "alive", true).await;
    let gone = insert_customer(db, "gone", false).await;
    let t1 = insert_tag(db, "t1", true).await;
    let hidden = insert_tag(db, "hidden", true).await;
    let full = insert_order(db, alive.id, "full").await;
    insert_item(db, full.id, "a", true, None).await;
    insert_item(db, full.id, "b", true, None).await;
    insert_link(db, full.id, t1.id, 0).await;
    insert_order(db, gone.id, "gone_customer").await;
    let hidden_tag = insert_order(db, alive.id, "hidden_tag").await;
    insert_link(db, hidden_tag.id, hidden.id, 0).await;
    let hidden_link = insert_order(db, alive.id, "hidden_link").await;
    insert_link(db, hidden_link.id, t1.id, 9).await;
    let secret = insert_order(db, alive.id, "secret_item").await;
    insert_item(db, secret.id, "secret", true, None).await;
}

const KIND_ORDERS: [&str; 5] = [
    "full",
    "gone_customer",
    "hidden_link",
    "hidden_tag",
    "secret_item",
];

async fn split<A>(s: &Setup, association: A) -> (Vec<String>, Vec<String>)
where
    A: Loadable<OrdersDome> + Association + Copy,
{
    let has = orders_matching(s.ctx.repo(), |f| f.has(association))
        .await
        .unwrap();
    let missing = orders_matching(s.ctx.repo(), |f| f.doesnt_have(association))
        .await
        .unwrap();
    let mut both: Vec<String> = has.iter().chain(&missing).cloned().collect();
    both.sort();
    assert_eq!(
        both,
        KIND_ORDERS,
        "{}: no parent lost or repeated",
        association.name()
    );
    (has, missing)
}

#[tokio::test]
async fn every_kind_splits_the_parents_into_has_and_doesnt_have() {
    let db = db().await;
    insert_kinds(&db).await;
    let s = setup(&db, ALL);

    assert_eq!(split(&s, OrdersDome::ITEMS).await.0, ["full"]);
    assert_eq!(split(&s, OrdersDome::FIRST_ITEM).await.0, ["full"]);
    assert_eq!(split(&s, OrdersDome::CUSTOMER).await.1, ["gone_customer"]);
    assert_eq!(split(&s, OrdersDome::TAGS).await.0, ["full"]);
    assert_eq!(split(&s, CustomItems(OrdersDome::ITEMS)).await.0, ["full"]);
}

#[tokio::test]
async fn doesnt_have_keeps_parents_when_a_child_has_a_null_foreign_key() {
    let db = db().await;
    let with = insert_customer(&db, "with_note", true).await;
    insert_customer(&db, "without_note", true).await;
    insert_note(&db, Some(with.id), "n").await;
    insert_note(&db, None, "orphan").await;
    let s = setup(&db, ALL);
    let repo = || s.ctx.repo::<CustomersDome>();

    let has = repo().find().has(CustomersDome::NOTES).all().await.unwrap();
    let missing = repo()
        .find()
        .doesnt_have(CustomersDome::NOTES)
        .all()
        .await
        .unwrap();

    assert_eq!(names(&has), ["with_note"]);
    assert_eq!(names(&missing), ["without_note"]);
}

fn names(rows: &[customers::Model]) -> Vec<String> {
    let mut n: Vec<String> = rows.iter().map(|c| c.name.clone()).collect();
    n.sort();
    n
}

#[tokio::test]
async fn doesnt_have_keeps_parents_whose_own_column_is_null() {
    let db = db().await;
    let c = insert_customer(&db, "c", true).await;
    let order = insert_order(&db, c.id, "o").await;
    let tag = insert_tag(&db, "t1", true).await;
    insert_item(&db, order.id, "tagged", true, Some(tag.id)).await;
    insert_item(&db, order.id, "untagged", true, None).await;
    insert_customer_with_account(&db, "numbered", Some(42)).await;
    insert_customer_with_account(&db, "unnumbered", None).await;
    insert_note(&db, Some(42), "note").await;
    let s = setup(&db, ALL);

    let tagged = s
        .ctx
        .repo::<ItemsDome>()
        .find()
        .has(ItemsDome::TAG)
        .all()
        .await
        .unwrap();
    let untagged = s
        .ctx
        .repo::<ItemsDome>()
        .find()
        .doesnt_have(ItemsDome::TAG)
        .all()
        .await
        .unwrap();
    let mut r = registry();
    r.add(NotesDome).conventions();
    r.add(NumberedCustomers);
    r.verify();
    let numbered = context(&db, user(ALL), r);
    let with_account_note = numbered
        .repo::<NumberedCustomers>()
        .find()
        .has(NumberedCustomers::NOTES)
        .all()
        .await
        .unwrap();
    let without_account_note = numbered
        .repo::<NumberedCustomers>()
        .find()
        .doesnt_have(NumberedCustomers::NOTES)
        .all()
        .await
        .unwrap();

    let item_names = |rows: Vec<order_items::Model>| -> Vec<String> {
        rows.into_iter().map(|i| i.name).collect()
    };
    assert_eq!(item_names(tagged), ["tagged"]);
    assert_eq!(item_names(untagged), ["untagged"]);
    assert_eq!(names(&with_account_note), ["numbered"]);
    assert_eq!(names(&without_account_note), ["c", "unnumbered"]);
}

#[tokio::test]
async fn count_subquery_and_contain_apply_the_conditions() {
    let db = db().await;
    insert_table(&db).await;
    let s = setup(&db, ALL);
    let repo = || s.ctx.repo::<OrdersDome>();

    let has = repo()
        .find()
        .has(OrdersDome::PENDING)
        .count()
        .await
        .unwrap();
    let missing = repo()
        .find()
        .doesnt_have(OrdersDome::PENDING)
        .count()
        .await
        .unwrap();
    let sub = repo()
        .find()
        .has(OrdersDome::PENDING)
        .subquery(orders::Column::Id)
        .await
        .unwrap();
    let by_subquery = orders_matching(repo(), |f| f.filter(orders::Column::Id.in_subquery(sub)))
        .await
        .unwrap();
    let before_contain = repo()
        .find()
        .has(OrdersDome::PENDING)
        .contain(OrdersDome::ITEMS)
        .all()
        .await
        .unwrap();
    let after_contain = repo()
        .find()
        .contain(OrdersDome::ITEMS)
        .doesnt_have(OrdersDome::PENDING)
        .has_where(OrdersDome::ITEMS, order_items::Column::Name.eq("done"))
        .all()
        .await
        .unwrap();

    assert_eq!((has, missing), (1, 4));
    assert_eq!(by_subquery, ["two_visible"]);
    assert_eq!(before_contain.len(), 1);
    let items: Vec<&str> = before_contain[0]
        .related(OrdersDome::ITEMS)
        .unwrap()
        .iter()
        .map(|i| i.name.as_str())
        .collect();
    assert_eq!(items, ["a", "b"]);
    assert_eq!(after_contain.len(), 1);
    assert_eq!(after_contain[0].title, "done_only");
}

#[tokio::test]
async fn an_empty_table_gives_no_rows() {
    let db = db().await;
    let s = setup(&db, ALL);

    let has = orders_matching(s.ctx.repo(), |f| f.has(OrdersDome::TAGS))
        .await
        .unwrap();
    let missing = orders_matching(s.ctx.repo(), |f| f.doesnt_have(OrdersDome::TAGS))
        .await
        .unwrap();

    assert!(has.is_empty() && missing.is_empty());
}

#[tokio::test]
async fn the_system_reads_children_within_row_access_and_the_other_conditions() {
    let db = db().await;
    let c = insert_customer(&db, "c", true).await;
    let secret = insert_order(&db, c.id, "secret_only").await;
    insert_item(&db, secret.id, "secret", true, None).await;
    let deleted = insert_order(&db, c.id, "deleted_only").await;
    insert_item(&db, deleted.id, "gone", false, None).await;
    let hooked = insert_order(&db, c.id, "bf_only").await;
    insert_item(&db, hooked.id, "bf_hidden", true, None).await;
    let done = insert_order(&db, c.id, "done_only").await;
    insert_item(&db, done.id, "done", true, None).await;
    let s = setup_as(&db, User::system());
    let repo = || s.ctx.repo::<OrdersDome>();

    let has = orders_matching(repo(), |f| f.has(OrdersDome::PENDING))
        .await
        .unwrap();
    let missing = orders_matching(repo(), |f| f.doesnt_have(OrdersDome::PENDING))
        .await
        .unwrap();

    assert!(has.is_empty(), "{has:?}");
    assert_eq!(
        missing,
        ["bf_only", "deleted_only", "done_only", "secret_only"]
    );
}

#[tokio::test]
async fn the_system_gets_the_users_result_with_every_default_permission() {
    let db = db().await;
    let alive = insert_customer(&db, "alive", true).await;
    let gone = insert_customer(&db, "gone", false).await;
    let t1 = insert_tag(&db, "t1", true).await;
    let full = insert_order(&db, alive.id, "full").await;
    insert_item(&db, full.id, "a", true, None).await;
    insert_link(&db, full.id, t1.id, 0).await;
    let empty = insert_order(&db, gone.id, "empty").await;
    insert_item(&db, empty.id, "gone", false, None).await;
    let s = setup(&db, ALL);
    let sys = setup_as(&db, User::system());
    let user = || s.ctx.repo::<OrdersDome>();
    let system = || sys.ctx.repo::<OrdersDome>();

    async fn compare<A: Loadable<OrdersDome> + Association + Copy>(
        user: Repo<'_, OrdersDome>,
        system: Repo<'_, OrdersDome>,
        association: A,
        condition: Condition,
    ) {
        let name = association.name();
        for (u, s) in [
            (user.find().has(association), system.find().has(association)),
            (
                user.find().doesnt_have(association),
                system.find().doesnt_have(association),
            ),
            (
                user.find().has_where(association, condition.clone()),
                system.find().has_where(association, condition.clone()),
            ),
        ] {
            let u = titles(&u.all().await.unwrap());
            let s = titles(&s.all().await.unwrap());
            assert_eq!(u, s, "{name}");
        }
    }

    let item_a = Condition::all().add(order_items::Column::Name.eq("a"));
    compare(user(), system(), OrdersDome::ITEMS, item_a.clone()).await;
    compare(user(), system(), OrdersDome::FIRST_ITEM, item_a).await;
    compare(
        user(),
        system(),
        OrdersDome::CUSTOMER,
        Condition::all().add(customers::Column::Name.eq("alive")),
    )
    .await;
    sys.log.take();
    compare(
        user(),
        system(),
        OrdersDome::TAGS,
        Condition::all().add(master_tags::Column::Code.eq("t1")),
    )
    .await;

    let log = sys.log.take();
    assert!(!log.is_empty());
    assert!(
        log.iter().all(|l| l == "links:false"),
        "the join table is read as an association target: {log:?}"
    );
    system().find().has(OrdersDome::ITEMS).all().await.unwrap();
    assert_eq!(sys.log.take(), ["items:false"]);
}

#[tokio::test]
async fn an_association_kind_of_the_app_matches_for_the_system_too() {
    let db = db().await;
    insert_table(&db).await;
    let s = setup(&db, ALL);
    let sys = setup_as(&db, User::system());

    let user = orders_matching(s.ctx.repo(), |f| f.has(CustomItems(OrdersDome::ITEMS)))
        .await
        .unwrap();
    let system = orders_matching(sys.ctx.repo(), |f| f.has(CustomItems(OrdersDome::ITEMS)))
        .await
        .unwrap();
    let missing = orders_matching(sys.ctx.repo(), |f| {
        f.doesnt_have(CustomItems(OrdersDome::ITEMS))
    })
    .await
    .unwrap();

    assert_eq!(user, ["done_only", "two_visible"]);
    assert_eq!(system, user);
    assert_eq!(missing, ["deleted_only", "none", "secret_only"]);
}

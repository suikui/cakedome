//! `patch` and `save_patch` of one row on an Entity with associations: association keys are
//! refused, the foreign key is checked, and conflicts report the current row.

use std::sync::{Arc, Mutex};

use cakedome::Context;
use cakedome::association::{
    BelongsToOf, FinderFuture, HasManyOf, HasOneOf, LoadQuery, ManyToManyOf,
};
use cakedome::defaults::DynamicDefault;
use cakedome::key::Key;
use cakedome::marshal::{FieldErrors, MarshalOptions, WriteMode};
use cakedome::patch::{PatchError, Patching};
use cakedome::policy::{Action, ColumnAccess, EntityPolicy, TablePolicy};
use cakedome::registry::{Registry, RepoConfig};
use cakedome::repo::{DefaultRepo, GuardedRepo, Repo, RepoError};
use cakedome::validate::ValidationInput;
use chrono::{DateTime, SecondsFormat, Utc};
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, EntityTrait,
    PaginatorTrait,
};
use serde_json::{Value, json};

use crate::common::registry;
use crate::entities::{
    customer_billings, customers, master_tags, order_items, orders, setting_order_tags,
};
use crate::support::{context, db, identity, insert_customer, insert_tag, past};

type Tags = DefaultRepo<master_tags::Entity>;
type OrderTags = DefaultRepo<setting_order_tags::Entity>;

fn is_ng(value: &sea_orm::ActiveValue<String>) -> bool {
    matches!(value, Set(v) if v == "ng")
}

struct ItemsRepo;

impl ItemsRepo {
    const TAG: BelongsToOf<Self, Tags> = BelongsToOf::new("tag", order_items::Column::TagId);
    // Same column as `TAG` but without `save`.
    const PLAIN_TAG: BelongsToOf<Self, Tags> =
        BelongsToOf::new("plain_tag", order_items::Column::TagId);
}

impl Repo for ItemsRepo {
    type Entity = order_items::Entity;

    fn initialize(e: RepoConfig<'_, order_items::Entity>) -> RepoConfig<'_, order_items::Entity> {
        e.association(Self::TAG).association(Self::PLAIN_TAG)
    }

    fn validate(&self, input: &ValidationInput<'_, order_items::Entity>, errors: &mut FieldErrors) {
        if is_ng(&input.after.name) {
            errors.add("name", "ng", "ng");
        }
    }
}

impl TablePolicy for ItemsRepo {}
impl EntityPolicy for ItemsRepo {}

type Calls = Arc<Mutex<Vec<(&'static str, WriteMode, Option<&'static str>)>>>;

struct BillingsRepo {
    calls: Calls,
}

#[async_trait]
impl Repo for BillingsRepo {
    type Entity = customer_billings::Entity;

    async fn before_marshal(
        &self,
        _ctx: &Context,
        _data: &mut serde_json::Map<String, Value>,
        options: &MarshalOptions,
    ) -> Result<(), RepoError> {
        self.calls
            .lock()
            .unwrap()
            .push(("before", options.mode(), options.association()));
        Ok(())
    }

    async fn after_marshal(
        &self,
        _ctx: &Context,
        _am: &mut customer_billings::ActiveModel,
        _data: &serde_json::Map<String, Value>,
        _errors: &mut FieldErrors,
        options: &MarshalOptions,
    ) -> Result<(), RepoError> {
        self.calls
            .lock()
            .unwrap()
            .push(("after", options.mode(), options.association()));
        Ok(())
    }

    fn validate(
        &self,
        input: &ValidationInput<'_, customer_billings::Entity>,
        errors: &mut FieldErrors,
    ) {
        if is_ng(&input.after.billing_name) {
            errors.add("billing_name", "ng", "ng");
        }
    }
}

impl TablePolicy for BillingsRepo {}
impl EntityPolicy for BillingsRepo {}

struct CustomersRepo;

impl CustomersRepo {
    const ORDERS: HasManyOf<Self, OrdersRepo> =
        HasManyOf::new("orders", orders::Column::CustomerId);
    const BILLING: HasOneOf<Self, BillingsRepo> =
        HasOneOf::new("billing", customer_billings::Column::CustomerId);
}

impl Repo for CustomersRepo {
    type Entity = customers::Entity;

    fn initialize(e: RepoConfig<'_, customers::Entity>) -> RepoConfig<'_, customers::Entity> {
        e.association(Self::ORDERS).association(Self::BILLING)
    }

    fn validate(&self, input: &ValidationInput<'_, customers::Entity>, errors: &mut FieldErrors) {
        if is_ng(&input.after.name) {
            errors.add("name", "ng", "ng");
        }
    }
}

impl TablePolicy for CustomersRepo {}
impl EntityPolicy for CustomersRepo {}

fn not_blocked<'a>(
    _ctx: &'a Context,
    query: LoadQuery<CustomersRepo>,
) -> FinderFuture<'a, CustomersRepo> {
    Box::pin(async move { Ok(query.filter(customers::Column::Name.ne("blocked"))) })
}

struct OrdersRepo;

impl OrdersRepo {
    const CUSTOMER: BelongsToOf<Self, CustomersRepo> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    const ITEMS: HasManyOf<Self, ItemsRepo> = HasManyOf::new("items", order_items::Column::OrderId);
    const FINDER_CUSTOMER: BelongsToOf<Self, CustomersRepo> =
        BelongsToOf::new("finder_customer", orders::Column::CustomerId).finder(not_blocked);
    const TAGS: ManyToManyOf<Self, OrderTags, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

impl Repo for OrdersRepo {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.association(Self::CUSTOMER)
            .association(Self::ITEMS)
            .association(Self::FINDER_CUSTOMER)
            .association(Self::TAGS)
    }
}

impl TablePolicy for OrdersRepo {}
impl EntityPolicy for OrdersRepo {}

const ALL: &[&str] = &[
    "entity.customers.*",
    "entity.customer_billings.*",
    "entity.orders.*",
    "entity.order_items.*",
    "entity.setting_order_tags.*",
    "entity.master_tags.*",
];

struct Untitled;

#[async_trait]
impl DynamicDefault for Untitled {
    async fn value(&self, _ctx: &Context) -> Result<Value, RepoError> {
        Ok(json!("無題"))
    }
}

fn context_for(db: &DatabaseConnection, patterns: &[&str]) -> (Context, Calls) {
    let calls = Calls::default();
    let mut r: Registry = registry();
    r.add(Tags::new());
    r.add(OrderTags::new());
    r.add(ItemsRepo);
    r.add(BillingsRepo {
        calls: calls.clone(),
    });
    r.add(CustomersRepo);
    r.add(OrdersRepo)
        .default_from(orders::Column::Title, Untitled);
    r.verify();
    (context(db, identity(patterns), r), calls)
}

fn all_context(db: &DatabaseConnection) -> Context {
    context_for(db, ALL).0
}

fn ts(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Micros, true)
}

fn edit(modified: DateTime<Utc>, data: Value) -> Value {
    json!({"data": data, "modified": ts(modified)})
}

async fn run<R: GuardedRepo>(
    ctx: &Context,
    id: Option<Key<R>>,
    body: &Value,
) -> Result<<R::Entity as EntityTrait>::Model, PatchError> {
    let repo = ctx.repo::<R>();
    let patch = repo.patch(id, body).await?;
    repo.save_patch(patch).await
}

fn invalid<T>(res: Result<T, PatchError>) -> Vec<(String, &'static str)> {
    match res {
        Err(PatchError::Invalid(errors)) => {
            let mut out: Vec<(String, &'static str)> = errors
                .0
                .iter()
                .flat_map(|(k, v)| v.iter().map(move |e| (k.clone(), e.code)))
                .collect();
            out.sort();
            out
        }
        other => panic!("expected Invalid: {:?}", other.err()),
    }
}

fn pairs(list: &[(&str, &'static str)]) -> Vec<(String, &'static str)> {
    list.iter().map(|(k, c)| (k.to_string(), *c)).collect()
}

async fn insert_order(db: &DatabaseConnection, customer_id: i64, title: &str) -> orders::Model {
    orders::ActiveModel {
        customer_id: Set(customer_id),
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

async fn insert_billing(
    db: &DatabaseConnection,
    customer_id: i64,
    name: &str,
) -> customer_billings::Model {
    customer_billings::ActiveModel {
        customer_id: Set(customer_id),
        billing_name: Set(name.to_string()),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn raw_order(db: &DatabaseConnection, id: i64) -> orders::Model {
    orders::Entity::find_by_id(id)
        .one(db)
        .await
        .unwrap()
        .expect("order row")
}

async fn raw_customer(db: &DatabaseConnection, id: i64) -> customers::Model {
    customers::Entity::find_by_id(id)
        .one(db)
        .await
        .unwrap()
        .expect("customer row")
}

async fn count<E: EntityTrait>(db: &DatabaseConnection) -> u64
where
    E::Model: Sync,
{
    E::find().count(db).await.unwrap()
}

// ---- hasMany ----

// ---- belongsTo ----

// ---- hasOne ----

// ---- nested rows and `associated` ----

// ---- input and body errors ----

#[tokio::test]
async fn association_keys_are_unknown_fields_and_nothing_is_saved() {
    let db = db().await;
    let c = insert_customer(&db, "顧客", true).await;
    let o = insert_order(&db, c.id, "注文").await;
    let tag = insert_tag(&db, "t", true).await;
    let ctx = all_context(&db);

    let res = run::<OrdersRepo>(
        &ctx,
        Some(o.id),
        &edit(
            o.modified,
            json!({
                "title": "変更",
                "items": [{"name": "a"}],
                "tags": [tag.id],
                "customer": {"id": c.id, "name": "別名"},
            }),
        ),
    )
    .await;
    assert_eq!(
        invalid(res),
        pairs(&[
            ("customer", "unknown"),
            ("items", "unknown"),
            ("tags", "unknown")
        ])
    );
    let res = run::<CustomersRepo>(
        &ctx,
        Some(c.id),
        &edit(c.modified, json!({"billing": {"billing_name": "請求先"}})),
    )
    .await;
    assert_eq!(invalid(res), pairs(&[("billing", "unknown")]));

    assert_eq!(raw_order(&db, o.id).await, o);
    assert_eq!(raw_customer(&db, c.id).await, c);
    assert_eq!(count::<order_items::Entity>(&db).await, 0);
    assert_eq!(count::<setting_order_tags::Entity>(&db).await, 0);
    assert_eq!(count::<customer_billings::Entity>(&db).await, 0);
}

#[tokio::test]
async fn accept_warnings_must_be_an_array_of_strings() {
    let db = db().await;
    let c = insert_customer(&db, "顧客", true).await;
    let ctx = all_context(&db);
    let body = |accept: Value| json!({"data": {"customer_id": c.id, "title": "注文"}, "acceptWarnings": accept});

    let bad = run::<OrdersRepo>(&ctx, None, &body(json!("x"))).await;
    let bad_item = run::<OrdersRepo>(&ctx, None, &body(json!([1]))).await;
    let ok = run::<OrdersRepo>(&ctx, None, &body(json!(["a.b"]))).await;

    assert!(matches!(bad, Err(PatchError::BadRequest(_))), "{bad:?}");
    assert!(
        matches!(bad_item, Err(PatchError::BadRequest(_))),
        "{bad_item:?}"
    );
    ok.unwrap();
    assert_eq!(count::<orders::Entity>(&db).await, 1);
}

#[tokio::test]
async fn the_foreign_key_must_point_at_a_row_the_caller_can_choose() {
    let db = db().await;
    let fine = insert_customer(&db, "顧客", true).await;
    let blocked = insert_customer(&db, "blocked", true).await;
    let ctx = all_context(&db);
    let (no_view, _) = context_for(&db, &["entity.orders.*"]);
    let body = |customer_id: i64| json!({"data": {"title": "注文", "customer_id": customer_id}});

    let by_finder = run::<OrdersRepo>(&ctx, None, &body(blocked.id)).await;
    let without_view = run::<OrdersRepo>(&no_view, None, &body(fine.id)).await;
    let allowed = run::<OrdersRepo>(&ctx, None, &body(fine.id)).await;

    assert_eq!(invalid(by_finder), pairs(&[("customer_id", "invalid_ref")]));
    let mut without_view = invalid(without_view);
    without_view.dedup();
    assert_eq!(
        without_view,
        pairs(&[("customer_id", "invalid_ref")]),
        "each association on the column reports it"
    );
    allowed.unwrap();
    assert_eq!(count::<orders::Entity>(&db).await, 1);
}

#[tokio::test]
async fn patch_exposes_the_id_and_needs_a_registered_repo() {
    struct Stray;

    impl Repo for Stray {
        type Entity = crate::entities::logs::Entity;
    }

    impl TablePolicy for Stray {}
    impl EntityPolicy for Stray {}

    let db = db().await;
    let c = insert_customer(&db, "顧客", true).await;
    let o = insert_order(&db, c.id, "注文").await;
    let ctx = all_context(&db);
    let patch = ctx
        .repo::<OrdersRepo>()
        .patch(Some(o.id), &edit(o.modified, json!({"title": "変更"})))
        .await
        .unwrap();
    let elsewhere = context(&db, identity(ALL), registry());

    assert_eq!(patch.id(), Some(&o.id));
    let unregistered = elsewhere.repo::<OrdersRepo>().save_patch(patch).await;
    let stray = ctx
        .repo::<Stray>()
        .patch(None, &json!({"data": {"message": "x"}}))
        .await;

    assert!(
        matches!(
            unregistered,
            Err(PatchError::Repo(RepoError::NotRegistered(_)))
        ),
        "{unregistered:?}"
    );
    assert!(
        matches!(stray, Err(PatchError::Repo(RepoError::NotRegistered(_)))),
        "{:?}",
        stray.err()
    );
    assert_eq!(raw_order(&db, o.id).await.title, "注文");
}

#[test]
fn a_target_key_is_read_from_json_for_a_typed_association() {
    let mut r: Registry = registry();
    r.add(Tags::new());
    r.add(OrderTags::new());
    r.add(ItemsRepo);
    r.add(BillingsRepo {
        calls: Calls::default(),
    });
    r.add(CustomersRepo);
    r.add(OrdersRepo);
    r.verify();
    let relations = r.relations_of::<orders::Entity>().unwrap();
    let customer = relations.iter().find(|a| a.name() == "customer").unwrap();

    use cakedome::key::RowId;
    use cakedome::layer::target_id_from_json;
    assert_eq!(
        target_id_from_json::<OrdersRepo>(customer.as_ref(), &json!(5)),
        Some(RowId::Int(5))
    );
    assert_eq!(
        target_id_from_json::<OrdersRepo>(customer.as_ref(), &json!("x")),
        None
    );
}

// ---- optimistic lock conflicts ----

#[derive(Clone, Copy)]
enum Probe {
    Normal,
    HiddenOnView,
    ContainFails,
    UnreadableScope,
}

struct ProbeCustomers {
    probe: Probe,
}

impl ProbeCustomers {
    const BILLING: HasOneOf<Self, BillingsRepo> =
        HasOneOf::new("billing", customer_billings::Column::CustomerId);
}

impl Repo for ProbeCustomers {
    type Entity = customers::Entity;

    fn initialize(e: RepoConfig<'_, customers::Entity>) -> RepoConfig<'_, customers::Entity> {
        e.association(Self::BILLING).default_contain(["billing"])
    }
}

#[async_trait]
impl TablePolicy for ProbeCustomers {
    async fn scope(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match (self.probe, action) {
            (Probe::HiddenOnView, Action::View) => {
                Condition::all().add(customers::Column::Name.ne("hidden"))
            }
            _ => Condition::all(),
        })
    }

    async fn columns(&self, _ctx: &Context) -> Result<ColumnAccess<customers::Entity>, RepoError> {
        Ok(match self.probe {
            Probe::UnreadableScope => ColumnAccess::all().read_where(
                customers::Column::Email,
                Condition::all().add(Expr::cust("no_such_column = 1")),
            ),
            _ => ColumnAccess::all(),
        })
    }

    async fn can_contain(&self, _ctx: &Context, _name: &str) -> Result<bool, RepoError> {
        match self.probe {
            Probe::ContainFails => Err(RepoError::Forbidden),
            _ => Ok(true),
        }
    }
}

impl EntityPolicy for ProbeCustomers {}

async fn stale_save(
    db: &DatabaseConnection,
    probe: Probe,
    name: &str,
    drop_billings: bool,
) -> Result<customers::Model, PatchError> {
    let c = insert_customer(db, name, true).await;
    insert_billing(db, c.id, "請求先").await;
    let calls = Calls::default();
    let mut r: Registry = registry();
    r.add(BillingsRepo { calls });
    r.add(ProbeCustomers { probe });
    r.verify();
    let ctx = context(db, identity(ALL), r);
    let repo = ctx.repo::<ProbeCustomers>();
    let stale = past() - chrono::Duration::seconds(1);
    let patch = repo
        .patch(Some(c.id), &edit(stale, json!({"name": "変更"})))
        .await
        .unwrap();
    if drop_billings {
        db.execute_unprepared("DROP TABLE customer_billings")
            .await
            .unwrap();
    }
    repo.save_patch(patch).await
}

#[tokio::test]
async fn a_conflict_returns_the_current_row_with_its_default_contain() {
    let db = db().await;

    let res = stale_save(&db, Probe::Normal, "顧客", false).await;

    match res {
        Err(PatchError::Conflict { current }) => {
            assert_eq!(current["name"], "顧客");
            assert_eq!(current["billing"]["billing_name"], "請求先");
        }
        other => panic!("expected Conflict: {:?}", other.err()),
    }
}

#[tokio::test]
async fn a_conflict_reports_why_the_current_row_cannot_be_read() {
    let hidden = stale_save(&*db().await, Probe::HiddenOnView, "hidden", false).await;
    let contain = stale_save(&*db().await, Probe::ContainFails, "顧客", false).await;
    let scope = stale_save(&*db().await, Probe::UnreadableScope, "顧客", false).await;
    let dropped = stale_save(&*db().await, Probe::Normal, "顧客", true).await;

    assert!(
        matches!(hidden, Err(PatchError::Repo(RepoError::NotFound))),
        "{:?}",
        hidden.err()
    );
    assert!(
        matches!(contain, Err(PatchError::Repo(RepoError::Forbidden))),
        "{:?}",
        contain.err()
    );
    assert!(
        matches!(scope, Err(PatchError::Repo(RepoError::Db(_)))),
        "{:?}",
        scope.err()
    );
    assert!(
        matches!(dropped, Err(PatchError::Repo(RepoError::Db(_)))),
        "{:?}",
        dropped.err()
    );
}

#[tokio::test]
async fn a_dynamic_default_fills_an_omitted_column_on_add_only() {
    let db = db().await;
    let c = insert_customer(&db, "顧客", true).await;
    let ctx = all_context(&db);

    let omitted = run::<OrdersRepo>(&ctx, None, &json!({"data": {"customer_id": c.id}}))
        .await
        .unwrap();
    let sent = run::<OrdersRepo>(
        &ctx,
        None,
        &json!({"data": {"customer_id": c.id, "title": "指定"}}),
    )
    .await
    .unwrap();
    let other = insert_customer(&db, "別の顧客", true).await;
    let edited = run::<OrdersRepo>(
        &ctx,
        Some(sent.id),
        &edit(sent.modified, json!({"customer_id": other.id})),
    )
    .await
    .unwrap();

    assert_eq!(omitted.title, "無題");
    assert_eq!(sent.title, "指定");
    assert_eq!(
        (edited.customer_id, edited.title.as_str()),
        (other.id, "指定")
    );
}

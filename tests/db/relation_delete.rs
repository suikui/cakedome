//! Deleting a parent: `delete` and `purge` change no child and are refused while a registered
//! association still references the parent; `begin_delete` lets the caller clean the children up
//! first.

use crate::common::Conventions;
use std::sync::{Arc, Mutex};

use cakedome::Context;
use cakedome::association::{HasManyOf, HasOneOf, ManyToManyOf};
use cakedome::marshal::WriteMode;
use cakedome::meta::{Lifecycle, column_named};
use cakedome::policy::{Action, EntityPolicy, TablePolicy};
use cakedome::registry::RepoConfig;
use cakedome::repo::{DefaultRepo, FindOptions, FindQuery, Repo, RepoError};
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, DbErr, EntityTrait, QueryOrder,
};

use crate::entities::{
    customer_billings, customer_notes, customers, master_tags, order_items, orders,
    setting_order_tags,
};
use crate::relation_edit::{
    Changes, codes, insert_item, insert_order, insert_pair, items_of, pairs_of, raw_order,
};
use crate::support::{Log, context, db, identity, insert_customer, insert_tag, past, raw_customer};

/// Orders: items (soft delete, NOT NULL foreign key) and tags (join rows).
struct Orders;

impl Orders {
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, OrderTags, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

impl Repo for Orders {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }
}

impl TablePolicy for Orders {}
impl EntityPolicy for Orders {}

/// Items: `scope(View)` hides "secret", `before_find` hides "other_tenant", `before_delete`
/// refuses "locked", and after the next delete of an item, `after_delete` moves the item
/// `moving.0` to the order `moving.1`.
struct Items {
    moving: Arc<Mutex<Option<(i64, i64)>>>,
}

#[async_trait]
impl Repo for Items {
    type Entity = order_items::Entity;

    async fn before_find(
        &self,
        _ctx: &Context,
        query: &mut FindQuery<order_items::Entity>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        query.filter(Condition::all().add(order_items::Column::Name.ne("other_tenant")));
        Ok(())
    }

    async fn before_delete(
        &self,
        _ctx: &Context,
        model: &order_items::Model,
    ) -> Result<(), RepoError> {
        if model.name == "locked" {
            return Err(RepoError::Forbidden);
        }
        Ok(())
    }

    async fn after_delete(
        &self,
        ctx: &Context,
        _model: &order_items::Model,
    ) -> Result<(), RepoError> {
        let moving = self.moving.lock().unwrap().take();
        if let Some((item, order)) = moving {
            ctx.repo::<Items>()
                .unchecked()
                .update(
                    item,
                    order_items::ActiveModel {
                        order_id: Set(order),
                        ..Default::default()
                    },
                )
                .await?;
        }
        Ok(())
    }
}

#[async_trait]
impl TablePolicy for Items {
    async fn scope(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::View => Condition::all().add(order_items::Column::Name.ne("secret")),
            _ => Condition::all(),
        })
    }
}

impl EntityPolicy for Items {}

/// A new pair gets the position 0 unless one is sent.
struct OrderTags;

#[async_trait]
impl Repo for OrderTags {
    type Entity = setting_order_tags::Entity;

    async fn before_rules(
        &self,
        _ctx: &Context,
        am: &mut setting_order_tags::ActiveModel,
        mode: WriteMode,
        _before: Option<&setting_order_tags::Model>,
    ) -> Result<(), RepoError> {
        if mode == WriteMode::Add && matches!(am.seq, NotSet) {
            am.seq = Set(0);
        }
        Ok(())
    }
}

impl TablePolicy for OrderTags {}
impl EntityPolicy for OrderTags {}

type Tags = DefaultRepo<master_tags::Entity>;
type Notes = DefaultRepo<customer_notes::Entity>;
type Billings = DefaultRepo<customer_billings::Entity>;

fn pinned() -> Condition {
    Condition::all().add(customer_notes::Column::Body.eq("pinned"))
}

/// Customers (soft delete): notes (nullable foreign key), an alias of the pinned notes, and the
/// billing address (hasOne, NOT NULL foreign key).
struct Customers;

impl Customers {
    const NOTES: HasManyOf<Self, Notes> =
        HasManyOf::new("notes", customer_notes::Column::CustomerId);
    const PINNED: HasManyOf<Self, Notes> =
        HasManyOf::new("pinned", customer_notes::Column::CustomerId).filter(pinned);
    const BILLING: HasOneOf<Self, Billings> =
        HasOneOf::new("billing", customer_billings::Column::CustomerId);
}

impl Repo for Customers {
    type Entity = customers::Entity;

    fn initialize(e: RepoConfig<'_, customers::Entity>) -> RepoConfig<'_, customers::Entity> {
        e.conventions()
            .association(Self::NOTES)
            .association(Self::PINNED)
            .association(Self::BILLING)
    }
}

impl TablePolicy for Customers {}
impl EntityPolicy for Customers {}

/// Customers that declare only the pinned notes.
struct PinnedOnly;

impl PinnedOnly {
    const PINNED: HasManyOf<Self, Notes> =
        HasManyOf::new("pinned", customer_notes::Column::CustomerId).filter(pinned);
}

impl Repo for PinnedOnly {
    type Entity = customers::Entity;

    fn initialize(e: RepoConfig<'_, customers::Entity>) -> RepoConfig<'_, customers::Entity> {
        e.conventions().association(Self::PINNED)
    }
}

impl TablePolicy for PinnedOnly {}
impl EntityPolicy for PinnedOnly {}

/// Replaces the lifecycle of the table with the one listed for it, if any.
fn with_lifecycle<'a, E: EntityTrait>(
    t: RepoConfig<'a, E>,
    lifecycles: &[(&str, Lifecycle)],
) -> RepoConfig<'a, E> {
    let table = E::default().table_name();
    let flag = |name| column_named::<E>(name).expect("the flag is a column of the table");
    match lifecycles.iter().find(|(t, _)| *t == table) {
        None => t,
        Some((_, Lifecycle::HardDelete)) => t.hard_delete(),
        Some((_, Lifecycle::SoftDelete(name))) => t.soft_delete(flag(name)),
        Some((_, Lifecycle::Activatable(name))) => t.activatable(flag(name)),
    }
}

const ALL: &[&str] = &[
    "entity.orders.*",
    "entity.order_items.*",
    "entity.setting_order_tags.*",
    "entity.master_tags.*",
    "entity.customers.*",
    "entity.customer_notes.*",
    "entity.customer_billings.*",
];

struct Setup {
    ctx: Context,
    changes: Log,
    moving: Arc<Mutex<Option<(i64, i64)>>>,
}

fn delete_context_with(
    db: &DatabaseConnection,
    patterns: &[&str],
    lifecycles: &'static [(&'static str, Lifecycle)],
) -> Setup {
    let changes = Log::default();
    let moving = Arc::default();
    let mut r = crate::common::registry();
    with_lifecycle(r.add(Orders), lifecycles);
    with_lifecycle(
        r.add(Items {
            moving: Arc::clone(&moving),
        })
        .conventions(),
        lifecycles,
    );
    with_lifecycle(r.add(OrderTags).conventions(), lifecycles);
    with_lifecycle(r.add(Tags::new()).conventions(), lifecycles);
    with_lifecycle(r.add(Customers), lifecycles);
    with_lifecycle(r.add(Notes::new()).conventions(), lifecycles);
    with_lifecycle(r.add(Billings::new()).conventions(), lifecycles);
    r.observe(Changes(changes.clone()));
    r.verify();
    Setup {
        ctx: context(db, identity(patterns), r),
        changes,
        moving,
    }
}

fn delete_context(db: &DatabaseConnection, patterns: &[&str]) -> Setup {
    delete_context_with(db, patterns, &[])
}

async fn insert_note(
    db: &DatabaseConnection,
    customer_id: i64,
    body: &str,
) -> customer_notes::Model {
    customer_notes::ActiveModel {
        customer_id: Set(Some(customer_id)),
        body: Set(body.to_string()),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn notes_of(db: &DatabaseConnection) -> Vec<customer_notes::Model> {
    customer_notes::Entity::find()
        .order_by_asc(customer_notes::Column::Id)
        .all(db)
        .await
        .unwrap()
}

async fn insert_billing(db: &DatabaseConnection, customer_id: i64) -> customer_billings::Model {
    customer_billings::ActiveModel {
        customer_id: Set(customer_id),
        billing_name: Set("請求先".to_string()),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn billings_of(db: &DatabaseConnection) -> Vec<customer_billings::Model> {
    customer_billings::Entity::find().all(db).await.unwrap()
}

async fn tags_left(db: &DatabaseConnection) -> usize {
    master_tags::Entity::find().all(db).await.unwrap().len()
}

fn is_restricted<T: std::fmt::Debug>(result: &Result<T, RepoError>, name: &str) -> bool {
    matches!(result, Err(RepoError::Restricted(n)) if n == name)
}

fn is_db_error<T: std::fmt::Debug>(result: &Result<T, RepoError>, text: &str) -> bool {
    matches!(result, Err(RepoError::Db(DbErr::Custom(m))) if m.contains(text))
}

/// Deletes the order after deleting its items and detaching its tags.
async fn delete_order_with_children(ctx: &Context, id: i64) -> Result<(), RepoError> {
    let mut deletion = ctx.repo::<Orders>().begin_delete(id).await?;
    deletion.has_many(Orders::ITEMS).delete_all().await?;
    deletion.belongs_to_many(Orders::TAGS).detach_all().await?;
    deletion.finish().await
}

// ---- a direct delete ----

#[tokio::test]
async fn a_direct_delete_is_restricted_while_an_association_references_the_parent() {
    let db = db().await;
    let with_item = insert_order(&db, "明細あり").await;
    let item = insert_item(&db, with_item.id, "a", true).await;
    let with_tag = insert_order(&db, "タグあり").await;
    let tag = insert_tag(&db, "t", true).await;
    insert_pair(&db, with_tag.id, tag.id, "n").await;
    let with_billing = insert_customer(&db, "請求先あり", true).await;
    insert_billing(&db, with_billing.id).await;
    let with_note = insert_customer(&db, "メモあり", true).await;
    insert_note(&db, with_note.id, "memo").await;
    let empty = insert_order(&db, "空").await;
    let s = delete_context(&db, ALL);
    let (orders, customers) = (s.ctx.repo::<Orders>(), s.ctx.repo::<Customers>());

    for res in [
        orders.delete(with_item.id).await,
        orders.purge(with_item.id).await,
    ] {
        assert!(is_restricted(&res, "items"), "{res:?}");
    }
    let res = orders.delete(with_tag.id).await;
    assert!(is_restricted(&res, "tags"), "{res:?}");
    let res = customers.delete(with_billing.id).await;
    assert!(is_restricted(&res, "billing"), "{res:?}");
    // The unfiltered declaration comes first, so its name is reported.
    let res = customers.delete(with_note.id).await;
    assert!(is_restricted(&res, "notes"), "{res:?}");
    assert!(s.changes.take().is_empty());

    assert_eq!(raw_order(&db, with_item.id).await, with_item);
    assert_eq!(items_of(&db, with_item.id).await, [item]);
    assert_eq!(pairs_of(&db, with_tag.id).await.len(), 1);
    assert_eq!(billings_of(&db).await.len(), 1);
    assert_eq!(notes_of(&db).await.len(), 1);
    assert!(raw_customer(&db, with_note.id).await.unwrap().is_active);

    orders.delete(empty.id).await.unwrap();
    assert!(!raw_order(&db, empty.id).await.is_active);
    assert_eq!(s.changes.take(), ["orders:delete"]);
}

#[tokio::test]
async fn children_the_caller_cannot_see_still_restrict_the_delete() {
    let db = db().await;
    let secret = insert_order(&db, "見えない明細").await;
    insert_item(&db, secret.id, "secret", true).await;
    let tenant = insert_order(&db, "別テナントの明細").await;
    insert_item(&db, tenant.id, "other_tenant", true).await;
    let customer = insert_customer(&db, "固定メモだけ", true).await;
    insert_note(&db, customer.id, "plain").await;
    let s = delete_context(&db, ALL);

    for id in [secret.id, tenant.id] {
        let res = s.ctx.repo::<Orders>().delete(id).await;
        assert!(is_restricted(&res, "items"), "{res:?}");
    }

    let mut r = crate::common::registry();
    r.add(PinnedOnly);
    r.add(Notes::new()).conventions();
    r.verify();
    let pinned_only = context(&db, identity(ALL), r);
    // The note is not pinned, but the filter does not narrow the check.
    let res = pinned_only.repo::<PinnedOnly>().delete(customer.id).await;
    assert!(is_restricted(&res, "pinned"), "{res:?}");
    assert!(raw_customer(&db, customer.id).await.unwrap().is_active);
}

#[tokio::test]
async fn soft_deleted_children_restrict_only_a_physical_delete() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let gone = insert_item(&db, order.id, "gone", false).await;
    let s = delete_context(&db, ALL);
    let orders = s.ctx.repo::<Orders>();

    let res = orders.purge(order.id).await;
    assert!(is_restricted(&res, "items"), "{res:?}");
    orders.delete(order.id).await.unwrap();
    assert!(!raw_order(&db, order.id).await.is_active);
    let res = orders.purge(order.id).await;
    assert!(is_restricted(&res, "items"), "{res:?}");
    assert_eq!(items_of(&db, order.id).await, [gone]);

    let hard = insert_order(&db, "物理削除の注文").await;
    insert_item(&db, hard.id, "gone", false).await;
    let s = delete_context_with(&db, ALL, &[("orders", Lifecycle::HardDelete)]);
    let res = s.ctx.repo::<Orders>().delete(hard.id).await;
    assert!(is_restricted(&res, "items"), "{res:?}");
    assert_eq!(raw_order(&db, hard.id).await, hard);
}

#[tokio::test]
async fn deactivated_children_restrict_a_soft_delete() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    insert_item(&db, order.id, "inactive", false).await;
    let s = delete_context_with(
        &db,
        ALL,
        &[("order_items", Lifecycle::Activatable("is_active"))],
    );

    let res = s.ctx.repo::<Orders>().delete(order.id).await;

    assert!(is_restricted(&res, "items"), "{res:?}");
    assert!(raw_order(&db, order.id).await.is_active);
}

// ---- cleaning up first ----

#[tokio::test]
async fn deleting_the_children_first_deletes_the_parent_and_keeps_the_tags() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let b = insert_item(&db, order.id, "b", true).await;
    let gone = insert_item(&db, order.id, "gone", false).await;
    let t1 = insert_tag(&db, "t1", true).await;
    let off = insert_tag(&db, "off", false).await;
    insert_pair(&db, order.id, t1.id, "n1").await;
    insert_pair(&db, order.id, off.id, "off").await;
    insert_pair(&db, order.id, off.id + 1000, "missing").await;
    let other = insert_order(&db, "別の注文").await;
    let kept = insert_item(&db, other.id, "kept", true).await;
    insert_pair(&db, other.id, t1.id, "kept").await;
    let s = delete_context(&db, ALL);

    delete_order_with_children(&s.ctx, order.id).await.unwrap();

    assert!(!raw_order(&db, order.id).await.is_active);
    let items: Vec<(i64, bool)> = items_of(&db, order.id)
        .await
        .into_iter()
        .map(|i| (i.id, i.is_active))
        .collect();
    assert_eq!(items, [(a.id, false), (b.id, false), (gone.id, false)]);
    assert!(pairs_of(&db, order.id).await.is_empty());
    assert_eq!(tags_left(&db).await, 2);
    assert_eq!(items_of(&db, other.id).await, [kept]);
    assert_eq!(pairs_of(&db, other.id).await.len(), 1);
    let mut changes = s.changes.take();
    changes.sort();
    assert_eq!(
        changes,
        [
            "order_items:delete",
            "order_items:delete",
            "orders:delete",
            "setting_order_tags:delete",
            "setting_order_tags:delete",
            "setting_order_tags:delete",
        ]
    );
}

#[tokio::test]
async fn deleting_a_customer_after_deleting_its_billing_and_nullifying_its_notes() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    insert_billing(&db, customer.id).await;
    let note = insert_note(&db, customer.id, "memo").await;
    let pinned = insert_note(&db, customer.id, "pinned").await;
    let s = delete_context(&db, ALL);
    let customers = s.ctx.repo::<Customers>();

    let mut deletion = customers.begin_delete(customer.id).await.unwrap();
    let res = deletion.has_one(Customers::BILLING).nullify().await;
    assert_eq!(codes(res), [("billing".to_string(), "required")]);
    drop(deletion);
    assert_eq!(billings_of(&db).await.len(), 1);

    let mut deletion = customers.begin_delete(customer.id).await.unwrap();
    deletion.has_one(Customers::BILLING).delete().await.unwrap();
    let mut notes = deletion.has_many(Customers::NOTES);
    notes.nullify(note.id).await.unwrap();
    notes.nullify(pinned.id).await.unwrap();
    deletion.finish().await.unwrap();

    assert!(!raw_customer(&db, customer.id).await.unwrap().is_active);
    assert!(billings_of(&db).await.is_empty());
    let owners: Vec<Option<i64>> = notes_of(&db).await.iter().map(|n| n.customer_id).collect();
    assert_eq!(owners, [None, None]);
}

#[tokio::test]
async fn the_parent_needs_only_the_delete_permission() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    insert_item(&db, order.id, "a", true).await;
    let tag = insert_tag(&db, "t", true).await;
    insert_pair(&db, order.id, tag.id, "n").await;
    let patterns = [
        "entity.orders.view",
        "entity.orders.delete",
        "entity.order_items.view",
        "entity.order_items.delete",
        "entity.setting_order_tags.view",
        "entity.setting_order_tags.delete",
        "entity.master_tags.view",
    ];
    let s = delete_context(&db, &patterns);

    delete_order_with_children(&s.ctx, order.id).await.unwrap();

    assert!(!raw_order(&db, order.id).await.is_active);
    assert!(pairs_of(&db, order.id).await.is_empty());
}

#[tokio::test]
async fn a_cleanup_needs_the_child_and_join_permissions_and_rolls_back_as_a_whole() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let tag = insert_tag(&db, "t", true).await;
    insert_pair(&db, order.id, tag.id, "n").await;
    let pairs = pairs_of(&db, order.id).await;
    let cases: [&[&str]; 3] = [
        &[
            "entity.orders.*",
            "entity.order_items.view",
            "entity.setting_order_tags.*",
            "entity.master_tags.view",
        ],
        &[
            "entity.orders.*",
            "entity.order_items.*",
            "entity.setting_order_tags.view",
            "entity.master_tags.view",
        ],
        &[
            "entity.order_items.*",
            "entity.setting_order_tags.*",
            "entity.master_tags.view",
        ],
    ];

    for patterns in cases {
        let s = delete_context(&db, patterns);
        let res = delete_order_with_children(&s.ctx, order.id).await;

        assert!(
            matches!(res, Err(RepoError::Forbidden)),
            "{patterns:?}: {res:?}"
        );
        assert_eq!(raw_order(&db, order.id).await, order, "{patterns:?}");
        assert_eq!(
            items_of(&db, order.id).await,
            std::slice::from_ref(&a),
            "{patterns:?}"
        );
        assert_eq!(pairs_of(&db, order.id).await, pairs, "{patterns:?}");
    }
}

#[tokio::test]
async fn a_child_that_refuses_its_delete_rolls_everything_back() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let locked = insert_item(&db, order.id, "locked", true).await;
    let s = delete_context(&db, ALL);

    let mut deletion = s.ctx.repo::<Orders>().begin_delete(order.id).await.unwrap();
    let mut items = deletion.has_many(Orders::ITEMS);
    items.delete(a.id).await.unwrap();
    let res = items.delete(locked.id).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    let res = deletion.finish().await;

    assert!(res.is_err(), "{res:?}");
    assert_eq!(raw_order(&db, order.id).await, order);
    assert_eq!(items_of(&db, order.id).await, [a, locked]);
}

#[tokio::test]
async fn finish_is_restricted_by_a_reference_left_and_dropping_rolls_back() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let tag = insert_tag(&db, "t", true).await;
    insert_pair(&db, order.id, tag.id, "n").await;
    let pairs = pairs_of(&db, order.id).await;
    let s = delete_context(&db, ALL);
    let orders = s.ctx.repo::<Orders>();

    let mut deletion = orders.begin_delete(order.id).await.unwrap();
    deletion.has_many(Orders::ITEMS).delete_all().await.unwrap();
    let res = deletion.finish().await;
    assert!(is_restricted(&res, "tags"), "{res:?}");
    assert_eq!(raw_order(&db, order.id).await, order);
    assert_eq!(items_of(&db, order.id).await, std::slice::from_ref(&a));

    let mut deletion = orders.begin_delete(order.id).await.unwrap();
    deletion.has_many(Orders::ITEMS).delete_all().await.unwrap();
    deletion
        .belongs_to_many(Orders::TAGS)
        .detach_all()
        .await
        .unwrap();
    drop(deletion);
    assert_eq!(raw_order(&db, order.id).await, order);
    assert_eq!(items_of(&db, order.id).await, [a]);
    assert_eq!(pairs_of(&db, order.id).await, pairs);
}

#[tokio::test]
async fn begin_delete_checks_the_parent_like_delete() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let s = delete_context(&db, &["entity.orders.view", "entity.orders.edit"]);

    let res = s.ctx.repo::<Orders>().begin_delete(order.id).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{:?}", res.err());

    let s = delete_context(&db, ALL);
    let res = s.ctx.repo::<Orders>().begin_delete(order.id + 1000).await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{:?}", res.err());

    let tag = insert_tag(&db, "t", true).await;
    let res = s.ctx.repo::<Tags>().begin_delete(tag.id).await;
    assert!(
        matches!(res, Err(RepoError::NotDeletable)),
        "{:?}",
        res.err()
    );
}

#[tokio::test]
async fn a_hook_that_moves_a_child_to_another_parent_fails_the_deletion() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let b = insert_item(&db, order.id, "b", true).await;
    let other = insert_order(&db, "別の注文").await;
    let s = delete_context(&db, ALL);
    *s.moving.lock().unwrap() = Some((b.id, other.id));

    let res = delete_order_with_children(&s.ctx, order.id).await;

    assert!(is_db_error(&res, "left the association"), "{res:?}");
    assert_eq!(raw_order(&db, order.id).await, order);
    assert_eq!(items_of(&db, order.id).await, [a, b]);
    assert!(items_of(&db, other.id).await.is_empty());
}

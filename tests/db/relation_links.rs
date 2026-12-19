//! Many-to-many operations that remove or change pairs: `detach`, `sync` and `update_join`.

use crate::common::Conventions;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cakedome::Context;
use cakedome::association::ManyToManyOf;
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::policy::{Action, EntityPolicy, TablePolicy};
use cakedome::registry::RepoConfig;
use cakedome::repo::{DefaultRepo, FindOptions, FindQuery, Repo, RepoError};
use cakedome::validate::ValidationInput;
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, DbErr, EntityTrait, QueryFilter,
    QueryOrder,
};
use tokio::time::timeout;

use crate::common::registry;
use crate::entities::{customers, master_tags, order_tag_links, orders, setting_order_tags};
use crate::relation_edit::{Changes, codes, insert_order, insert_pair, pairs_of, raw_order};
use crate::support::{Log, context, db, identity, insert_customer, insert_tag};

struct Orders;

impl Orders {
    const TAGS: ManyToManyOf<Self, OrderTags, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
    // The join row stores the target order's customer id, not the order id.
    const BY_CUSTOMER: ManyToManyOf<Self, OrderTags, Orders, i64, i64> = ManyToManyOf::new(
        "by_customer",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    )
    .target_binding_key::<i64>(orders::Column::CustomerId);
}

impl Repo for Orders {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::TAGS)
            .association(Self::BY_CUSTOMER)
    }
}

impl TablePolicy for Orders {}
impl EntityPolicy for Orders {}

/// Side effects of the join row hooks, set by a test.
#[derive(Clone, Default)]
struct Hooks {
    /// After the next delete of a pair, links the order `.0` to the tag `.1`.
    link_after_delete: Arc<Mutex<Option<(i64, i64)>>>,
    /// After the next delete of a pair, moves the pair `.0` to the order `.1`.
    move_after_delete: Arc<Mutex<Option<(i64, i64)>>>,
}

/// Join rows: a new pair gets the position 0 unless one is sent, `validate` refuses the note
/// "ng", `scope(View)` hides the note "secret" and `before_find` hides the note "other_tenant".
struct OrderTags {
    hooks: Hooks,
}

#[async_trait]
impl Repo for OrderTags {
    type Entity = setting_order_tags::Entity;

    fn validate(
        &self,
        input: &ValidationInput<'_, setting_order_tags::Entity>,
        errors: &mut FieldErrors,
    ) {
        if matches!(&input.after.note, Set(Some(note)) if note == "ng") {
            errors.add("note", "ng", "使えないメモ");
        }
    }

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

    async fn before_find(
        &self,
        _ctx: &Context,
        query: &mut FindQuery<setting_order_tags::Entity>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        query.filter(
            Condition::any()
                .add(setting_order_tags::Column::Note.is_null())
                .add(setting_order_tags::Column::Note.ne("other_tenant")),
        );
        Ok(())
    }

    async fn after_delete(
        &self,
        ctx: &Context,
        _model: &setting_order_tags::Model,
    ) -> Result<(), RepoError> {
        let moving = self.hooks.move_after_delete.lock().unwrap().take();
        if let Some((pair, order)) = moving {
            ctx.repo::<OrderTags>()
                .update(
                    pair,
                    setting_order_tags::ActiveModel {
                        order_id: Set(order),
                        ..Default::default()
                    },
                )
                .await?;
        }
        let linking = self.hooks.link_after_delete.lock().unwrap().take();
        if let Some((order, tag)) = linking {
            ctx.repo::<OrderTags>()
                .insert(setting_order_tags::ActiveModel {
                    order_id: Set(order),
                    tag_id: Set(tag),
                    ..Default::default()
                })
                .await?;
        }
        Ok(())
    }
}

#[async_trait]
impl TablePolicy for OrderTags {
    async fn scope(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::View => Condition::any()
                .add(setting_order_tags::Column::Note.is_null())
                .add(setting_order_tags::Column::Note.ne("secret")),
            _ => Condition::all(),
        })
    }
}

impl EntityPolicy for OrderTags {}

type Links = DefaultRepo<order_tag_links::Entity>;

/// Tags: `scope(View)` hides the code "hidden".
struct Tags;

impl Repo for Tags {
    type Entity = master_tags::Entity;
}

#[async_trait]
impl TablePolicy for Tags {
    async fn scope(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::View => Condition::all().add(master_tags::Column::Code.ne("hidden")),
            _ => Condition::all(),
        })
    }
}

impl EntityPolicy for Tags {}

const ALL: &[&str] = &[
    "entity.orders.*",
    "entity.setting_order_tags.*",
    "entity.order_tag_links.*",
    "entity.master_tags.*",
];

struct Logs {
    changes: Log,
    hooks: Hooks,
}

fn links_context(db: &DatabaseConnection, patterns: &[&str]) -> (Context, Logs) {
    let changes = Log::default();
    let hooks = Hooks::default();
    let mut r = registry();
    r.add(Orders);
    r.add(OrderTags {
        hooks: hooks.clone(),
    })
    .conventions();
    r.add(Links::new()).conventions();
    r.add(Tags).conventions();
    r.observe(Changes(changes.clone()));
    r.verify();
    (context(db, identity(patterns), r), Logs { changes, hooks })
}

fn without<'a>(patterns: &[&'a str], entity: &str, granted: &[&'a str]) -> Vec<&'a str> {
    let all = format!("entity.{entity}.*");
    patterns
        .iter()
        .copied()
        .filter(|p| *p != all)
        .chain(granted.iter().copied())
        .collect()
}

fn note(text: &str) -> setting_order_tags::ActiveModel {
    setting_order_tags::ActiveModel {
        note: Set(Some(text.to_string())),
        ..Default::default()
    }
}

fn new_order(customer_id: i64) -> orders::ActiveModel {
    orders::ActiveModel {
        customer_id: Set(customer_id),
        title: Set("新しい注文".to_string()),
        ..Default::default()
    }
}

fn is_db_error<T: std::fmt::Debug>(result: &Result<T, RepoError>, text: &str) -> bool {
    matches!(result, Err(RepoError::Db(DbErr::Custom(m))) if m.contains(text))
}

async fn tag_count(db: &DatabaseConnection) -> usize {
    master_tags::Entity::find().all(db).await.unwrap().len()
}

// ---- detach ----

#[tokio::test]
async fn detach_deletes_only_the_given_pairs() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let (t1, t2, t3) = (
        insert_tag(&db, "t1", true).await,
        insert_tag(&db, "t2", true).await,
        insert_tag(&db, "t3", true).await,
    );
    let free = insert_tag(&db, "free", true).await;
    insert_pair(&db, order.id, t1.id, "memo").await;
    insert_pair(&db, order.id, t2.id, "memo").await;
    insert_pair(&db, order.id, t3.id, "memo").await;
    let (ctx, logs) = links_context(&db, ALL);
    let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);

    tags.detach(vec![t2.id, free.id]).await.unwrap();

    assert_eq!(
        pairs_of(&db, order.id).await,
        [
            (t1.id, 7, Some("memo".into())),
            (t3.id, 7, Some("memo".into())),
        ],
        "a target without a pair is left as it is"
    );
    assert_eq!(tag_count(&db).await, 4, "the targets are kept");
    assert_eq!(logs.changes.take(), ["setting_order_tags:delete"]);
    let touched = raw_order(&db, order.id).await;
    assert!(touched.modified > order.modified);

    tags.detach(vec![free.id]).await.unwrap();
    tags.detach(Vec::new()).await.unwrap();
    assert_eq!(
        raw_order(&db, order.id).await,
        touched,
        "no change, no touch"
    );
    assert!(logs.changes.take().is_empty());
}

#[tokio::test]
async fn detach_rejects_repeated_ids() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let t1 = insert_tag(&db, "t1", true).await;
    insert_pair(&db, order.id, t1.id, "memo").await;
    let (ctx, _) = links_context(&db, ALL);

    let res = ctx
        .repo::<Orders>()
        .belongs_to_many(Orders::TAGS, order.id)
        .detach(vec![t1.id, t1.id])
        .await;

    assert_eq!(codes(res), [("tags.1".to_string(), "duplicate")]);
    assert_eq!(pairs_of(&db, order.id).await.len(), 1);
}

// ---- sync ----

#[tokio::test]
async fn sync_makes_the_pairs_match_and_leaves_the_kept_pairs_as_they_are() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let (t1, t2, t3) = (
        insert_tag(&db, "t1", true).await,
        insert_tag(&db, "t2", true).await,
        insert_tag(&db, "t3", true).await,
    );
    insert_pair(&db, order.id, t1.id, "memo").await;
    insert_pair(&db, order.id, t2.id, "memo").await;
    let (ctx, logs) = links_context(&db, ALL);

    ctx.repo::<Orders>()
        .belongs_to_many(Orders::TAGS, order.id)
        .sync(vec![t3.id, t1.id])
        .await
        .unwrap();

    assert_eq!(
        pairs_of(&db, order.id).await,
        [(t1.id, 7, Some("memo".into())), (t3.id, 0, None)],
        "the kept pair keeps its attributes and position; sync does not number the pairs"
    );
    assert_eq!(
        logs.changes.take(),
        ["setting_order_tags:delete", "setting_order_tags:add"],
        "pairs are deleted first"
    );
    assert!(raw_order(&db, order.id).await.modified > order.modified);
}

#[tokio::test]
async fn an_empty_sync_detaches_every_pair_of_the_association() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let other = insert_order(&db, "別の注文").await;
    let (t1, t2) = (
        insert_tag(&db, "t1", true).await,
        insert_tag(&db, "t2", true).await,
    );
    insert_pair(&db, order.id, t1.id, "memo").await;
    insert_pair(&db, order.id, t2.id, "memo").await;
    insert_pair(&db, other.id, t1.id, "memo").await;
    let (ctx, _) = links_context(&db, ALL);

    ctx.repo::<Orders>()
        .belongs_to_many(Orders::TAGS, order.id)
        .sync(Vec::new())
        .await
        .unwrap();

    assert!(pairs_of(&db, order.id).await.is_empty());
    assert_eq!(pairs_of(&db, other.id).await.len(), 1);
    assert_eq!(tag_count(&db).await, 2);
}

#[tokio::test]
async fn sync_checks_new_targets_and_repeated_ids() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let t1 = insert_tag(&db, "t1", true).await;
    let t2 = insert_tag(&db, "t2", true).await;
    let off = insert_tag(&db, "off", false).await;
    let t3 = insert_tag(&db, "t3", true).await;
    insert_pair(&db, order.id, t2.id, "memo").await;
    let (ctx, logs) = links_context(&db, ALL);

    let res = ctx
        .repo::<Orders>()
        .belongs_to_many(Orders::TAGS, order.id)
        .sync(vec![t1.id, off.id, t3.id, t3.id + 100, t1.id])
        .await;

    assert_eq!(
        codes(res),
        [
            ("tags.1".to_string(), "invalid_ref"),
            ("tags.3".to_string(), "invalid_ref"),
            ("tags.4".to_string(), "duplicate"),
        ]
    );
    assert_eq!(
        pairs_of(&db, order.id).await,
        [(t2.id, 7, Some("memo".into()))]
    );
    assert!(logs.changes.take().is_empty());
}

#[tokio::test]
async fn sync_refuses_while_a_pair_or_its_target_is_hidden() {
    let db = db().await;
    let t1 = insert_tag(&db, "t1", true).await;
    let hidden = insert_tag(&db, "hidden", true).await;
    let (ctx, _) = links_context(&db, ALL);

    for (target, memo) in [
        (t1.id, "secret"),
        (t1.id, "other_tenant"),
        (hidden.id, "memo"),
    ] {
        let order = insert_order(&db, "注文").await;
        insert_pair(&db, order.id, target, memo).await;
        let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);
        for ids in [vec![t1.id], Vec::new()] {
            let res = tags.sync(ids).await;
            assert!(matches!(res, Err(RepoError::Forbidden)), "{memo}: {res:?}");
        }
        assert_eq!(pairs_of(&db, order.id).await.len(), 1, "{memo}");
    }
}

#[tokio::test]
async fn a_hook_that_adds_a_pair_fails_the_sync() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let t1 = insert_tag(&db, "t1", true).await;
    let t2 = insert_tag(&db, "t2", true).await;
    insert_pair(&db, order.id, t1.id, "memo").await;
    let (ctx, logs) = links_context(&db, ALL);
    *logs.hooks.link_after_delete.lock().unwrap() = Some((order.id, t2.id));

    let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);
    let sync = tags.sync(Vec::new());
    let res = timeout(Duration::from_secs(5), sync)
        .await
        .expect("a hook waited for the sync");

    assert!(is_db_error(&res, "changed while being synced"), "{res:?}");
    assert_eq!(
        pairs_of(&db, order.id).await,
        [(t1.id, 7, Some("memo".into()))]
    );
}

// ---- the attributes of a pair ----

#[tokio::test]
async fn update_join_changes_the_pair_of_one_target() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let other = insert_order(&db, "別の注文").await;
    let t1 = insert_tag(&db, "t1", true).await;
    let t2 = insert_tag(&db, "t2", true).await;
    let pair = insert_pair(&db, order.id, t1.id, "memo").await;
    insert_pair(&db, other.id, t2.id, "memo").await;
    let (ctx, logs) = links_context(&db, ALL);
    let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);

    let updated = tags.update_join(t1.id, note("new")).await.unwrap();
    assert_eq!(
        (updated.id, updated.seq, updated.note.as_deref()),
        (pair.id, 7, Some("new"))
    );
    let touched = raw_order(&db, order.id).await;
    assert!(touched.modified > order.modified);

    let res = tags.update_join(t2.id, note("x")).await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    for (column, changes) in [
        (
            "order_id",
            setting_order_tags::ActiveModel {
                order_id: Set(order.id),
                ..note("x")
            },
        ),
        (
            "tag_id",
            setting_order_tags::ActiveModel {
                tag_id: Set(t1.id),
                ..note("x")
            },
        ),
        (
            "id",
            setting_order_tags::ActiveModel {
                id: Set(pair.id + 100),
                ..note("x")
            },
        ),
    ] {
        let res = tags.update_join(t1.id, changes).await;
        assert!(
            matches!(&res, Err(RepoError::ManagedColumn(c)) if c == column),
            "{column}: {res:?}"
        );
    }
    assert_eq!(
        codes(tags.update_join(t1.id, note("ng")).await),
        [("note".to_string(), "ng")]
    );
    tags.update_join(t1.id, note("new")).await.unwrap();

    assert_eq!(
        raw_order(&db, order.id).await,
        touched,
        "no change, no touch"
    );
    assert_eq!(
        pairs_of(&db, order.id).await,
        [(t1.id, 7, Some("new".into()))]
    );
    assert_eq!(logs.changes.take(), ["setting_order_tags:edit"]);
}

// ---- permissions ----

#[tokio::test]
async fn a_new_parent_can_only_add_pairs() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let t1 = insert_tag(&db, "t1", true).await;
    let t2 = insert_tag(&db, "t2", true).await;
    let (ctx, _) = links_context(&db, ALL);
    let orders = ctx.repo::<Orders>();

    let mut edit = orders
        .insert_relations(new_order(customer.id))
        .await
        .unwrap();
    let mut tags = edit.belongs_to_many(Orders::TAGS);
    tags.attach(vec![t1.id]).await.unwrap();
    let res = tags.detach(vec![t1.id]).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    let res = tags.sync(vec![t2.id]).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    let res = tags.update_join(t1.id, note("x")).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert!(edit.finish().await.is_err());
    assert!(orders::Entity::find().all(&*db).await.unwrap().is_empty());

    let mut edit = orders
        .insert_relations(new_order(customer.id))
        .await
        .unwrap();
    edit.belongs_to_many(Orders::TAGS)
        .sync(vec![t2.id, t1.id])
        .await
        .unwrap();
    let saved = edit.finish().await.unwrap();
    let targets: Vec<i64> = pairs_of(&db, saved.id).await.iter().map(|p| p.0).collect();
    assert_eq!(targets, [t2.id, t1.id]);
}

#[tokio::test]
async fn changing_pairs_needs_the_join_table_permissions() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let t1 = insert_tag(&db, "t1", true).await;
    insert_pair(&db, order.id, t1.id, "memo").await;

    let no_delete = without(
        ALL,
        "setting_order_tags",
        &[
            "entity.setting_order_tags.view",
            "entity.setting_order_tags.add",
            "entity.setting_order_tags.edit",
        ],
    );
    let (ctx, _) = links_context(&db, &no_delete);
    let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);
    let res = tags.detach(vec![t1.id]).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    let res = tags.sync(Vec::new()).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");

    let no_edit = without(
        ALL,
        "setting_order_tags",
        &[
            "entity.setting_order_tags.view",
            "entity.setting_order_tags.add",
            "entity.setting_order_tags.delete",
        ],
    );
    let (ctx, _) = links_context(&db, &no_edit);
    let res = ctx
        .repo::<Orders>()
        .belongs_to_many(Orders::TAGS, order.id)
        .update_join(t1.id, note("x"))
        .await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");

    assert_eq!(
        pairs_of(&db, order.id).await,
        [(t1.id, 7, Some("memo".into()))]
    );
}

// ---- targets that are gone ----

type Buyers = DefaultRepo<customers::Entity>;

/// Orders linked to customers (soft delete) through `order_tag_links.tag_id`, so that a target
/// can be soft-deleted.
struct BuyerOrders;

impl BuyerOrders {
    const BUYERS: ManyToManyOf<Self, Links, Buyers> = ManyToManyOf::new(
        "buyers",
        order_tag_links::Column::OrderId,
        order_tag_links::Column::TagId,
    );
}

impl Repo for BuyerOrders {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.conventions().association(Self::BUYERS)
    }
}

impl TablePolicy for BuyerOrders {}
impl EntityPolicy for BuyerOrders {}

async fn insert_link(db: &DatabaseConnection, order_id: i64, target: i64) {
    order_tag_links::ActiveModel {
        order_id: Set(order_id),
        tag_id: Set(target),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
}

async fn links_of(db: &DatabaseConnection, order_id: i64) -> Vec<i64> {
    order_tag_links::Entity::find()
        .filter(order_tag_links::Column::OrderId.eq(order_id))
        .order_by_asc(order_tag_links::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|link| link.tag_id)
        .collect()
}

#[tokio::test]
async fn pairs_with_a_deleted_or_missing_target_are_not_pairs_of_the_association() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let live = insert_customer(&db, "顧客", true).await;
    let gone = insert_customer(&db, "削除済みの顧客", false).await;
    insert_link(&db, order.id, live.id).await;
    insert_link(&db, order.id, gone.id).await;
    insert_link(&db, order.id, gone.id + 100).await;
    let mut r = registry();
    r.add(BuyerOrders);
    r.add(Links::new()).conventions();
    r.add(Buyers::new()).conventions();
    r.verify();
    let patterns = [
        "entity.orders.*",
        "entity.order_tag_links.*",
        "entity.customers.*",
    ];
    let ctx = context(&db, identity(&patterns), r);
    let buyers = ctx
        .repo::<BuyerOrders>()
        .belongs_to_many(BuyerOrders::BUYERS, order.id);

    buyers.detach(vec![gone.id]).await.unwrap();
    assert_eq!(
        links_of(&db, order.id).await,
        [live.id, gone.id, gone.id + 100],
        "the pair of a soft-deleted target is left as it is"
    );
    buyers.sync(Vec::new()).await.unwrap();
    assert_eq!(
        links_of(&db, order.id).await,
        [gone.id, gone.id + 100],
        "sync leaves the pairs of soft-deleted and missing targets"
    );
}

#[tokio::test]
async fn a_hook_that_moves_a_pair_away_fails_detach_and_sync() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let other = insert_order(&db, "別の注文").await;
    let t1 = insert_tag(&db, "t1", true).await;
    let t2 = insert_tag(&db, "t2", true).await;
    insert_pair(&db, order.id, t1.id, "p1").await;
    let p2 = insert_pair(&db, order.id, t2.id, "p2").await;
    let before = pairs_of(&db, order.id).await;
    let (ctx, logs) = links_context(&db, ALL);
    let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);

    *logs.hooks.move_after_delete.lock().unwrap() = Some((p2.id, other.id));
    let res = tags.detach(vec![t1.id, t2.id]).await;
    assert!(is_db_error(&res, "left the association"), "{res:?}");
    assert_eq!(pairs_of(&db, order.id).await, before);
    assert!(pairs_of(&db, other.id).await.is_empty());

    *logs.hooks.move_after_delete.lock().unwrap() = Some((p2.id, other.id));
    let res = tags.sync(Vec::new()).await;
    assert!(is_db_error(&res, "left the association"), "{res:?}");
    assert_eq!(pairs_of(&db, order.id).await, before);
    assert!(pairs_of(&db, other.id).await.is_empty());
}

#[tokio::test]
async fn an_unchecked_handle_attaches_a_tag_the_caller_could_not_choose() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let off = insert_tag(&db, "off", false).await;
    let (ctx, _) = links_context(&db, ALL);

    let checked = ctx
        .repo::<Orders>()
        .belongs_to_many(Orders::TAGS, order.id)
        .attach(vec![off.id])
        .await;
    ctx.repo::<Orders>()
        .unchecked()
        .belongs_to_many(Orders::TAGS, order.id)
        .attach(vec![off.id])
        .await
        .unwrap();

    assert_eq!(codes(checked), [("tags.0".to_string(), "invalid_ref")]);
    assert_eq!(pairs_of(&db, order.id).await, [(off.id, 0, None)]);
}

#[tokio::test]
async fn a_target_binding_key_stores_the_bound_column_in_the_join_row() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_order(&db, "a").await;
    let b = insert_order(&db, "b").await;
    let (ctx, _) = links_context(&db, ALL);
    let by_customer = ctx
        .repo::<Orders>()
        .belongs_to_many(Orders::BY_CUSTOMER, order.id);

    by_customer.attach(vec![a.id, b.id]).await.unwrap();
    assert_eq!(
        pairs_of(&db, order.id).await,
        [(a.customer_id, 0, None), (b.customer_id, 0, None)]
    );
    let missing = by_customer.attach(vec![999_999_999]).await;
    assert_eq!(
        codes(missing),
        [("by_customer.0".to_string(), "invalid_ref")]
    );

    by_customer.detach(vec![a.id]).await.unwrap();
    assert_eq!(pairs_of(&db, order.id).await, [(b.customer_id, 0, None)]);
}

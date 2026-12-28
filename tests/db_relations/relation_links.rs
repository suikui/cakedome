//! Many-to-many operations that remove or change pairs: `detach`, `sync` and `update_join`.

use crate::common::Conventions;
use crate::common::{PlainDome, User};
use std::sync::{Arc, Mutex};

use cakedome::Context;
use cakedome::association::ManyToManyOf;
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::observer::{Change, ChangeObserver};
use cakedome::policy::Action;
use cakedome::repo::{FindOptions, FindQuery, RepoError};
use cakedome::validate::ValidationInput;
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder,
};

use crate::common::registry;
use crate::entities::{customers, master_tags, order_tag_links, orders, setting_order_tags};
use crate::relation_edit::{Changes, codes, insert_pair};
use crate::support::{
    Log, context, db, in_transaction, indexed, insert_customer, insert_order,
    insert_order_of_new_customer, insert_tag, is_usage_error_with, pairs_of, raw_order, user,
};

struct Orders;

impl Orders {
    const TAGS: ManyToManyOf<Self, OrderTags, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::TAGS)
    }
}

/// Orders whose join rows store the target order's customer id, not the order id.
struct OrdersByCustomer;

impl OrdersByCustomer {
    const PEERS: ManyToManyOf<Self, OrderTags, Self, i64, i64> = ManyToManyOf::new(
        "peers",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    )
    .target_binding_key::<i64>(orders::Column::CustomerId);
}

impl Dome for OrdersByCustomer {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::PEERS)
    }
}

/// Side effects of the join row hooks, set by a test.
#[derive(Clone, Default)]
struct Hooks {
    /// After the next delete of a pair, moves the pair `.0` to the order `.1`.
    move_after_delete: Arc<Mutex<Option<(i64, i64)>>>,
}

/// Join rows: a new pair gets the position 0 unless one is sent, `validate` refuses the note
/// "ng", `row_access(View)` hides the note "secret" and `before_find` hides the note "other_tenant".
struct OrderTags {
    hooks: Hooks,
}

#[async_trait]
impl Dome for OrderTags {
    type Entity = setting_order_tags::Entity;

    crate::common::can_by_user!();

    async fn validate(
        &self,
        input: &ValidationInput<'_, setting_order_tags::Entity>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        if matches!(&input.after.note, Set(Some(note)) if note == "ng") {
            errors.add("note", "ng", "使えないメモ");
        }
        Ok(())
    }

    async fn before_save(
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
        Ok(())
    }

    async fn row_access(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::View => Condition::any()
                .add(setting_order_tags::Column::Note.is_null())
                .add(setting_order_tags::Column::Note.ne("secret")),
            _ => Condition::all(),
        })
    }
}

type Links = PlainDome<order_tag_links::Entity>;

/// Tags: `row_access(View)` hides the code "hidden".
struct Tags;

#[async_trait]
impl Dome for Tags {
    type Entity = master_tags::Entity;

    crate::common::can_by_user!();

    async fn row_access(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::View => Condition::all().add(master_tags::Column::Code.ne("hidden")),
            _ => Condition::all(),
        })
    }
}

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
    links_context_as(db, user(patterns))
}

fn links_context_as(db: &DatabaseConnection, user: User) -> (Context, Logs) {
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
    (context(db, user, r), Logs { changes, hooks })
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

async fn tag_count(db: &DatabaseConnection) -> usize {
    master_tags::Entity::find().all(db).await.unwrap().len()
}

// ---- detach ----

#[tokio::test]
async fn detach_deletes_only_the_given_pairs() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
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
    assert_eq!(
        raw_order(&db, order.id).await,
        order,
        "the parent is not written"
    );

    tags.detach(vec![free.id]).await.unwrap();
    tags.detach(Vec::new()).await.unwrap();
    assert!(logs.changes.take().is_empty());
}

#[tokio::test]
async fn detach_counts_a_repeated_id_once() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
    let t1 = insert_tag(&db, "t1", true).await;
    let t2 = insert_tag(&db, "t2", true).await;
    insert_pair(&db, order.id, t1.id, "memo").await;
    insert_pair(&db, order.id, t2.id, "memo").await;
    let (ctx, logs) = links_context(&db, ALL);

    ctx.repo::<Orders>()
        .belongs_to_many(Orders::TAGS, order.id)
        .detach(vec![t1.id, t1.id])
        .await
        .unwrap();

    assert_eq!(
        pairs_of(&db, order.id).await,
        [(t2.id, 7, Some("memo".into()))]
    );
    assert_eq!(logs.changes.take(), ["setting_order_tags:delete"]);
}

/// Logs the id of each deleted row.
struct Deletions(Log);

#[async_trait]
impl ChangeObserver for Deletions {
    fn name(&self) -> &'static str {
        "deletions"
    }

    async fn on_change(&self, _ctx: &Context, change: &Change<'_>) -> Result<(), RepoError> {
        assert_eq!(change.kind.as_str(), "delete");
        self.0.push(change.id.to_string());
        Ok(())
    }
}

#[tokio::test]
async fn detach_and_detach_all_delete_the_pairs_in_the_order_of_their_keys() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
    let tag = insert_tag(&db, "tag", true).await;
    let mut r = registry();
    r.add(Orders);
    r.add(OrderTags {
        hooks: Hooks::default(),
    })
    .conventions();
    r.add(Tags).conventions();
    let deleted = Log::default();
    r.observe(Deletions(deleted.clone()));
    let ctx = context(&db, user(ALL), r);
    let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);

    for all in [false, true] {
        let mut pairs = Vec::new();
        for _ in 0..3 {
            pairs.push(insert_pair(&db, order.id, tag.id, "memo").await.id);
        }
        if all {
            tags.detach_all().await.unwrap();
        } else {
            tags.detach(vec![tag.id]).await.unwrap();
        }
        let expected: Vec<String> = pairs.iter().map(i64::to_string).collect();
        assert_eq!(deleted.take(), expected, "all: {all}");
    }
}

// ---- sync ----

#[tokio::test]
async fn sync_makes_the_pairs_match_and_leaves_the_kept_pairs_as_they_are() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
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
    assert_eq!(
        raw_order(&db, order.id).await,
        order,
        "the parent is not written"
    );
}

#[tokio::test]
async fn an_empty_sync_detaches_every_pair_of_the_association() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
    let other = insert_order_of_new_customer(&db, "別の注文").await;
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
async fn sync_checks_new_targets_and_counts_a_repeated_id_once() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
    let t1 = insert_tag(&db, "t1", true).await;
    let t2 = insert_tag(&db, "t2", true).await;
    let hidden = insert_tag(&db, "hidden", true).await;
    let t3 = insert_tag(&db, "t3", true).await;
    insert_pair(&db, order.id, t2.id, "memo").await;
    let (ctx, logs) = links_context(&db, ALL);

    let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);
    let res = tags
        .sync(vec![t1.id, hidden.id, t3.id, t3.id + 100, t1.id, hidden.id])
        .await;

    assert_eq!(
        indexed(res),
        (
            "tags",
            vec![(1, None, "invalid_ref"), (3, None, "invalid_ref"),]
        )
    );
    assert_eq!(
        pairs_of(&db, order.id).await,
        [(t2.id, 7, Some("memo".into()))]
    );
    assert!(logs.changes.take().is_empty());

    tags.sync(vec![t1.id, t3.id, t1.id]).await.unwrap();
    let linked: Vec<i64> = pairs_of(&db, order.id)
        .await
        .into_iter()
        .map(|p| p.0)
        .collect();
    assert_eq!(linked, [t1.id, t3.id]);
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
        let order = insert_order_of_new_customer(&db, "注文").await;
        insert_pair(&db, order.id, target, memo).await;
        let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);
        for ids in [vec![t1.id], Vec::new()] {
            let res = tags.sync(ids).await;
            assert!(matches!(res, Err(RepoError::Forbidden)), "{memo}: {res:?}");
        }
        assert_eq!(pairs_of(&db, order.id).await.len(), 1, "{memo}");
    }
}

// ---- the attributes of a pair ----

#[tokio::test]
async fn update_join_changes_the_pair_of_one_target() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
    let other = insert_order_of_new_customer(&db, "別の注文").await;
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

    let res = tags.update_join(t2.id, note("x")).await;
    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    for (column, changes) in [
        (
            "order_id",
            setting_order_tags::ActiveModel {
                order_id: Set(other.id),
                ..note("x")
            },
        ),
        (
            "tag_id",
            setting_order_tags::ActiveModel {
                tag_id: Set(t2.id),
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
    let same = setting_order_tags::ActiveModel {
        order_id: Set(order.id),
        tag_id: Set(t1.id),
        ..note("same keys")
    };
    let updated = tags.update_join(t1.id, same).await.unwrap();
    assert_eq!(updated.note.as_deref(), Some("same keys"));
    logs.changes.take();
    assert_eq!(
        codes(tags.update_join(t1.id, note("ng")).await),
        [("note".to_string(), "ng")]
    );
    tags.update_join(t1.id, note("new")).await.unwrap();

    assert_eq!(
        raw_order(&db, order.id).await,
        order,
        "the parent is not written"
    );
    assert_eq!(
        pairs_of(&db, order.id).await,
        [(t1.id, 7, Some("new".into()))]
    );
    assert_eq!(logs.changes.take(), ["setting_order_tags:edit"]);
}

#[tokio::test]
async fn update_join_changes_the_first_of_two_pairs_of_one_target() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
    let tag = insert_tag(&db, "tag", true).await;
    let first = insert_pair(&db, order.id, tag.id, "first").await;
    insert_pair(&db, order.id, tag.id, "second").await;
    let (ctx, _logs) = links_context(&db, ALL);

    let updated = ctx
        .repo::<Orders>()
        .belongs_to_many(Orders::TAGS, order.id)
        .update_join(tag.id, note("new"))
        .await
        .unwrap();

    assert_eq!(updated.id, first.id);
    assert_eq!(
        pairs_of(&db, order.id).await,
        [
            (tag.id, 7, Some("new".into())),
            (tag.id, 7, Some("second".into())),
        ]
    );
}

// ---- permissions ----

#[tokio::test]
async fn changing_pairs_needs_the_join_table_permissions() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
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

type Buyers = PlainDome<customers::Entity>;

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

impl Dome for BuyerOrders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::BUYERS)
    }
}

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
    let order = insert_order_of_new_customer(&db, "注文").await;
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
    let ctx = context(&db, user(&patterns), r);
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
    let order = insert_order_of_new_customer(&db, "注文").await;
    let other = insert_order_of_new_customer(&db, "別の注文").await;
    let t1 = insert_tag(&db, "t1", true).await;
    let t2 = insert_tag(&db, "t2", true).await;
    insert_pair(&db, order.id, t1.id, "p1").await;
    let p2 = insert_pair(&db, order.id, t2.id, "p2").await;
    let before = pairs_of(&db, order.id).await;
    let (ctx, logs) = links_context(&db, ALL);

    for sync in [false, true] {
        *logs.hooks.move_after_delete.lock().unwrap() = Some((p2.id, other.id));
        let res = in_transaction(&ctx, async |tx| {
            let tags = tx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);
            match sync {
                true => tags.sync(Vec::new()).await,
                false => tags.detach(vec![t1.id, t2.id]).await,
            }
        })
        .await;
        assert!(is_usage_error_with(&res, "left the association"), "{res:?}");
        assert_eq!(pairs_of(&db, order.id).await, before);
        assert!(pairs_of(&db, other.id).await.is_empty());
    }
}

#[tokio::test]
async fn the_system_cannot_attach_a_tag_the_caller_could_not_choose() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
    let hidden = insert_tag(&db, "hidden", true).await;
    let (ctx, _) = links_context(&db, ALL);
    let (system, _) = links_context_as(&db, User::system());

    for ctx in [&ctx, &system] {
        let res = ctx
            .repo::<Orders>()
            .belongs_to_many(Orders::TAGS, order.id)
            .attach(vec![hidden.id])
            .await;
        assert_eq!(indexed(res), ("tags", vec![(0, None, "invalid_ref")]));
    }
    assert!(pairs_of(&db, order.id).await.is_empty());
}

#[tokio::test]
async fn a_target_binding_key_stores_the_bound_column_in_the_join_row() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
    let a = insert_order_of_new_customer(&db, "a").await;
    let b = insert_order_of_new_customer(&db, "b").await;
    let mut r = registry();
    r.add(OrdersByCustomer);
    r.add(OrderTags {
        hooks: Hooks::default(),
    })
    .conventions();
    r.verify();
    let ctx = context(&db, user(ALL), r);
    let peers = ctx
        .repo::<OrdersByCustomer>()
        .belongs_to_many(OrdersByCustomer::PEERS, order.id);

    peers.attach(vec![a.id, b.id]).await.unwrap();
    assert_eq!(
        pairs_of(&db, order.id).await,
        [(a.customer_id, 0, None), (b.customer_id, 0, None)]
    );
    let missing = peers.attach(vec![999_999_999]).await;
    assert_eq!(indexed(missing), ("peers", vec![(0, None, "invalid_ref")]));

    peers.detach(vec![a.id]).await.unwrap();
    assert_eq!(pairs_of(&db, order.id).await, [(b.customer_id, 0, None)]);
}

#[tokio::test]
async fn two_targets_with_one_binding_value_are_one_pair() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
    let customer = insert_customer(&db, "顧客", true).await.id;
    let a = insert_order(&db, customer, "a").await.id;
    let b = insert_order(&db, customer, "b").await.id;
    let other = insert_order_of_new_customer(&db, "別の顧客の注文").await;
    let mut r = registry();
    r.add(OrdersByCustomer);
    r.add(OrderTags {
        hooks: Hooks::default(),
    })
    .conventions();
    r.verify();
    let ctx = context(&db, user(ALL), r);
    let peers = ctx
        .repo::<OrdersByCustomer>()
        .belongs_to_many(OrdersByCustomer::PEERS, order.id);
    let linked = async || -> Vec<i64> {
        let pairs = pairs_of(&db, order.id).await;
        pairs.into_iter().map(|pair| pair.0).collect()
    };

    peers.attach(vec![a, b]).await.unwrap();
    assert_eq!(linked().await, [customer]);
    peers.sync(vec![other.id]).await.unwrap();
    assert_eq!(linked().await, [other.customer_id]);
    peers.sync(vec![b, a, other.id]).await.unwrap();
    assert_eq!(linked().await, [other.customer_id, customer]);
    peers.detach(vec![a, b]).await.unwrap();
    assert_eq!(linked().await, [other.customer_id]);

    // Which of their values the pair would take is not known.
    let both = || vec![(a, Default::default()), (b, Default::default())];
    let expected = ("peers", vec![(1, None, "duplicate")]);
    assert_eq!(indexed(peers.attach_with(both()).await), expected);
    assert_eq!(indexed(peers.sync_with(both()).await), expected);
    assert_eq!(linked().await, [other.customer_id]);
}

/// Customers linked by `account_no`, which may be NULL, on either side. `row_access(View)` hides the
/// name "hidden".
struct CustomersByNumber;

impl CustomersByNumber {
    const TAGS: ManyToManyOf<Self, OrderTags, Tags, i64> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    )
    .binding_key::<i64>(customers::Column::AccountNo);
    const PEERS: ManyToManyOf<Self, OrderTags, Self, i64, i64> = ManyToManyOf::new(
        "peers",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    )
    .target_binding_key::<i64>(customers::Column::AccountNo);
}

#[async_trait]
impl Dome for CustomersByNumber {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.conventions()
            .association(Self::TAGS)
            .association(Self::PEERS)
    }

    async fn row_access(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::View => Condition::all().add(customers::Column::Name.ne("hidden")),
            _ => Condition::all(),
        })
    }
}

async fn numbered(db: &DatabaseConnection, name: &str, number: i64) -> customers::Model {
    let mut row: customers::ActiveModel = insert_customer(db, name, true).await.into();
    row.account_no = Set(Some(number));
    row.update(db).await.unwrap()
}

fn by_number_context(db: &DatabaseConnection) -> Context {
    let mut r = registry();
    r.add(CustomersByNumber);
    r.add(Tags).conventions();
    r.add(OrderTags {
        hooks: Hooks::default(),
    })
    .conventions();
    context(db, user(&["entity.*"]), r)
}

#[tokio::test]
async fn a_parent_with_a_null_binding_value_has_no_pairs_and_takes_none() {
    let db = db().await;
    let parent = insert_customer(&db, "番号なし", true).await;
    let tag = insert_tag(&db, "a", true).await;
    let ctx = by_number_context(&db);
    let tags = ctx
        .repo::<CustomersByNumber>()
        .belongs_to_many(CustomersByNumber::TAGS, parent.id);
    let refused = || [("tags".to_string(), "invalid")];

    assert_eq!(codes(tags.attach(vec![tag.id]).await), refused());
    assert_eq!(codes(tags.sync(vec![tag.id]).await), refused());
    assert_eq!(codes(tags.detach(vec![tag.id]).await), refused());
    let twice = vec![tag.id, tag.id];
    assert_eq!(codes(tags.attach(twice.clone()).await), refused());
    assert_eq!(codes(tags.detach(twice).await), refused());

    tags.attach(vec![]).await.unwrap();
    tags.sync(vec![]).await.unwrap();
    tags.detach(vec![]).await.unwrap();
    tags.detach_all().await.unwrap();
    let changes = setting_order_tags::ActiveModel {
        note: Set(Some("メモ".to_string())),
        ..Default::default()
    };
    let updated = tags.update_join(tag.id, changes).await;
    assert!(matches!(updated, Err(RepoError::NotFound)), "{updated:?}");
}

#[tokio::test]
async fn the_keys_given_for_a_pair_are_the_values_of_the_binding_columns() {
    let db = db().await;
    let parent = numbered(&db, "親", 41).await;
    let target = numbered(&db, "相手", 42).await;
    let tag = insert_tag(&db, "a", true).await;
    let ctx = by_number_context(&db);
    let repo = ctx.repo::<CustomersByNumber>();
    let tags = repo.belongs_to_many(CustomersByNumber::TAGS, parent.id);
    let peers = repo.belongs_to_many(CustomersByNumber::PEERS, parent.id);
    tags.attach(vec![tag.id]).await.unwrap();
    peers.attach(vec![target.id]).await.unwrap();
    let with_keys = |order_id, tag_id| setting_order_tags::ActiveModel {
        order_id,
        tag_id,
        note: Set(Some("メモ".to_string())),
        ..Default::default()
    };

    // The primary keys, which these columns do not hold.
    let of_parent = || with_keys(Set(parent.id), NotSet);
    let of_target = || with_keys(NotSet, Set(target.id));
    let refused = [
        (
            tags.attach_with(vec![(tag.id, of_parent())]).await,
            "order_id",
        ),
        (
            tags.sync_with(vec![(tag.id, of_parent())]).await,
            "order_id",
        ),
        (
            tags.update_join(tag.id, of_parent()).await.map(drop),
            "order_id",
        ),
        (
            peers.attach_with(vec![(target.id, of_target())]).await,
            "tag_id",
        ),
        (
            peers.sync_with(vec![(target.id, of_target())]).await,
            "tag_id",
        ),
        (
            peers.update_join(target.id, of_target()).await.map(drop),
            "tag_id",
        ),
    ];
    for (res, column) in refused {
        assert!(
            matches!(&res, Err(RepoError::ManagedColumn(name)) if name == column),
            "{column}: {res:?}"
        );
    }
    assert_eq!(pairs_of(&db, 41).await, [(tag.id, 0, None)]);
    assert_eq!(pairs_of(&db, parent.id).await, [(42, 0, None)]);

    let own = with_keys(Set(41), Set(tag.id));
    tags.update_join(tag.id, own).await.unwrap();
    let own = with_keys(Set(parent.id), Set(42));
    peers.attach_with(vec![(target.id, own)]).await.unwrap();
    let note = Some("メモ".to_string());
    assert_eq!(pairs_of(&db, 41).await, [(tag.id, 0, note.clone())]);
    assert_eq!(pairs_of(&db, parent.id).await, [(42, 0, note)]);
}

#[tokio::test]
async fn a_target_with_a_null_binding_value_is_not_linked() {
    let db = db().await;
    let parent = insert_customer(&db, "親", true).await;
    let without = insert_customer(&db, "番号なし", true).await;
    let numbered = numbered(&db, "番号", 42).await;
    let ctx = by_number_context(&db);
    let peers = ctx
        .repo::<CustomersByNumber>()
        .belongs_to_many(CustomersByNumber::PEERS, parent.id);
    let ids = vec![numbered.id, without.id, numbered.id];
    let expected = ("peers", vec![(1, None, "invalid_ref")]);

    assert_eq!(indexed(peers.attach(ids.clone()).await), expected);
    assert_eq!(indexed(peers.sync(ids).await), expected);
    assert!(pairs_of(&db, parent.id).await.is_empty());

    peers.attach(vec![numbered.id]).await.unwrap();
    peers.detach(vec![without.id]).await.unwrap();
    let changed = peers.update_join(without.id, Default::default()).await;
    assert!(matches!(changed, Err(RepoError::NotFound)), "{changed:?}");
    assert_eq!(pairs_of(&db, parent.id).await, [(42, 0, None)]);
}

/// Otherwise the caller could tell that the target exists, and find its number by trying.
#[tokio::test]
async fn a_hidden_target_is_refused_like_a_missing_one_whatever_its_binding_value() {
    let db = db().await;
    let parent = insert_customer(&db, "親", true).await;
    let hidden = numbered(&db, "hidden", 42).await.id;
    let twin = numbered(&db, "同じ番号", 42).await.id;
    let missing = 999_999_999;
    let ctx = by_number_context(&db);
    let peers = ctx
        .repo::<CustomersByNumber>()
        .belongs_to_many(CustomersByNumber::PEERS, parent.id);
    let values = |tag_id| setting_order_tags::ActiveModel {
        tag_id,
        note: Set(Some("メモ".to_string())),
        ..Default::default()
    };
    let refused = |index| ("peers", vec![(index, None, "invalid_ref")]);

    // Also when its number is linked, by the pair of the other customer who has it.
    for linked in [vec![], vec![(42, 0, None)]] {
        for id in [hidden, missing] {
            for am in [
                values(Set(42)),
                values(Set(7)),
                values(NotSet),
                Default::default(),
            ] {
                let one = || vec![(id, am.clone())];
                assert_eq!(
                    indexed(peers.attach_with(one()).await),
                    refused(0),
                    "{am:?}"
                );
                assert_eq!(indexed(peers.sync_with(one()).await), refused(0), "{am:?}");
                let after_twin = || vec![(twin, Default::default()), (id, am.clone())];
                assert_eq!(indexed(peers.attach_with(after_twin()).await), refused(1));
                assert_eq!(indexed(peers.sync_with(after_twin()).await), refused(1));
                let changed = peers.update_join(id, am.clone()).await;
                assert!(matches!(changed, Err(RepoError::NotFound)), "{changed:?}");
            }
            assert_eq!(indexed(peers.attach(vec![id]).await), refused(0));
            assert_eq!(indexed(peers.sync(vec![id]).await), refused(0));
            peers.detach(vec![id]).await.unwrap();
        }
        assert_eq!(pairs_of(&db, parent.id).await, linked);
        peers.attach(vec![twin]).await.unwrap();
    }
}

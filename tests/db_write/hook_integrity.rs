//! What `before_save` may change. The keys an association operation set on a child or a join row
//! are the app's: a changed key is saved after the usual validation. The soft delete flag is a
//! `ManagedColumn`. A creation or modification time it or the caller
//! sets is saved instead of the current time.

use crate::common::Conventions;
use crate::common::PlainDome;

use chrono::{DateTime, TimeZone, Utc};

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder,
};

use crate::common::registry;
use crate::entities::{
    customer_notes, customers, master_tags, order_items, order_tag_links, orders,
};
use crate::support::{
    Log, context, db, insert_customer, insert_item, insert_note, insert_order_of_new_customer,
    insert_tag, past, user,
};

const ALL: &[&str] = &["entity.*"];

type Tags = PlainDome<master_tags::Entity>;

/// Moves every item it saves to the order `to`.
struct MovingItems {
    to: i64,
}

impl MovingItems {
    const ORDER: BelongsToOf<Self, Orders> =
        BelongsToOf::new("order", order_items::Column::OrderId);
}

#[async_trait]
impl Dome for MovingItems {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, order_items::Entity>) -> DomeConfig<'_, order_items::Entity> {
        t.conventions().association(Self::ORDER)
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut order_items::ActiveModel,
        _mode: WriteMode,
        _before: Option<&order_items::Model>,
    ) -> Result<(), RepoError> {
        am.order_id = Set(self.to);
        Ok(())
    }
}

/// Moves every pair it saves to the order `order` or the tag `tag`.
struct MovingPairs {
    order: Option<i64>,
    tag: Option<i64>,
}

#[async_trait]
impl Dome for MovingPairs {
    type Entity = order_tag_links::Entity;

    crate::common::can_by_user!();

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut order_tag_links::ActiveModel,
        _mode: WriteMode,
        _before: Option<&order_tag_links::Model>,
    ) -> Result<(), RepoError> {
        if let Some(order) = self.order {
            am.order_id = Set(order);
        }
        if let Some(tag) = self.tag {
            am.tag_id = Set(tag);
        }
        Ok(())
    }
}

struct Orders;

impl Orders {
    const ITEMS: HasManyOf<Self, MovingItems> =
        HasManyOf::new("items", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, MovingPairs, Tags> = ManyToManyOf::new(
        "tags",
        order_tag_links::Column::OrderId,
        order_tag_links::Column::TagId,
    );
}

#[async_trait]
impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions()
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }
}

fn moving(items_to: i64, pairs: MovingPairs) -> Registry {
    let mut r = registry();
    r.add(Orders);
    r.add(MovingItems { to: items_to });
    r.add(pairs);
    r.add(Tags::new()).conventions();
    r
}

fn not_moving_pairs() -> MovingPairs {
    MovingPairs {
        order: None,
        tag: None,
    }
}

async fn item_names(db: &DatabaseConnection, order_id: i64) -> Vec<String> {
    order_items::Entity::find()
        .filter(order_items::Column::OrderId.eq(order_id))
        .order_by_asc(order_items::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.name)
        .collect()
}

async fn pairs(db: &DatabaseConnection) -> Vec<(i64, i64)> {
    order_tag_links::Entity::find()
        .order_by_asc(order_tag_links::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|pair| (pair.order_id, pair.tag_id))
        .collect()
}

fn named_item(name: &str) -> order_items::ActiveModel {
    order_items::ActiveModel {
        name: Set(name.to_string()),
        seq: Set(1),
        ..Default::default()
    }
}

fn assert_managed<T: std::fmt::Debug>(res: Result<T, RepoError>, column: &str) {
    assert!(
        matches!(&res, Err(RepoError::ManagedColumn(c)) if c == column),
        "expected ManagedColumn({column}), got {res:?}"
    );
}

#[tokio::test]
async fn a_hook_can_move_a_new_child_to_another_parent() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
    let other = insert_order_of_new_customer(&db, "別の注文").await;
    let ctx = context(&db, user(ALL), moving(other.id, not_moving_pairs()));

    let saved = ctx
        .repo::<Orders>()
        .has_many(Orders::ITEMS, order.id)
        .insert(named_item("鉛筆"))
        .await
        .unwrap();

    assert_eq!(saved.order_id, other.id);
    assert!(item_names(&db, order.id).await.is_empty());
    assert_eq!(item_names(&db, other.id).await, ["鉛筆"]);
}

#[tokio::test]
async fn a_hook_can_move_an_existing_child_to_another_parent() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
    let other = insert_order_of_new_customer(&db, "別の注文").await;
    let item = insert_item(&db, order.id, "鉛筆", 0).await;
    let ctx = context(&db, user(ALL), moving(other.id, not_moving_pairs()));

    let changes = order_items::ActiveModel {
        name: Set("ペン".to_string()),
        ..Default::default()
    };
    let saved = ctx
        .repo::<Orders>()
        .has_many(Orders::ITEMS, order.id)
        .update(item.id, changes)
        .await
        .unwrap();

    assert_eq!((saved.id, saved.order_id), (item.id, other.id));
    assert!(item_names(&db, order.id).await.is_empty());
    assert_eq!(item_names(&db, other.id).await, ["ペン"]);
}

#[tokio::test]
async fn a_parent_a_hook_moves_a_child_to_is_checked_like_any_reference() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
    let deleted = insert_order_of_new_customer(&db, "削除済みの注文").await;
    orders::ActiveModel {
        id: Set(deleted.id),
        is_active: Set(false),
        ..Default::default()
    }
    .update(&*db)
    .await
    .unwrap();
    let ctx = context(&db, user(ALL), moving(deleted.id, not_moving_pairs()));

    let res = ctx
        .repo::<Orders>()
        .has_many(Orders::ITEMS, order.id)
        .insert(named_item("鉛筆"))
        .await;

    match res {
        Err(RepoError::Validation(errors)) => {
            let codes: Vec<&str> = errors.0["order_id"].iter().map(|e| e.code).collect();
            assert_eq!(codes, ["invalid_ref"]);
        }
        other => panic!("expected invalid_ref on order_id: {other:?}"),
    }
    assert!(item_names(&db, order.id).await.is_empty());
    assert!(item_names(&db, deleted.id).await.is_empty());
}

#[tokio::test]
async fn a_hook_can_point_a_new_pair_at_another_parent_and_target() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
    let other = insert_order_of_new_customer(&db, "別の注文").await;
    let tag = insert_tag(&db, "a", true).await;
    let other_tag = insert_tag(&db, "b", true).await;
    let ctx = context(
        &db,
        user(ALL),
        moving(
            order.id,
            MovingPairs {
                order: Some(other.id),
                tag: Some(other_tag.id),
            },
        ),
    );

    ctx.repo::<Orders>()
        .belongs_to_many(Orders::TAGS, order.id)
        .attach(vec![tag.id])
        .await
        .unwrap();

    assert_eq!(pairs(&db).await, [(other.id, other_tag.id)]);
}

/// Takes the tag off every item it saves.
struct UntaggingItems;

#[async_trait]
impl Dome for UntaggingItems {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, order_items::Entity>) -> DomeConfig<'_, order_items::Entity> {
        t.conventions()
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut order_items::ActiveModel,
        _mode: WriteMode,
        _before: Option<&order_items::Model>,
    ) -> Result<(), RepoError> {
        am.tag_id = NotSet;
        Ok(())
    }
}

struct TaggedTags;

impl TaggedTags {
    const ITEMS: HasManyOf<Self, UntaggingItems> =
        HasManyOf::new("items", order_items::Column::TagId);
}

#[async_trait]
impl Dome for TaggedTags {
    type Entity = master_tags::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, master_tags::Entity>) -> DomeConfig<'_, master_tags::Entity> {
        t.conventions().association(Self::ITEMS)
    }
}

#[tokio::test]
async fn a_hook_that_unsets_the_key_of_a_new_child_saves_it_without_the_parent() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
    let tag = insert_tag(&db, "a", true).await;
    let mut r = registry();
    r.add(TaggedTags);
    r.add(UntaggingItems);
    let ctx = context(&db, user(ALL), r);

    let item = order_items::ActiveModel {
        order_id: Set(order.id),
        ..named_item("鉛筆")
    };
    let saved = ctx
        .repo::<TaggedTags>()
        .has_many(TaggedTags::ITEMS, tag.id)
        .insert(item)
        .await
        .unwrap();

    assert_eq!(saved.tag_id, None);
    let stored = order_items::Entity::find_by_id(saved.id)
        .one(&*db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (stored.order_id, stored.tag_id),
        (order.id, None),
        "the tag is not set back"
    );
}

/// Moves every note it saves to the customer `to`.
struct MovingNotes {
    to: i64,
}

#[async_trait]
impl Dome for MovingNotes {
    type Entity = customer_notes::Entity;

    crate::common::can_by_user!();

    fn initialize(
        t: DomeConfig<'_, customer_notes::Entity>,
    ) -> DomeConfig<'_, customer_notes::Entity> {
        t.conventions()
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut customer_notes::ActiveModel,
        _mode: WriteMode,
        _before: Option<&customer_notes::Model>,
    ) -> Result<(), RepoError> {
        am.customer_id = Set(Some(self.to));
        Ok(())
    }
}

struct NotedCustomers;

impl NotedCustomers {
    const NOTES: HasManyOf<Self, MovingNotes> =
        HasManyOf::new("notes", customer_notes::Column::CustomerId);
}

#[async_trait]
impl Dome for NotedCustomers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        t.conventions().association(Self::NOTES)
    }
}

#[tokio::test]
async fn nullify_succeeds_when_a_hook_moves_the_child_instead() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let other = insert_customer(&db, "別の顧客", true).await;
    let note = insert_note(&db, customer.id, "メモ").await;
    let mut r = registry();
    r.add(NotedCustomers);
    r.add(MovingNotes { to: other.id });
    let ctx = context(&db, user(ALL), r);

    ctx.repo::<NotedCustomers>()
        .has_many(NotedCustomers::NOTES, customer.id)
        .nullify(note.id)
        .await
        .unwrap();

    let stored = customer_notes::Entity::find_by_id(note.id)
        .one(&*db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.customer_id, Some(other.id));
}

fn created_at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2019, 4, 1, 9, 0, 0).unwrap()
}

fn modified_at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2021, 5, 2, 10, 30, 0).unwrap()
}

/// Sets the columns it is given from `before_save` and logs the save hooks.
#[derive(Default)]
struct Stamping {
    created: Option<DateTime<Utc>>,
    modified: Option<DateTime<Utc>>,
    deactivate: bool,
    log: Log,
}

#[async_trait]
impl Dome for Stamping {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        t.conventions()
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut customers::ActiveModel,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log.push("before_save");
        if let Some(created) = self.created {
            am.created = Set(created);
        }
        if let Some(modified) = self.modified {
            am.modified = Set(modified);
        }
        if self.deactivate {
            am.is_active = Set(false);
        }
        Ok(())
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        _model: &customers::Model,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log.push("after_save");
        Ok(())
    }
}

fn stamping_context(db: &DatabaseConnection, dome: Stamping) -> (Context, Log) {
    let log = dome.log.clone();
    let mut r = registry();
    r.add(dome);
    (context(db, user(ALL), r), log)
}

fn new_customer() -> customers::ActiveModel {
    customers::ActiveModel {
        name: Set("新規".to_string()),
        ..Default::default()
    }
}

fn renamed() -> customers::ActiveModel {
    customers::ActiveModel {
        name: Set("改名".to_string()),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_hook_cannot_write_the_soft_delete_flag() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let (ctx, log) = stamping_context(
        &db,
        Stamping {
            deactivate: true,
            ..Default::default()
        },
    );
    let repo = ctx.repo::<Stamping>();

    assert_managed(repo.insert(new_customer()).await, "is_active");
    assert_managed(repo.update(customer.id, renamed()).await, "is_active");

    let rows = customers::Entity::find().all(&*db).await.unwrap();
    assert_eq!(rows, [customer]);
    assert_eq!(log.take(), ["before_save", "before_save"]);
}

#[tokio::test]
async fn a_creation_time_set_by_a_hook_is_saved_on_insert() {
    let db = db().await;
    let (ctx, log) = stamping_context(
        &db,
        Stamping {
            created: Some(created_at()),
            ..Default::default()
        },
    );

    let saved = ctx.repo::<Stamping>().insert(new_customer()).await.unwrap();

    let stored = customers::Entity::find_by_id(saved.id)
        .one(&*db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.created, created_at());
    assert!(stored.modified > modified_at(), "{}", stored.modified);
    assert_eq!(log.take(), ["before_save", "after_save"]);
}

#[tokio::test]
async fn a_modification_time_set_by_a_hook_is_saved_on_update() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let (ctx, _log) = stamping_context(
        &db,
        Stamping {
            modified: Some(modified_at()),
            ..Default::default()
        },
    );

    ctx.repo::<Stamping>()
        .update(customer.id, renamed())
        .await
        .unwrap();

    let stored = customers::Entity::find_by_id(customer.id)
        .one(&*db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (stored.name.as_str(), stored.created, stored.modified),
        ("改名", past(), modified_at())
    );
}

#[tokio::test]
async fn both_times_set_by_a_hook_are_saved_on_insert_and_update() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let (ctx, _log) = stamping_context(
        &db,
        Stamping {
            created: Some(created_at()),
            modified: Some(modified_at()),
            ..Default::default()
        },
    );
    let repo = ctx.repo::<Stamping>();

    let added = repo.insert(new_customer()).await.unwrap();
    repo.update(customer.id, renamed()).await.unwrap();

    for id in [added.id, customer.id] {
        let stored = customers::Entity::find_by_id(id)
            .one(&*db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (stored.created, stored.modified),
            (created_at(), modified_at())
        );
    }
}

#[tokio::test]
async fn both_times_given_by_the_caller_are_saved_on_insert_and_update() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let (ctx, _log) = stamping_context(&db, Stamping::default());
    let repo = ctx.repo::<Stamping>();
    let times = |am: customers::ActiveModel| customers::ActiveModel {
        created: Set(created_at()),
        modified: Set(modified_at()),
        ..am
    };

    let added = repo.insert(times(new_customer())).await.unwrap();
    assert_eq!(
        (added.created, added.modified),
        (created_at(), modified_at())
    );
    let updated = repo.update(customer.id, times(renamed())).await.unwrap();
    assert_eq!(
        (updated.created, updated.modified),
        (created_at(), modified_at())
    );

    // The time the row already has is no value to write.
    let same = customers::ActiveModel {
        modified: Set(modified_at()),
        name: Set("また変えた".to_string()),
        ..Default::default()
    };
    let updated = repo.update(customer.id, same).await.unwrap();
    assert!(updated.modified > modified_at());
    assert_eq!(updated.created, created_at());
}

/// Every database keeps the same digits, those of the JSON, so that a time shown to a user can be the
/// condition of the next save.
#[tokio::test]
async fn given_times_are_cut_to_microseconds() {
    let db = db().await;
    let exact = DateTime::from_timestamp(1_700_000_000, 123_456_789).unwrap();
    let cut = DateTime::from_timestamp(1_700_000_000, 123_456_000).unwrap();
    let by_caller = customers::ActiveModel {
        created: Set(exact),
        modified: Set(exact),
        ..new_customer()
    };
    let by_hook = Stamping {
        created: Some(exact),
        modified: Some(exact),
        ..Default::default()
    };
    for (dome, am) in [(Stamping::default(), by_caller), (by_hook, new_customer())] {
        let (ctx, _log) = stamping_context(&db, dome);
        let repo = ctx.repo::<Stamping>();
        let added = repo.insert(am.clone()).await.unwrap();
        assert_eq!((added.created, added.modified), (cut, cut));
        assert_eq!(repo.get(added.id).await.unwrap(), added);

        let other = insert_customer(&db, "顧客", true).await;
        let changes = customers::ActiveModel {
            name: Set("改名".to_string()),
            ..am
        };
        let updated = repo.update(other.id, changes).await.unwrap();
        assert_eq!((updated.created, updated.modified), (cut, cut));

        let shown = repo.to_json_one(&updated.into()).await.unwrap();
        let read_at: DateTime<Utc> = shown["modified"].as_str().unwrap().parse().unwrap();
        repo.update_if(
            other.id,
            customers::ActiveModel {
                id: Set(other.id),
                name: Set("もう一度".to_string()),
                ..Default::default()
            },
            customers::Column::Modified.eq(read_at),
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_time_set_by_a_hook_replaces_the_one_of_the_caller() {
    let db = db().await;
    let (ctx, _log) = stamping_context(
        &db,
        Stamping {
            modified: Some(modified_at()),
            ..Default::default()
        },
    );

    let added = ctx
        .repo::<Stamping>()
        .insert(customers::ActiveModel {
            created: Set(created_at()),
            modified: Set(created_at()),
            ..new_customer()
        })
        .await
        .unwrap();

    assert_eq!(
        (added.created, added.modified),
        (created_at(), modified_at())
    );
}

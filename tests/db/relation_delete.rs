//! Deleting a parent: `delete` and `purge` neither look for nor change the children and join rows.
//! The caller cleans them up first, in the same transaction, and a foreign key constraint of the
//! database is reported as `Restricted`.

use crate::common::Conventions;
use crate::common::PlainDome;
use std::sync::{Arc, Mutex};

use cakedome::Context;
use cakedome::association::{HasManyOf, HasOneOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::policy::Action;
use cakedome::repo::{FindOptions, FindQuery, RepoError};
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
use crate::support::{
    Log, context, create_table, db, insert_customer, insert_tag, past, raw_customer, user,
};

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

impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }
}

/// Items: `row_access(View)` hides "secret", `before_find` hides "other_tenant", `before_delete`
/// refuses "locked", and after the next delete of an item, `after_delete` moves the item
/// `moving.0` to the order `moving.1`.
struct Items {
    moving: Arc<Mutex<Option<(i64, i64)>>>,
}

#[async_trait]
impl Dome for Items {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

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

    async fn row_access(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::View => Condition::all().add(order_items::Column::Name.ne("secret")),
            _ => Condition::all(),
        })
    }
}

/// A new pair gets the position 0 unless one is sent.
struct OrderTags;

#[async_trait]
impl Dome for OrderTags {
    type Entity = setting_order_tags::Entity;

    crate::common::can_by_user!();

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
}

type Tags = PlainDome<master_tags::Entity>;
type Notes = PlainDome<customer_notes::Entity>;
type Billings = PlainDome<customer_billings::Entity>;

/// Customers (soft delete): notes (nullable foreign key) and the billing address (hasOne, NOT NULL
/// foreign key).
struct Customers;

impl Customers {
    const NOTES: HasManyOf<Self, Notes> =
        HasManyOf::new("notes", customer_notes::Column::CustomerId);
    const BILLING: HasOneOf<Self, Billings> =
        HasOneOf::new("billing", customer_billings::Column::CustomerId);
}

impl Dome for Customers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.conventions()
            .association(Self::NOTES)
            .association(Self::BILLING)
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

fn delete_context(db: &DatabaseConnection, patterns: &[&str]) -> Setup {
    let changes = Log::default();
    let moving = Arc::default();
    let mut r = crate::common::registry();
    r.add(Orders);
    r.add(Items {
        moving: Arc::clone(&moving),
    })
    .conventions();
    r.add(OrderTags).conventions();
    r.add(Tags::new()).conventions();
    r.add(Customers);
    r.add(Notes::new()).conventions();
    r.add(Billings::new()).conventions();
    r.observe(Changes(changes.clone()));
    r.verify();
    Setup {
        ctx: context(db, user(patterns), r),
        changes,
        moving,
    }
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

fn is_db_error<T: std::fmt::Debug>(result: &Result<T, RepoError>, text: &str) -> bool {
    matches!(result, Err(RepoError::Db(DbErr::Custom(m))) if m.contains(text))
}

/// Deletes the order after deleting its items and detaching its tags, in one transaction.
async fn delete_order_with_children(ctx: &Context, id: i64) -> Result<(), RepoError> {
    let tx = ctx.begin().await?;
    let orders = tx.repo::<Orders>();
    orders.has_many(Orders::ITEMS, id).delete_all().await?;
    orders
        .belongs_to_many(Orders::TAGS, id)
        .detach_all()
        .await?;
    orders.delete(id).await?;
    tx.commit().await?;
    Ok(())
}

// ---- a direct delete ----

#[tokio::test]
async fn a_direct_delete_leaves_the_children_and_the_join_rows() {
    let db = db().await;
    let mut orders_left = Vec::new();
    let mut items = Vec::new();
    for name in ["shown", "secret", "other_tenant"] {
        let order = insert_order(&db, name).await;
        items.push(insert_item(&db, order.id, name, true).await);
        items.push(insert_item(&db, order.id, "gone", false).await);
        orders_left.push(order);
    }
    let with_tag = insert_order(&db, "タグあり").await;
    let tag = insert_tag(&db, "t", true).await;
    insert_pair(&db, with_tag.id, tag.id, "n").await;
    let customer = insert_customer(&db, "顧客", true).await;
    let billing = insert_billing(&db, customer.id).await;
    let note = insert_note(&db, customer.id, "memo").await;
    let s = delete_context(&db, ALL);
    let (orders, customers) = (s.ctx.repo::<Orders>(), s.ctx.repo::<Customers>());

    for order in &orders_left {
        orders.delete(order.id).await.unwrap();
        assert!(!raw_order(&db, order.id).await.is_active);
        orders.purge(order.id).await.unwrap();
    }
    orders.purge(with_tag.id).await.unwrap();
    customers.delete(customer.id).await.unwrap();
    customers.purge(customer.id).await.unwrap();

    assert!(orders::Entity::find().all(&*db).await.unwrap().is_empty());
    assert_eq!(raw_customer(&db, customer.id).await, None);
    let mut left = Vec::new();
    for order in &orders_left {
        left.extend(items_of(&db, order.id).await);
    }
    assert_eq!(left, items);
    assert_eq!(pairs_of(&db, with_tag.id).await.len(), 1);
    assert_eq!(billings_of(&db).await, [billing]);
    assert_eq!(notes_of(&db).await, [note]);
    let mut changes = s.changes.take();
    changes.dedup();
    assert_eq!(changes, ["orders:delete", "customers:delete"]);
}

// ---- a foreign key constraint of the database ----

mod albums {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "albums")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub is_active: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// `album_id` has a foreign key constraint without `ON DELETE`.
mod photos {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "photos")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub album_id: i64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::albums::Entity",
            from = "Column::AlbumId",
            to = "super::albums::Column::Id"
        )]
        Album,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

/// Logs its delete hooks.
struct Albums {
    log: Log,
}

#[async_trait]
impl Dome for Albums {
    type Entity = albums::Entity;

    crate::common::can_by_user!();

    async fn before_delete(&self, _ctx: &Context, _model: &albums::Model) -> Result<(), RepoError> {
        self.log.push("before_delete");
        Ok(())
    }

    async fn after_delete(&self, _ctx: &Context, _model: &albums::Model) -> Result<(), RepoError> {
        self.log.push("after_delete");
        Ok(())
    }
}

type Photos = PlainDome<photos::Entity>;

/// An album with one photo, both active.
async fn album_with_a_photo(db: &DatabaseConnection) -> (albums::Model, photos::Model) {
    create_table(db, albums::Entity).await;
    create_table(db, photos::Entity).await;
    let album = albums::ActiveModel {
        is_active: Set(true),
        ..Default::default()
    };
    let album = album.insert(db).await.unwrap();
    let photo = photos::ActiveModel {
        album_id: Set(album.id),
        ..Default::default()
    };
    let photo = photo.insert(db).await.unwrap();
    (album, photo)
}

/// No association is registered: only the database knows that photos refer to albums.
fn albums_context(db: &DatabaseConnection, soft_delete: bool) -> (Context, Log) {
    let log = Log::default();
    let mut r = crate::common::registry();
    let albums = r.add(Albums { log: log.clone() });
    if soft_delete {
        albums.soft_delete(albums::Column::IsActive);
    }
    r.add(Photos::new());
    r.verify();
    (context(db, user(&["entity.*"]), r), log)
}

#[tokio::test]
async fn a_physical_delete_stopped_by_a_foreign_key_constraint_is_restricted() {
    let db = db().await;
    let (album, photo) = album_with_a_photo(&db).await;
    let (hard, hard_log) = albums_context(&db, false);
    let (soft, soft_log) = albums_context(&db, true);

    for res in [
        hard.repo::<Albums>().delete(album.id).await,
        hard.repo::<Albums>().purge(album.id).await,
        soft.repo::<Albums>().purge(album.id).await,
    ] {
        assert!(matches!(res, Err(RepoError::Restricted)), "{res:?}");
    }
    assert_eq!(hard_log.take(), ["before_delete", "before_delete"]);
    assert_eq!(soft_log.take(), ["before_delete"]);
    assert_eq!(albums::Entity::find().all(&*db).await.unwrap(), [album]);
    assert_eq!(
        photos::Entity::find().all(&*db).await.unwrap(),
        std::slice::from_ref(&photo)
    );

    hard.repo::<Photos>().delete(photo.id).await.unwrap();
    hard.repo::<Albums>().delete(photo.album_id).await.unwrap();
    assert!(albums::Entity::find().all(&*db).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_soft_delete_is_not_stopped_by_a_foreign_key_constraint() {
    let db = db().await;
    let (album, photo) = album_with_a_photo(&db).await;
    let (ctx, log) = albums_context(&db, true);

    ctx.repo::<Albums>().delete(album.id).await.unwrap();

    assert_eq!(log.take(), ["before_delete", "after_delete"]);
    let left = albums::Entity::find().all(&*db).await.unwrap();
    assert_eq!(
        left.iter().map(|a| a.is_active).collect::<Vec<_>>(),
        [false]
    );
    assert_eq!(photos::Entity::find().all(&*db).await.unwrap(), [photo]);
}

#[tokio::test]
async fn a_save_stopped_by_a_foreign_key_constraint_is_a_db_error() {
    let db = db().await;
    let (album, _) = album_with_a_photo(&db).await;
    let (ctx, _) = albums_context(&db, false);

    let res = ctx
        .repo::<Photos>()
        .insert(photos::ActiveModel {
            album_id: Set(album.id + 1),
            ..Default::default()
        })
        .await;

    assert!(matches!(res, Err(RepoError::Db(_))), "{res:?}");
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

    let res = s
        .ctx
        .repo::<Customers>()
        .has_one(Customers::BILLING, customer.id)
        .nullify()
        .await;
    assert_eq!(codes(res), [("billing".to_string(), "required")]);
    assert_eq!(billings_of(&db).await.len(), 1);

    let tx = s.ctx.begin().await.unwrap();
    let customers = tx.repo::<Customers>();
    customers
        .has_one(Customers::BILLING, customer.id)
        .delete()
        .await
        .unwrap();
    let notes = customers.has_many(Customers::NOTES, customer.id);
    notes.nullify(note.id).await.unwrap();
    notes.nullify(pinned.id).await.unwrap();
    customers.delete(customer.id).await.unwrap();
    tx.commit().await.unwrap();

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

    let res: Result<(), RepoError> = async {
        let tx = s.ctx.begin().await?;
        let orders = tx.repo::<Orders>();
        let items = orders.has_many(Orders::ITEMS, order.id);
        items.delete(a.id).await?;
        items.delete(locked.id).await?;
        orders.delete(order.id).await?;
        tx.commit().await?;
        Ok(())
    }
    .await;

    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    assert_eq!(raw_order(&db, order.id).await, order);
    assert_eq!(items_of(&db, order.id).await, [a, locked]);
}

#[tokio::test]
async fn dropping_the_transaction_restores_the_children_and_the_parent() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let a = insert_item(&db, order.id, "a", true).await;
    let tag = insert_tag(&db, "t", true).await;
    insert_pair(&db, order.id, tag.id, "n").await;
    let pairs = pairs_of(&db, order.id).await;
    let s = delete_context(&db, ALL);

    let tx = s.ctx.begin().await.unwrap();
    let orders = tx.repo::<Orders>();
    orders
        .has_many(Orders::ITEMS, order.id)
        .delete_all()
        .await
        .unwrap();
    orders.delete(order.id).await.unwrap();
    drop(tx);
    assert_eq!(raw_order(&db, order.id).await, order);
    assert_eq!(items_of(&db, order.id).await, std::slice::from_ref(&a));

    let tx = s.ctx.begin().await.unwrap();
    let orders = tx.repo::<Orders>();
    orders
        .has_many(Orders::ITEMS, order.id)
        .delete_all()
        .await
        .unwrap();
    orders
        .belongs_to_many(Orders::TAGS, order.id)
        .detach_all()
        .await
        .unwrap();
    drop(tx);
    assert_eq!(raw_order(&db, order.id).await, order);
    assert_eq!(items_of(&db, order.id).await, [a]);
    assert_eq!(pairs_of(&db, order.id).await, pairs);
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

//! Association deletes check that each row still belongs to the parent on the row they lock for
//! the delete, without another read, and do not read the whole set again at the end: rows a hook
//! adds are the app's.

use crate::common::Conventions;
use crate::common::PlainDome;
use std::sync::{Arc, Mutex};

use cakedome::Context;
use cakedome::association::{HasManyOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder,
};

use crate::common::registry;
use crate::entities::{customer_notes, customers, master_tags, orders, setting_order_tags};
use crate::relation_edit::{insert_order, record_sql};
use crate::support::{context, db, insert_customer, insert_tag, past, user};

const ALL: &[&str] = &["entity.*"];

type Tags = PlainDome<master_tags::Entity>;

/// Side effects of the delete hooks, set by a test and used once.
#[derive(Clone, Default)]
struct Hooks {
    /// After the next delete of a note, adds a note to the customer.
    add_note: Arc<Mutex<Option<i64>>>,
    /// After the next delete of a note, deletes the note.
    delete_note: Arc<Mutex<Option<i64>>>,
    /// After the next delete of a pair, links the order `.0` to the tag `.1`.
    link: Arc<Mutex<Option<(i64, i64)>>>,
    /// After the next delete of a pair, points the pair `.0` at the tag `.1`.
    retarget: Arc<Mutex<Option<(i64, i64)>>>,
}

fn once<T>(slot: &Mutex<Option<T>>) -> Option<T> {
    slot.lock().unwrap().take()
}

struct Notes(Hooks);

#[async_trait]
impl Dome for Notes {
    type Entity = customer_notes::Entity;

    crate::common::can_by_user!();

    fn initialize(
        t: DomeConfig<'_, customer_notes::Entity>,
    ) -> DomeConfig<'_, customer_notes::Entity> {
        t.conventions()
    }

    async fn after_delete(
        &self,
        ctx: &Context,
        _model: &customer_notes::Model,
    ) -> Result<(), RepoError> {
        if let Some(customer) = once(&self.0.add_note) {
            ctx.repo::<Notes>()
                .insert(customer_notes::ActiveModel {
                    customer_id: Set(Some(customer)),
                    body: Set("追加".to_string()),
                    ..Default::default()
                })
                .await?;
        }
        if let Some(note) = once(&self.0.delete_note) {
            ctx.repo::<Notes>().delete(note).await?;
        }
        Ok(())
    }
}

struct Customers;

impl Customers {
    const NOTES: HasManyOf<Self, Notes> =
        HasManyOf::new("notes", customer_notes::Column::CustomerId);
}

#[async_trait]
impl Dome for Customers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        t.conventions().association(Self::NOTES)
    }
}

struct Links(Hooks);

#[async_trait]
impl Dome for Links {
    type Entity = setting_order_tags::Entity;

    crate::common::can_by_user!();

    fn initialize(
        t: DomeConfig<'_, setting_order_tags::Entity>,
    ) -> DomeConfig<'_, setting_order_tags::Entity> {
        t.conventions()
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

    async fn after_delete(
        &self,
        ctx: &Context,
        _model: &setting_order_tags::Model,
    ) -> Result<(), RepoError> {
        if let Some((order, tag)) = once(&self.0.link) {
            ctx.repo::<Links>()
                .insert(setting_order_tags::ActiveModel {
                    order_id: Set(order),
                    tag_id: Set(tag),
                    ..Default::default()
                })
                .await?;
        }
        if let Some((pair, tag)) = once(&self.0.retarget) {
            ctx.repo::<Links>()
                .update(
                    pair,
                    setting_order_tags::ActiveModel {
                        tag_id: Set(tag),
                        ..Default::default()
                    },
                )
                .await?;
        }
        Ok(())
    }
}

struct Orders;

impl Orders {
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

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions().association(Self::TAGS)
    }
}

fn hooked_context(db: &DatabaseConnection) -> (Context, Hooks) {
    let hooks = Hooks::default();
    let mut r = registry();
    r.add(Customers);
    r.add(Notes(hooks.clone()));
    r.add(Orders);
    r.add(Links(hooks.clone()));
    r.add(Tags::new()).conventions();
    r.verify();
    (context(db, user(ALL), r), hooks)
}

async fn insert_note(db: &DatabaseConnection, customer: i64, body: &str) -> customer_notes::Model {
    customer_notes::ActiveModel {
        customer_id: Set(Some(customer)),
        body: Set(body.to_string()),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn notes_of(db: &DatabaseConnection, customer: i64) -> Vec<String> {
    customer_notes::Entity::find()
        .filter(customer_notes::Column::CustomerId.eq(customer))
        .order_by_asc(customer_notes::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|note| note.body)
        .collect()
}

async fn insert_link(db: &DatabaseConnection, order: i64, tag: i64) -> setting_order_tags::Model {
    setting_order_tags::ActiveModel {
        order_id: Set(order),
        tag_id: Set(tag),
        seq: Set(0),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn tags_of(db: &DatabaseConnection, order: i64) -> Vec<i64> {
    setting_order_tags::Entity::find()
        .filter(setting_order_tags::Column::OrderId.eq(order))
        .order_by_asc(setting_order_tags::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|link| link.tag_id)
        .collect()
}

fn is_db_error<T: std::fmt::Debug>(res: &Result<T, RepoError>, text: &str) -> bool {
    matches!(res, Err(RepoError::Db(e)) if e.to_string().contains(text))
}

/// The SELECT statements that name `table`.
fn selects_of(sql: &[String], table: &str) -> usize {
    sql.iter()
        .filter(|q| q.trim_start().starts_with("SELECT") && q.contains(table))
        .count()
}

#[tokio::test]
async fn delete_all_reads_each_child_once() {
    let mut db = db().await;
    let one = insert_customer(&db, "1件", true).await;
    let three = insert_customer(&db, "3件", true).await;
    insert_note(&db, one.id, "a").await;
    for body in ["a", "b", "c"] {
        insert_note(&db, three.id, body).await;
    }
    let sql = record_sql(&mut db);
    let (ctx, _) = hooked_context(&db);
    let repo = ctx.repo::<Customers>();

    repo.has_many(Customers::NOTES, one.id)
        .delete_all()
        .await
        .unwrap();
    let for_one = selects_of(&sql.take(), "customer_notes");
    repo.has_many(Customers::NOTES, three.id)
        .delete_all()
        .await
        .unwrap();
    let for_three = selects_of(&sql.take(), "customer_notes");

    assert_eq!(for_three - for_one, 2, "{for_one} and {for_three}");
    assert!(notes_of(&db, three.id).await.is_empty());
}

#[tokio::test]
async fn detaching_reads_each_pair_once() {
    let mut db = db().await;
    let tags = [
        insert_tag(&db, "t1", true).await.id,
        insert_tag(&db, "t2", true).await.id,
        insert_tag(&db, "t3", true).await.id,
    ];
    let mut orders = Vec::new();
    for count in [1, 3, 1, 3, 1, 3] {
        let order = insert_order(&db, "注文").await;
        for &tag in &tags[..count] {
            insert_link(&db, order.id, tag).await;
        }
        orders.push(order.id);
    }
    let sql = record_sql(&mut db);
    let (ctx, _) = hooked_context(&db);
    let repo = ctx.repo::<Orders>();

    let mut counts = Vec::new();
    for (index, &order) in orders.iter().enumerate() {
        let links = repo.belongs_to_many(Orders::TAGS, order);
        match index / 2 {
            0 => links.detach(tags.to_vec()).await.unwrap(),
            1 => links.detach_all().await.unwrap(),
            _ => links.sync(Vec::new()).await.unwrap(),
        }
        counts.push(selects_of(&sql.take(), "setting_order_tags"));
    }
    for &order in &orders {
        assert!(tags_of(&db, order).await.is_empty(), "{order}");
    }

    for (operation, pair) in ["detach", "detach_all", "sync"]
        .iter()
        .zip(counts.chunks(2))
    {
        assert_eq!(pair[1] - pair[0], 2, "{operation}: {pair:?}");
    }
}

#[tokio::test]
async fn nullify_reads_the_child_as_often_as_an_update() {
    let mut db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let updated = insert_note(&db, customer.id, "更新").await;
    let nullified = insert_note(&db, customer.id, "切り離し").await;
    let sql = record_sql(&mut db);
    let (ctx, _) = hooked_context(&db);
    let notes = ctx
        .repo::<Customers>()
        .has_many(Customers::NOTES, customer.id);

    notes
        .update(
            updated.id,
            customer_notes::ActiveModel {
                body: Set("変更".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let for_update = selects_of(&sql.take(), "customer_notes");
    notes.nullify(nullified.id).await.unwrap();
    let for_nullify = selects_of(&sql.take(), "customer_notes");

    assert_eq!(for_nullify, for_update);
    assert_eq!(notes_of(&db, customer.id).await, ["変更"]);
}

#[tokio::test]
async fn a_child_a_hook_deleted_before_its_turn_makes_delete_all_not_found() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    insert_note(&db, customer.id, "a").await;
    let b = insert_note(&db, customer.id, "b").await;
    let (ctx, hooks) = hooked_context(&db);
    *hooks.delete_note.lock().unwrap() = Some(b.id);

    let res = ctx
        .repo::<Customers>()
        .has_many(Customers::NOTES, customer.id)
        .delete_all()
        .await;

    assert!(matches!(res, Err(RepoError::NotFound)), "{res:?}");
    assert_eq!(notes_of(&db, customer.id).await, ["a", "b"]);
}

#[tokio::test]
async fn a_child_a_hook_adds_does_not_fail_delete_all() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    insert_note(&db, customer.id, "a").await;
    let (ctx, hooks) = hooked_context(&db);
    *hooks.add_note.lock().unwrap() = Some(customer.id);

    ctx.repo::<Customers>()
        .has_many(Customers::NOTES, customer.id)
        .delete_all()
        .await
        .unwrap();

    assert_eq!(notes_of(&db, customer.id).await, ["追加"]);
}

#[tokio::test]
async fn a_pair_a_hook_adds_does_not_fail_the_sync() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let t1 = insert_tag(&db, "t1", true).await;
    let t2 = insert_tag(&db, "t2", true).await;
    insert_link(&db, order.id, t1.id).await;
    let (ctx, hooks) = hooked_context(&db);
    *hooks.link.lock().unwrap() = Some((order.id, t2.id));

    ctx.repo::<Orders>()
        .belongs_to_many(Orders::TAGS, order.id)
        .sync(Vec::new())
        .await
        .unwrap();

    assert_eq!(tags_of(&db, order.id).await, [t2.id]);
}

#[tokio::test]
async fn a_hook_that_retargets_the_next_pair_fails_detach_and_sync() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let t1 = insert_tag(&db, "t1", true).await;
    let t2 = insert_tag(&db, "t2", true).await;
    let t3 = insert_tag(&db, "t3", true).await;
    insert_link(&db, order.id, t1.id).await;
    let p2 = insert_link(&db, order.id, t2.id).await;
    let (ctx, hooks) = hooked_context(&db);
    let links = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);

    *hooks.retarget.lock().unwrap() = Some((p2.id, t3.id));
    let detached = links.detach(vec![t1.id, t2.id]).await;
    *hooks.retarget.lock().unwrap() = Some((p2.id, t3.id));
    let synced = links.sync(Vec::new()).await;

    for res in [detached, synced] {
        assert!(is_db_error(&res, "left the association"), "{res:?}");
    }
    assert_eq!(tags_of(&db, order.id).await, [t1.id, t2.id]);
}

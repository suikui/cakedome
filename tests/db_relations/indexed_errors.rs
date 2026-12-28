//! `attach`, `detach` and `sync` report an error of an input with its position in the ids the
//! caller passed and, for a join row, the column; the app builds the screen's field names.

use crate::common::Conventions;
use crate::common::PlainDome;

use cakedome::Context;
use cakedome::association::ManyToManyOf;
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::repo::RepoError;
use cakedome::validate::ValidationInput;
use sea_orm::ActiveValue::Set;
use sea_orm::DatabaseConnection;
use sea_orm::prelude::async_trait::async_trait;

use crate::common::registry;
use crate::entities::{customer_notes, master_tags, orders, setting_order_tags};
use crate::relation_edit::insert_pair;
use crate::support::{
    InputErrors, context, db, fail_a_statement, in_transaction, indexed,
    insert_order_of_new_customer, insert_tag, note_bodies, pairs_of, system_context, user,
};

struct Orders;

impl Orders {
    const TAGS: ManyToManyOf<Self, CheckedLinks, Tags> = ManyToManyOf::new(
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

/// Join rows; a new pair gets the position 0, and a row linking the tag `refused` needs a note.
struct CheckedLinks {
    refused: i64,
}

#[async_trait]
impl Dome for CheckedLinks {
    type Entity = setting_order_tags::Entity;

    crate::common::can_by_user!();

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut setting_order_tags::ActiveModel,
        mode: WriteMode,
        _before: Option<&setting_order_tags::Model>,
    ) -> Result<(), RepoError> {
        if mode == WriteMode::Add && am.seq.is_not_set() {
            am.seq = Set(0);
        }
        Ok(())
    }

    async fn validate(
        &self,
        input: &ValidationInput<'_, setting_order_tags::Entity>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        if input.after.tag_id == Set(self.refused) {
            errors.add("note", "required", "メモが必要");
        }
        Ok(())
    }
}

type Tags = PlainDome<master_tags::Entity>;

const ALL: &[&str] = &[
    "entity.orders.*",
    "entity.setting_order_tags.*",
    "entity.master_tags.*",
];

fn links_context(db: &DatabaseConnection, refused: i64) -> Context {
    let mut r = registry();
    r.add(Orders);
    r.add(CheckedLinks { refused }).conventions();
    r.add(Tags::new()).conventions();
    r.verify();
    context(db, user(ALL), r)
}

fn errors(list: &[(usize, Option<&str>, &'static str)]) -> InputErrors {
    list.iter()
        .map(|(index, field, code)| (*index, field.map(str::to_string), *code))
        .collect()
}

#[tokio::test]
async fn attach_reports_an_input_by_its_position_counting_the_linked_ones() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
    let linked = insert_tag(&db, "linked", true).await;
    let free = insert_tag(&db, "free", true).await;
    insert_pair(&db, order.id, linked.id, "memo").await;
    let ctx = links_context(&db, 0);
    let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);

    let res = tags
        .attach(vec![linked.id, 9_998, free.id, free.id, 9_999, 9_998])
        .await;

    assert_eq!(
        indexed(res),
        (
            "tags",
            errors(&[(1, None, "invalid_ref"), (4, None, "invalid_ref"),])
        )
    );
    assert_eq!(pairs_of(&db, order.id).await.len(), 1);
}

#[tokio::test]
async fn a_join_row_error_keeps_the_position_and_the_column() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
    let linked = insert_tag(&db, "linked", true).await;
    let free = insert_tag(&db, "free", true).await;
    let refused = insert_tag(&db, "refused", true).await;
    insert_pair(&db, order.id, linked.id, "memo").await;
    let ctx = links_context(&db, refused.id);
    let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);

    let attached = tags
        .attach(vec![linked.id, free.id, refused.id, refused.id])
        .await;
    let synced = tags.sync(vec![refused.id, linked.id]).await;

    assert_eq!(
        indexed(attached),
        ("tags", errors(&[(2, Some("note"), "required")]))
    );
    assert_eq!(
        indexed(synced),
        ("tags", errors(&[(0, Some("note"), "required")]))
    );
    let tag_ids: Vec<i64> = pairs_of(&db, order.id)
        .await
        .into_iter()
        .map(|(tag, _, _)| tag)
        .collect();
    assert_eq!(tag_ids, [linked.id], "both operations are rolled back");
}

#[tokio::test]
async fn sync_reports_a_repeated_input_once_by_its_first_position() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
    let linked = insert_tag(&db, "linked", true).await;
    insert_pair(&db, order.id, linked.id, "memo").await;
    let ctx = links_context(&db, 0);
    let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);

    assert_eq!(
        indexed(tags.sync(vec![linked.id, 9_999, linked.id, 9_999]).await),
        ("tags", errors(&[(1, None, "invalid_ref")]))
    );
    assert_eq!(pairs_of(&db, order.id).await.len(), 1);
}

/// Orders with tags whose join rows each write a note.
struct NotedOrders;

impl NotedOrders {
    const TAGS: ManyToManyOf<Self, NotedLinks, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

impl Dome for NotedOrders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::TAGS)
    }
}

/// Writes the `note` of the join row to the notes, and refuses the note "bad" itself. With the note
/// "links" it links a missing tag instead, and with "silent" it refuses the row without an error.
struct NotedLinks;

#[async_trait]
impl Dome for NotedLinks {
    type Entity = setting_order_tags::Entity;

    crate::common::can_by_user!();

    async fn before_save(
        &self,
        ctx: &Context,
        am: &mut setting_order_tags::ActiveModel,
        _mode: WriteMode,
        _before: Option<&setting_order_tags::Model>,
    ) -> Result<(), RepoError> {
        let note = am.note.try_as_ref().cloned().flatten().unwrap_or_default();
        if note == "silent" {
            return Err(RepoError::Validation(FieldErrors::default()));
        }
        if note == "broken" {
            fail_a_statement(ctx).await;
            let mut errors = FieldErrors::default();
            errors.add("note", "broken", "a statement failed");
            return Err(RepoError::Validation(errors));
        }
        if note == "links" {
            ctx.repo::<NotedOrders>()
                .belongs_to_many(NotedOrders::TAGS, *am.order_id.as_ref())
                .attach(vec![9_999])
                .await?;
        }
        if note != "bad" {
            let note = customer_notes::ActiveModel {
                body: Set(note),
                ..Default::default()
            };
            ctx.repo::<Notes>().insert(note).await?;
        }
        Ok(())
    }

    async fn validate(
        &self,
        input: &ValidationInput<'_, setting_order_tags::Entity>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        if input.after.note == Set(Some("bad".to_string())) {
            errors.add("note", "bad", "refused by the join row");
        }
        Ok(())
    }
}

/// Refuses the body "refused".
struct Notes;

#[async_trait]
impl Dome for Notes {
    type Entity = customer_notes::Entity;

    crate::common::can_by_user!();

    async fn validate(
        &self,
        input: &ValidationInput<'_, customer_notes::Entity>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        if input.after.body == Set("refused".to_string()) {
            errors.add("body", "refused", "refused by the note");
        }
        Ok(())
    }
}

/// The rows after it are tried too, unless a statement failed.
#[tokio::test]
async fn an_error_of_a_save_in_a_hook_is_reported_with_those_of_the_other_rows() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
    let mut tags = Vec::new();
    for code in ["a", "b", "c", "d"] {
        tags.push(insert_tag(&db, code, true).await.id);
    }
    insert_pair(&db, order.id, tags[2], "memo").await;
    let mut r = registry();
    r.add(NotedOrders);
    r.add(NotedLinks).conventions();
    r.add(Tags::new()).conventions();
    r.add(Notes).conventions();
    r.verify();
    let ctx = system_context(&db, r);
    let noted = |notes: [&str; 4]| -> Vec<_> {
        let link = |note: &str| setting_order_tags::ActiveModel {
            note: Set(Some(note.to_string())),
            ..Default::default()
        };
        tags.iter().copied().zip(notes.map(link)).collect()
    };

    // The third pair exists already and is updated.
    for (notes, want) in [
        (
            ["fine", "refused", "fine", "fine"],
            vec![(1, Some("body"), "refused")],
        ),
        (
            ["fine", "fine", "refused", "fine"],
            vec![(2, Some("body"), "refused")],
        ),
        (
            ["fine", "fine", "fine", "refused"],
            vec![(3, Some("body"), "refused")],
        ),
        (
            ["bad", "refused", "bad", "refused"],
            vec![
                (0, Some("note"), "bad"),
                (1, Some("body"), "refused"),
                (2, Some("note"), "bad"),
                (3, Some("body"), "refused"),
            ],
        ),
        (
            ["bad", "broken", "bad", "fine"],
            vec![(0, Some("note"), "bad"), (1, Some("note"), "broken")],
        ),
        (
            ["bad", "fine", "bad", "fine"],
            vec![(0, Some("note"), "bad"), (2, Some("note"), "bad")],
        ),
        (
            ["bad", "links", "bad", "fine"],
            vec![
                (0, Some("note"), "bad"),
                (1, None, "invalid_ref"),
                (2, Some("note"), "bad"),
            ],
        ),
        (["fine", "silent", "fine", "fine"], vec![]),
        (["fine", "fine", "silent", "fine"], vec![]),
        (
            ["silent", "fine", "fine", "bad"],
            vec![(3, Some("note"), "bad")],
        ),
    ] {
        let want = ("tags", errors(&want));
        for sync in [false, true] {
            let refused = in_transaction(&ctx, async |tx| {
                let orders = tx.repo::<NotedOrders>();
                let links = orders.belongs_to_many(NotedOrders::TAGS, order.id);
                match sync {
                    true => links.sync_with(noted(notes)).await,
                    false => links.attach_with(noted(notes)).await,
                }
            });
            assert_eq!(indexed(refused.await), want, "sync: {sync}, {notes:?}");
        }
    }
    assert_eq!(pairs_of(&db, order.id).await.len(), 1);
    assert!(note_bodies(&db).await.is_empty(), "all rolled back");
}

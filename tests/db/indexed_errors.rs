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
use crate::entities::{master_tags, orders, setting_order_tags};
use crate::relation_edit::{InputErrors, indexed, insert_order, insert_pair, pairs_of};
use crate::support::{context, db, insert_tag, user};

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

    fn validate(
        &self,
        input: &ValidationInput<'_, setting_order_tags::Entity>,
        errors: &mut FieldErrors,
    ) {
        if input.after.tag_id == Set(self.refused) {
            errors.add("note", "required", "メモが必要");
        }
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
    let order = insert_order(&db, "注文").await;
    let linked = insert_tag(&db, "linked", true).await;
    let free = insert_tag(&db, "free", true).await;
    let off = insert_tag(&db, "off", false).await;
    insert_pair(&db, order.id, linked.id, "memo").await;
    let ctx = links_context(&db, 0);
    let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);

    let res = tags
        .attach(vec![linked.id, off.id, free.id, free.id, off.id + 100])
        .await;

    assert_eq!(
        indexed(res),
        (
            "tags",
            errors(&[
                (1, None, "invalid_ref"),
                (3, None, "duplicate"),
                (4, None, "invalid_ref"),
            ])
        )
    );
    assert_eq!(pairs_of(&db, order.id).await.len(), 1);
}

#[tokio::test]
async fn a_join_row_error_keeps_the_position_and_the_column() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let linked = insert_tag(&db, "linked", true).await;
    let free = insert_tag(&db, "free", true).await;
    let refused = insert_tag(&db, "refused", true).await;
    insert_pair(&db, order.id, linked.id, "memo").await;
    let ctx = links_context(&db, refused.id);
    let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);

    let attached = tags.attach(vec![linked.id, free.id, refused.id]).await;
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
async fn sync_and_detach_report_inputs_by_their_position() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let linked = insert_tag(&db, "linked", true).await;
    let off = insert_tag(&db, "off", false).await;
    insert_pair(&db, order.id, linked.id, "memo").await;
    let ctx = links_context(&db, 0);
    let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);

    assert_eq!(
        indexed(tags.sync(vec![linked.id, off.id, linked.id]).await),
        (
            "tags",
            errors(&[(1, None, "invalid_ref"), (2, None, "duplicate")])
        )
    );
    assert_eq!(
        indexed(tags.detach(vec![linked.id, linked.id]).await),
        ("tags", errors(&[(1, None, "duplicate")]))
    );
    assert_eq!(pairs_of(&db, order.id).await.len(), 1);
}

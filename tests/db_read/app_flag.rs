//! A flag that marks a row as in use is an ordinary column: what it means is up to the hooks and
//! `can` of the application.

use crate::common::{Conventions, PlainDome, allowed, registry};
use crate::entities::{master_tags, order_items, orders, setting_order_tags};
use crate::support::{
    context, db, indexed, insert_order_of_new_customer, insert_tag, pairs_of, user,
};

use cakedome::Context;
use cakedome::association::{BelongsToOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::policy::Action;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait};

/// Tags are deactivated and never deleted.
struct Tags;

#[async_trait]
impl Dome for Tags {
    type Entity = master_tags::Entity;

    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        Ok(action != Action::Delete && allowed::<Self>(ctx, action))
    }
}

async fn refuse_inactive(ctx: &Context, tag: i64) -> Result<(), RepoError> {
    let inactive = ctx
        .repo::<Tags>()
        .find()
        .filter(master_tags::Column::Id.eq(tag))
        .filter(master_tags::Column::IsActive.eq(false))
        .count()
        .await?;
    if inactive == 0 {
        return Ok(());
    }
    let mut errors = FieldErrors::default();
    errors.add("tag_id", "inactive", "This tag is no longer in use");
    Err(RepoError::Validation(errors))
}

struct Items;

impl Items {
    const TAG: BelongsToOf<Self, Tags> = BelongsToOf::new("tag", order_items::Column::TagId);
}

#[async_trait]
impl Dome for Items {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, order_items::Entity>) -> DomeConfig<'_, order_items::Entity> {
        e.conventions().association(Self::TAG)
    }

    async fn before_save(
        &self,
        ctx: &Context,
        am: &mut order_items::ActiveModel,
        _mode: WriteMode,
        before: Option<&order_items::Model>,
    ) -> Result<(), RepoError> {
        if let Set(Some(tag)) = am.tag_id
            && before.is_none_or(|item| item.tag_id != Some(tag))
        {
            refuse_inactive(ctx, tag).await?;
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

impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::TAGS)
    }
}

struct Links;

#[async_trait]
impl Dome for Links {
    type Entity = setting_order_tags::Entity;

    crate::common::can_by_user!();

    async fn before_save(
        &self,
        ctx: &Context,
        am: &mut setting_order_tags::ActiveModel,
        _mode: WriteMode,
        _before: Option<&setting_order_tags::Model>,
    ) -> Result<(), RepoError> {
        am.seq = Set(0);
        match am.tag_id {
            Set(tag) => refuse_inactive(ctx, tag).await,
            _ => Ok(()),
        }
    }
}

fn tags_context(db: &DatabaseConnection) -> Context {
    let mut r = registry();
    r.add(Tags);
    r.add(Items);
    r.add(Orders);
    r.add(Links);
    r.verify();
    context(db, user(&["*"]), r)
}

fn new_item(tag: i64) -> order_items::ActiveModel {
    order_items::ActiveModel {
        order_id: Set(1),
        name: Set("item".to_string()),
        tag_id: Set(Some(tag)),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_hook_refuses_a_new_reference_to_an_inactive_row() {
    let db = db().await;
    let used = insert_tag(&db, "used", true).await;
    let old = insert_tag(&db, "old", false).await;
    let ctx = tags_context(&db);
    let items = ctx.repo::<Items>();

    match items.insert(new_item(old.id)).await {
        Err(RepoError::Validation(errors)) => assert_eq!(errors.0["tag_id"][0].code, "inactive"),
        other => panic!("expected Validation: {other:?}"),
    }

    let item = items.insert(new_item(used.id)).await.unwrap();
    let retired = master_tags::ActiveModel {
        id: Unchanged(used.id),
        is_active: Set(false),
        ..Default::default()
    };
    ctx.repo::<Tags>().update(used.id, retired).await.unwrap();
    let renamed = order_items::ActiveModel {
        name: Set("renamed".to_string()),
        tag_id: Set(Some(used.id)),
        ..Default::default()
    };
    let saved = items.update(item.id, renamed).await.unwrap();
    assert_eq!(saved.name, "renamed", "a tag chosen before may stay");
}

#[tokio::test]
async fn the_join_row_hook_refuses_a_link_to_an_inactive_row() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "order").await;
    let used = insert_tag(&db, "used", true).await;
    let old = insert_tag(&db, "old", false).await;
    let ctx = tags_context(&db);
    let tags = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);

    let refused = ("tags", vec![(1, Some("tag_id".to_string()), "inactive")]);
    let ids = vec![used.id, old.id];
    assert_eq!(indexed(tags.attach(ids.clone()).await), refused);
    assert_eq!(indexed(tags.sync(ids).await), refused);
    let linked: Vec<i64> = pairs_of(&db, order.id).await.iter().map(|p| p.0).collect();
    assert_eq!(linked, [used.id]);
}

#[tokio::test]
async fn cakedome_does_not_look_at_the_flag() {
    type Items = PlainDome<order_items::Entity>;
    const TAG: BelongsToOf<Items, Tags> = BelongsToOf::new("tag", order_items::Column::TagId);
    let db = db().await;
    let old = insert_tag(&db, "old", false).await;
    let mut r = registry();
    r.add(Tags);
    r.add(Items::new()).conventions().association(TAG);
    r.verify();
    let ctx = context(&db, user(&["*"]), r);

    let saved = ctx.repo::<Items>().insert(new_item(old.id)).await.unwrap();

    assert_eq!(saved.tag_id, Some(old.id));
    assert_eq!(ctx.repo::<Tags>().get(old.id).await.unwrap(), old);
    let unset = master_tags::ActiveModel {
        code: Set("new".to_string()),
        name: Set("new".to_string()),
        ..Default::default()
    };
    let added = ctx.repo::<Tags>().insert(unset).await;
    assert!(matches!(added, Err(RepoError::Db(_))), "{added:?}");
}

#[tokio::test]
async fn can_keeps_every_row_of_a_table_from_being_deleted() {
    let db = db().await;
    let tag = insert_tag(&db, "used", true).await;
    let ctx = tags_context(&db);
    let tags = ctx.repo::<Tags>();

    for refused in [tags.delete(tag.id).await, tags.purge(tag.id).await] {
        assert!(matches!(refused, Err(RepoError::Forbidden)), "{refused:?}");
    }

    let permissions = tags.schema().await.unwrap().permissions;
    assert!(permissions.edit && !permissions.delete);
    let left = master_tags::Entity::find_by_id(tag.id).one(&*db).await;
    assert_eq!(left.unwrap(), Some(tag));
}

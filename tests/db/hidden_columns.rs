//! Hidden and unreadable columns stay out of the schema and of what associations reveal: a display
//! field nobody may read, and a belongsTo whose foreign key is hidden.

use crate::common::Conventions;
use cakedome::Context;
use cakedome::association::BelongsToOf;
use cakedome::layer;
use cakedome::policy::{ColumnAccess, EntityPolicy, TablePolicy};
use cakedome::registry::{Registry, RepoConfig};
use cakedome::repo::{DefaultRepo, Repo, RepoError};
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection};

use crate::common::registry;
use crate::entities::{master_tags, order_items, orders};
use crate::support::{context, db, identity, insert_customer, insert_tag, past};

type Tags = DefaultRepo<master_tags::Entity>;

/// Orders shown by a title that is hidden from everyone.
struct HiddenTitleOrders;

impl Repo for HiddenTitleOrders {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.conventions()
            .display_field(orders::Column::Title)
            .hidden(orders::Column::Title)
    }
}

impl TablePolicy for HiddenTitleOrders {}
impl EntityPolicy for HiddenTitleOrders {}

/// Orders shown by a title that the column Policy does not let anyone read.
struct UnreadableTitleOrders;

impl Repo for UnreadableTitleOrders {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.conventions().display_field(orders::Column::Title)
    }
}

#[async_trait]
impl TablePolicy for UnreadableTitleOrders {
    async fn columns(&self, _: &Context) -> Result<ColumnAccess<orders::Entity>, RepoError> {
        Ok(ColumnAccess::all().hide(orders::Column::Title))
    }
}

impl EntityPolicy for UnreadableTitleOrders {}

/// Items whose tag is a belongsTo through a hidden foreign key, contained by default.
struct HiddenTagItems;

impl HiddenTagItems {
    const TAG: BelongsToOf<Self, Tags> = BelongsToOf::new("tag", order_items::Column::TagId);
}

impl Repo for HiddenTagItems {
    type Entity = order_items::Entity;

    fn initialize(e: RepoConfig<'_, order_items::Entity>) -> RepoConfig<'_, order_items::Entity> {
        e.conventions()
            .hidden(order_items::Column::TagId)
            .association(Self::TAG)
            .default_contain(["tag"])
    }
}

impl TablePolicy for HiddenTagItems {}
impl EntityPolicy for HiddenTagItems {}

/// Items whose tag is a belongsTo through a foreign key readable only on rows named "public".
struct RowHiddenTagItems;

impl RowHiddenTagItems {
    const TAG: BelongsToOf<Self, Tags> = BelongsToOf::new("tag", order_items::Column::TagId);
}

impl Repo for RowHiddenTagItems {
    type Entity = order_items::Entity;

    fn initialize(e: RepoConfig<'_, order_items::Entity>) -> RepoConfig<'_, order_items::Entity> {
        e.conventions()
            .association(Self::TAG)
            .default_contain(["tag"])
    }
}

#[async_trait]
impl TablePolicy for RowHiddenTagItems {
    async fn columns(&self, _: &Context) -> Result<ColumnAccess<order_items::Entity>, RepoError> {
        Ok(ColumnAccess::all().read_where(
            order_items::Column::TagId,
            Condition::all().add(order_items::Column::Name.eq("public")),
        ))
    }
}

impl EntityPolicy for RowHiddenTagItems {}

const ALL: &[&str] = &["*"];

fn context_with(db: &DatabaseConnection, add: impl FnOnce(&mut Registry)) -> Context {
    let mut r = registry();
    add(&mut r);
    r.verify();
    context(db, identity(ALL), r)
}

#[tokio::test]
async fn a_hidden_display_field_is_replaced_by_the_primary_key() {
    let db = db().await;
    let ctx = context_with(&db, |r| {
        r.add(HiddenTitleOrders);
    });

    let schema = ctx
        .repo::<HiddenTitleOrders>()
        .schema()
        .build()
        .await
        .unwrap();

    assert_eq!(schema.entity.display_field, "id");
    assert!(schema.fields.iter().all(|f| f.name != "title"));
}

#[tokio::test]
async fn an_unreadable_display_field_is_replaced_by_the_primary_key() {
    let db = db().await;
    let ctx = context_with(&db, |r| {
        r.add(UnreadableTitleOrders);
    });

    let schema = ctx
        .repo::<UnreadableTitleOrders>()
        .schema()
        .build()
        .await
        .unwrap();

    assert_eq!(schema.entity.display_field, "id");
    assert!(schema.fields.iter().all(|f| f.name != "title"));
}

fn hidden_tag_context(db: &DatabaseConnection) -> Context {
    context_with(db, |r| {
        r.add(Tags::new()).conventions();
        r.add(HiddenTagItems);
    })
}

async fn item_with_tag(db: &DatabaseConnection) -> order_items::Model {
    let customer = insert_customer(db, "顧客", true).await;
    let order = orders::ActiveModel {
        customer_id: Set(customer.id),
        title: Set("注文".to_string()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    let tag = insert_tag(db, "secret", true).await;
    order_items::ActiveModel {
        order_id: Set(order.id),
        name: Set("明細".to_string()),
        tag_id: Set(Some(tag.id)),
        seq: Set(1),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_belongs_to_through_a_hidden_foreign_key_is_not_in_the_schema() {
    let db = db().await;
    let ctx = hidden_tag_context(&db);
    let repo = ctx.repo::<HiddenTagItems>();

    let schema = repo.schema().build().await.unwrap();
    assert!(schema.relations.is_empty(), "{:?}", schema.relations);
    assert!(schema.fields.iter().all(|f| f.name != "tag_id"));

    let explicit = repo.schema().contain(HiddenTagItems::TAG).build().await;
    assert!(
        matches!(explicit, Err(RepoError::Forbidden)),
        "{explicit:?}"
    );

    let meta = ctx.registry().meta_of::<order_items::Entity>().unwrap();
    let tree = layer::default_contain_tree(&ctx, meta).await.unwrap();
    assert!(tree.nodes.is_empty());
}

#[tokio::test]
async fn a_belongs_to_through_a_hidden_foreign_key_is_not_read() {
    let db = db().await;
    let item = item_with_tag(&db).await;
    let ctx = hidden_tag_context(&db);
    let repo = ctx.repo::<HiddenTagItems>();

    let rows = repo.find().contain_default().all().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].related(HiddenTagItems::TAG).is_err());
    let json = repo.to_json(&rows).await.unwrap();
    assert!(json[0].get("tag").is_none(), "{json:?}");
    assert!(json[0].get("tag_id").is_none(), "{json:?}");

    let explicit = repo.find().contain(HiddenTagItems::TAG).all().await;
    assert!(
        matches!(explicit, Err(RepoError::Forbidden)),
        "{explicit:?}"
    );
    assert!(item.tag_id.is_some());
}

#[tokio::test]
async fn a_belongs_to_through_a_foreign_key_hidden_on_some_rows_is_not_used() {
    let db = db().await;
    item_with_tag(&db).await;
    let ctx = context_with(&db, |r| {
        r.add(Tags::new()).conventions();
        r.add(RowHiddenTagItems);
    });
    let repo = ctx.repo::<RowHiddenTagItems>();

    let schema = repo.schema().build().await.unwrap();
    assert!(schema.relations.is_empty(), "{:?}", schema.relations);
    assert!(
        schema
            .fields
            .iter()
            .filter(|f| f.name == "tag_id")
            .all(|f| f.reference.is_none()),
        "{:?}",
        schema.fields
    );

    let rows = repo.find().contain_default().all().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].related(RowHiddenTagItems::TAG).is_err());
    let json = repo.to_json(&rows).await.unwrap();
    assert!(json[0].get("tag").is_none(), "{json:?}");

    let explicit = repo.find().contain(RowHiddenTagItems::TAG).all().await;
    assert!(
        matches!(explicit, Err(RepoError::Forbidden)),
        "{explicit:?}"
    );
}

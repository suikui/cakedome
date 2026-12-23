//! Hidden and unreadable columns stay out of the schema and of what associations reveal: a primary
//! key nobody may read, and a belongsTo whose foreign key is hidden.

use crate::common::Conventions;
use crate::common::PlainDome;
use cakedome::Context;
use cakedome::association::BelongsToOf;
use cakedome::dome::{Dome, DomeConfig};
use cakedome::key::KeyKind;
use cakedome::policy::ColumnAccess;
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection};

use crate::common::registry;
use crate::entities::{master_tags, order_items, orders};
use crate::support::{context, db, insert_customer, insert_tag, past, user};

type Tags = PlainDome<master_tags::Entity>;

/// Orders with a column that is hidden from everyone.
struct HiddenOrders;

impl Dome for HiddenOrders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();
}

/// Orders with a column that `column_access` does not let anyone read.
struct UnreadableOrders(orders::Column);

#[async_trait]
impl Dome for UnreadableOrders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    async fn column_access(&self, _: &Context) -> Result<ColumnAccess<orders::Entity>, RepoError> {
        Ok(ColumnAccess::all().hide(self.0))
    }
}

/// Items whose tag is a belongsTo through a hidden foreign key, contained by default.
struct HiddenTagItems;

impl HiddenTagItems {
    const TAG: BelongsToOf<Self, Tags> = BelongsToOf::new("tag", order_items::Column::TagId);
}

impl Dome for HiddenTagItems {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, order_items::Entity>) -> DomeConfig<'_, order_items::Entity> {
        e.conventions()
            .hidden(order_items::Column::TagId)
            .association(Self::TAG)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        vec!["tag"]
    }
}

/// Items whose tag is a belongsTo through a foreign key readable only on rows named "public".
struct RowHiddenTagItems;

impl RowHiddenTagItems {
    const TAG: BelongsToOf<Self, Tags> = BelongsToOf::new("tag", order_items::Column::TagId);
}

#[async_trait]
impl Dome for RowHiddenTagItems {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, order_items::Entity>) -> DomeConfig<'_, order_items::Entity> {
        e.conventions().association(Self::TAG)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        vec!["tag"]
    }

    async fn column_access(
        &self,
        _: &Context,
    ) -> Result<ColumnAccess<order_items::Entity>, RepoError> {
        Ok(ColumnAccess::all().read_where(
            order_items::Column::TagId,
            Condition::all().add(order_items::Column::Name.eq("public")),
        ))
    }
}

const ALL: &[&str] = &["*"];

fn context_with(db: &DatabaseConnection, add: impl FnOnce(&mut Registry)) -> Context {
    let mut r = registry();
    add(&mut r);
    r.verify();
    context(db, user(ALL), r)
}

#[tokio::test]
async fn a_hidden_or_unreadable_column_is_not_in_the_schema() {
    let db = db().await;
    let schema_with = async |column: orders::Column, hidden: bool| {
        if hidden {
            let ctx = context_with(&db, |r| {
                r.add(HiddenOrders).conventions().hidden(column);
            });
            ctx.repo::<HiddenOrders>().schema().await.unwrap()
        } else {
            let ctx = context_with(&db, |r| {
                r.add(UnreadableOrders(column)).conventions();
            });
            ctx.repo::<UnreadableOrders>().schema().await.unwrap()
        }
    };

    for hidden in [true, false] {
        let schema = schema_with(orders::Column::Title, hidden).await;
        assert!(schema.fields.iter().all(|f| f.name != "title"));
        assert_eq!(schema.entity.primary_key.as_deref(), Some("id"));

        let schema = schema_with(orders::Column::Id, hidden).await;
        assert!(schema.fields.iter().all(|f| f.name != "id"));
        assert_eq!(schema.entity.primary_key, None);
        assert_eq!(schema.entity.key, KeyKind::BigInteger);
    }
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

    let schema = repo.schema().await.unwrap();
    assert!(schema.foreign_keys.is_empty() && schema.relations.is_empty());
    assert!(schema.fields.iter().all(|f| f.name != "tag_id"));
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

    let schema = repo.schema().await.unwrap();
    assert!(schema.foreign_keys.is_empty() && schema.relations.is_empty());
    assert!(schema.fields.iter().any(|f| f.name == "tag_id"));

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

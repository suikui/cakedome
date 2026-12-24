//! Hidden and unreadable columns stay out of the schema and of what associations reveal: a primary
//! key nobody may read, and a belongsTo whose foreign key is hidden. The JSON leaves out the primary
//! key, `modified` and the foreign key of a child like any other column.

use crate::common::Conventions;
use crate::common::PlainDome;
use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::key::KeyKind;
use cakedome::policy::ColumnAccess;
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, IntoActiveModel,
};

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

/// Orders whose primary key and `modified` are unreadable, or readable on "public" rows only.
struct KeylessOrders {
    by_row: bool,
}

impl KeylessOrders {
    const ITEMS: HasManyOf<Self, KeylessItems> =
        HasManyOf::new("items", order_items::Column::OrderId);
}

#[async_trait]
impl Dome for KeylessOrders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::ITEMS)
    }

    async fn column_access(&self, _: &Context) -> Result<ColumnAccess<orders::Entity>, RepoError> {
        let mut access = ColumnAccess::all();
        for column in [orders::Column::Id, orders::Column::Modified] {
            access = if self.by_row {
                let public = Condition::all().add(orders::Column::Title.eq("public"));
                access.read_where(column, public)
            } else {
                access.hide(column)
            };
        }
        Ok(access)
    }
}

/// Items whose primary key and `modified` are unreadable.
struct KeylessItems;

#[async_trait]
impl Dome for KeylessItems {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

    async fn column_access(
        &self,
        _: &Context,
    ) -> Result<ColumnAccess<order_items::Entity>, RepoError> {
        Ok(ColumnAccess::all()
            .hide(order_items::Column::Id)
            .hide(order_items::Column::Modified))
    }
}

#[tokio::test]
async fn an_unreadable_primary_key_and_modified_are_not_in_the_json() {
    let db = db().await;
    let item = item_with_tag(&db).await;
    let order = orders::Entity::find_by_id(item.order_id).one(&*db).await;
    let mut public = order.unwrap().unwrap().into_active_model();
    public.id = NotSet;
    public.title = Set("public".to_string());
    public.insert(&*db).await.unwrap();
    let keys = async |by_row: bool| {
        let ctx = context_with(&db, |r| {
            r.add(KeylessOrders { by_row });
            r.add(KeylessItems).conventions();
        });
        let repo = ctx.repo::<KeylessOrders>();
        let find = repo.find().order_by_asc(orders::Column::Id);
        let rows = find.contain(KeylessOrders::ITEMS).all().await.unwrap();
        let json = repo.to_json(&rows).await.unwrap();
        let item = json[0]["items"][0].as_object().unwrap();
        assert!(item.contains_key("name"), "{json:?}");
        assert!(!item.contains_key("id"), "{json:?}");
        assert!(!item.contains_key("modified"), "{json:?}");
        let shown = |row: &serde_json::Value| ["id", "modified"].map(|k| row.get(k).is_some());
        json.iter().map(shown).collect::<Vec<_>>()
    };

    assert_eq!(keys(false).await, [[false, false], [false, false]]);
    assert_eq!(keys(true).await, [[false, false], [true, true]]);
}

/// Items whose foreign key to the order nobody may read: hidden, or by `column_access`.
struct ParentlessItems {
    hidden: bool,
}

#[async_trait]
impl Dome for ParentlessItems {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

    async fn column_access(
        &self,
        _: &Context,
    ) -> Result<ColumnAccess<order_items::Entity>, RepoError> {
        Ok(if self.hidden {
            ColumnAccess::all()
        } else {
            ColumnAccess::all().hide(order_items::Column::OrderId)
        })
    }
}

struct ParentlessOrders;

impl ParentlessOrders {
    const ITEMS: HasManyOf<Self, ParentlessItems> =
        HasManyOf::new("items", order_items::Column::OrderId);
}

impl Dome for ParentlessOrders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::ITEMS)
    }
}

#[tokio::test]
async fn an_unreadable_foreign_key_of_a_child_is_not_in_the_json() {
    let db = db().await;
    item_with_tag(&db).await;

    for hidden in [true, false] {
        let ctx = context_with(&db, |r| {
            r.add(ParentlessOrders);
            let items = r.add(ParentlessItems { hidden }).conventions();
            if hidden {
                items.hidden(order_items::Column::OrderId);
            }
        });
        let repo = ctx.repo::<ParentlessOrders>();
        let find = repo.find().contain(ParentlessOrders::ITEMS);
        let rows = find.all().await.unwrap();
        let json = repo.to_json(&rows).await.unwrap();

        let item = json[0]["items"][0].as_object().unwrap();
        assert!(item.contains_key("name"), "{json:?}");
        assert!(!item.contains_key("order_id"), "{json:?}");
    }
}

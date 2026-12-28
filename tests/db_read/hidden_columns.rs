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
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ActiveModelTrait, DatabaseConnection};
use serde_json::json;

use crate::common::{columns, registry};
use crate::entities::{master_tags, order_items, orders};
use crate::support::{
    context, db, insert_customer, insert_order, insert_order_of_new_customer, insert_tag, item_row,
    user,
};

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
        assert_eq!(schema.entity.primary_key, ["id"]);

        let schema = schema_with(orders::Column::Id, hidden).await;
        assert!(schema.fields.iter().all(|f| f.name != "id"));
        assert!(schema.entity.primary_key.is_empty());
        assert_eq!(schema.entity.key, [KeyKind::BigInteger]);
    }
}

/// The soft-delete flag is hidden like any other column, and the Repo still uses it.
#[tokio::test]
async fn a_hidden_or_unreadable_soft_delete_flag_is_not_shown() {
    async fn check<D: Dome<Entity = orders::Entity>>(ctx: &Context, id: i64) {
        let repo = ctx.repo::<D>();
        let schema = repo.schema().await.unwrap();
        assert!(schema.fields.iter().all(|f| f.name != "is_active"));

        repo.delete(id).await.unwrap();
        let rows = repo.find().only_deleted().all().await.unwrap();
        assert_eq!((rows.len(), rows[0].is_active), (1, false));
        let json = repo.to_json(&rows).await.unwrap();
        assert_eq!(json[0]["id"], id);
        assert_eq!(json[0].get("is_active"), None);

        let input = columns(json!({"is_active": true}));
        match repo.patch(None, &input).await {
            Err(RepoError::Validation(errors)) => {
                assert_eq!(errors.0["is_active"][0].code, "unknown");
            }
            other => panic!("expected an error: {other:?}"),
        }
        repo.restore(id).await.unwrap();
    }

    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await.id;
    let flag = orders::Column::IsActive;
    let hidden = context_with(&db, |r| {
        r.add(HiddenOrders).conventions().hidden(flag);
    });
    let unreadable = context_with(&db, |r| {
        r.add(UnreadableOrders(flag)).conventions();
    });
    check::<HiddenOrders>(&hidden, order).await;
    check::<UnreadableOrders>(&unreadable, order).await;
}

fn hidden_tag_context(db: &DatabaseConnection) -> Context {
    context_with(db, |r| {
        r.add(Tags::new()).conventions();
        r.add(HiddenTagItems);
    })
}

async fn item_with_tag(db: &DatabaseConnection) -> order_items::Model {
    let customer = insert_customer(db, "顧客", true).await;
    let order = insert_order(db, customer.id, "注文").await;
    let tag = insert_tag(db, "secret", true).await;
    order_items::ActiveModel {
        tag_id: Set(Some(tag.id)),
        ..item_row(order.id, "明細", 1)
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

/// Orders whose primary key and `modified` are unreadable.
struct KeylessOrders;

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
        Ok(ColumnAccess::all()
            .hide(orders::Column::Id)
            .hide(orders::Column::Modified))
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
    item_with_tag(&db).await;
    let ctx = context_with(&db, |r| {
        r.add(KeylessOrders);
        r.add(KeylessItems).conventions();
    });
    let repo = ctx.repo::<KeylessOrders>();
    let find = repo.find().contain(KeylessOrders::ITEMS);
    let rows = find.all().await.unwrap();

    let json = repo.to_json(&rows).await.unwrap();

    assert!(json[0].get("title").is_some(), "{json:?}");
    let item = &json[0]["items"][0];
    assert!(item.get("name").is_some(), "{json:?}");
    for row in [&json[0], item] {
        assert!(row.get("id").is_none(), "{json:?}");
        assert!(row.get("modified").is_none(), "{json:?}");
    }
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

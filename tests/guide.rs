//! The examples of the usage guide, run on SQLite so that they keep compiling.

#![allow(dead_code)]
#[path = "db/sqlite.rs"]
mod backend;
#[path = "common/mod.rs"]
mod common;
#[path = "db/entities.rs"]
mod entities;
#[path = "db/support.rs"]
mod support;

use std::sync::Arc;

use cakedome::defaults::CurrentUserId;
use cakedome::observer::{Change, ChangeObserver};
use cakedome::patch::PatchError;
use cakedome::policy::{AuthzMark, BasicIdentity, PermissionSet};
use cakedome::prelude::*;
use cakedome::schema::{FieldSchema, FieldSchemaKind};
use sea_orm::entity::prelude::*;
use sea_orm::{Condition, IntoActiveModel, Set};
use serde_json::{Value, json};

use entities::{customer_notes, customers, master_tags, order_items, orders, setting_order_tags};

type CustomersDome = DefaultDome<customers::Entity>;
type OrderItemsDome = DefaultDome<order_items::Entity>;
type TagsDome = DefaultDome<master_tags::Entity>;

/// The settings of the tables with a soft-delete flag and both timestamps.
fn tracked<E: EntityTrait>(
    e: DomeConfig<'_, E>,
    flag: E::Column,
    created: E::Column,
    modified: E::Column,
) -> DomeConfig<'_, E> {
    e.soft_delete(flag)
        .created_column(created)
        .modified_column(modified)
}

pub struct OrdersDome;

impl OrdersDome {
    pub const CUSTOMER: BelongsToOf<Self, CustomersDome> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    pub const ITEMS: HasManyOf<Self, OrderItemsDome> =
        HasManyOf::new("items", order_items::Column::OrderId);
    pub const TAGS: ManyToManyOf<Self, OrderTagsDome, TagsDome> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

#[async_trait]
impl Dome for OrdersDome {
    type Entity = orders::Entity;

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        use orders::Column::{Created, IsActive, Modified};
        tracked(e, IsActive, Created, Modified)
            .label("Order")
            .field(orders::Column::Title, |f| f.label("Title"))
            .association(Self::CUSTOMER)
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        vec!["customer", "items"]
    }

    fn validate(&self, input: &ValidationInput<'_, orders::Entity>, errors: &mut FieldErrors) {
        if input
            .after
            .title
            .try_as_ref()
            .is_some_and(|t| t.trim().is_empty())
        {
            errors.add("title", "required", "Enter a title");
        }
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut orders::ActiveModel,
        mode: WriteMode,
        _before: Option<&orders::Model>,
    ) -> Result<(), RepoError> {
        if mode == WriteMode::Add && am.title.is_not_set() {
            am.title = Set("Untitled".to_string());
        }
        Ok(())
    }

    async fn row_access(&self, ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        if action == Action::View || ctx.identity().can("entity.orders.all") {
            return Ok(Condition::all());
        }
        Ok(Condition::all().add(orders::Column::Title.not_like("locked%")))
    }

    async fn column_access(
        &self,
        ctx: &Context,
    ) -> Result<ColumnAccess<orders::Entity>, RepoError> {
        let access = ColumnAccess::all();
        Ok(if ctx.identity().can("entity.orders.rename") {
            access
        } else {
            access.read_only(orders::Column::Title)
        })
    }

    async fn before_delete(&self, _ctx: &Context, model: &orders::Model) -> Result<(), RepoError> {
        if model.customer_id == 0 {
            return Err(RepoError::Forbidden);
        }
        Ok(())
    }
}

pub struct OrderTagsDome;

#[async_trait]
impl Dome for OrderTagsDome {
    type Entity = setting_order_tags::Entity;

    // `attach` and `sync` set only the two foreign keys; a new pair goes last.
    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut setting_order_tags::ActiveModel,
        mode: WriteMode,
        _before: Option<&setting_order_tags::Model>,
    ) -> Result<(), RepoError> {
        if mode == WriteMode::Add && am.seq.is_not_set() {
            am.seq = Set(i32::MAX);
        }
        Ok(())
    }
}

struct NotesDome;

impl Dome for NotesDome {
    type Entity = customer_notes::Entity;

    fn initialize(
        e: DomeConfig<'_, customer_notes::Entity>,
    ) -> DomeConfig<'_, customer_notes::Entity> {
        e.created_column(customer_notes::Column::Created)
            .modified_column(customer_notes::Column::Modified)
            .default(customer_notes::Column::Body, json!("(empty)"))
            .default_from(customer_notes::Column::CustomerId, CurrentUserId)
    }
}

struct AuditLog;

#[async_trait]
impl ChangeObserver for AuditLog {
    fn name(&self) -> &'static str {
        "audit"
    }

    async fn on_change(&self, _ctx: &Context, change: &Change<'_>) -> Result<(), RepoError> {
        tracing::info!(table = change.table, id = %change.id, kind = change.kind.as_str());
        Ok(())
    }
}

struct RequestInfo {
    locale: String,
}

fn field_summary(field: &FieldSchema) -> Result<Value, &'static str> {
    let kind = match &field.kind {
        FieldSchemaKind::Column(kind) => kind.as_str(),
        FieldSchemaKind::Virtual(kind) => kind.as_str(),
        _ => return Err("unsupported field kind"),
    };
    Ok(json!({"name": field.name, "type": kind, "readOnly": field.read_only}))
}

fn build_registry() -> Arc<Registry> {
    let mut registry = Registry::new(&[("orders", "Order")], &[("title", "Title")]);
    tracked(
        registry.add(CustomersDome::new()),
        customers::Column::IsActive,
        customers::Column::Created,
        customers::Column::Modified,
    );
    tracked(
        registry.add(OrderItemsDome::new()),
        order_items::Column::IsActive,
        order_items::Column::Created,
        order_items::Column::Modified,
    )
    .order_column(order_items::Column::Seq);
    registry
        .add(OrderTagsDome)
        .order_column(setting_order_tags::Column::Seq);
    registry
        .add(TagsDome::new())
        .activatable(master_tags::Column::IsActive);
    registry.add(OrdersDome);
    registry.add(NotesDome);
    registry.observe(AuditLog);
    registry.set_messages(&[("required", "必須です"), ("max_length", "{max} 文字以内")]);
    registry.verify();
    Arc::new(registry)
}

async fn insert_all(
    ctx: &Context,
    names: impl IntoIterator<Item = String>,
) -> Result<Vec<FieldErrors>, RepoError> {
    let tx = ctx.begin().await?;
    let mut skipped = Vec::new();
    for name in names {
        let customer = customers::ActiveModel {
            name: Set(name),
            ..Default::default()
        };
        let savepoint = tx.begin().await?;
        let added = savepoint.repo::<CustomersDome>().insert(customer).await;
        match savepoint.finish(added).await {
            Ok(_) => {}
            Err(RepoError::Validation(errors)) => skipped.push(errors),
            Err(error) => return Err(error),
        }
    }
    tx.commit().await?;
    Ok(skipped)
}

#[tokio::test]
async fn guide_examples_run() {
    let db = support::db().await;
    let registry = build_registry();
    let identity = BasicIdentity::user(1, None, PermissionSet::new(["*"]));
    let ctx = Context::new(identity, db.clone(), AuthzMark::default(), registry.clone())
        .with_extension(RequestInfo {
            locale: "ja".into(),
        });
    let _locale = ctx.extension::<RequestInfo>().map(|r| r.locale.as_str());

    let customer = ctx
        .repo::<CustomersDome>()
        .save(customers::ActiveModel {
            name: Set("Acme".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let tag = support::insert_tag(&db, "t", true).await;

    let orders = ctx.repo::<OrdersDome>();
    let order = orders
        .save(orders::ActiveModel {
            customer_id: Set(customer.id),
            title: Set("First".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let item = order_items::ActiveModel {
        name: Set("Pen".into()),
        seq: Set(1),
        ..Default::default()
    };
    let tx = ctx.begin().await.unwrap();
    let in_tx = tx.repo::<OrdersDome>();
    in_tx
        .has_many(OrdersDome::ITEMS, order.id)
        .insert(item)
        .await
        .unwrap();
    in_tx
        .belongs_to_many(OrdersDome::TAGS, order.id)
        .sync(vec![tag.id])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let tags = orders.belongs_to_many(OrdersDome::TAGS, order.id);
    tags.detach(vec![tag.id]).await.unwrap();
    tags.attach(vec![tag.id]).await.unwrap();

    let tx = ctx.begin().await.unwrap();
    let current = tx.repo::<OrdersDome>().get(order.id).await.unwrap();
    let mut am = current.clone().into_active_model();
    am.title = Set("Second".into());
    tx.repo::<OrdersDome>()
        .save_if(am, orders::Column::Modified.eq(current.modified))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let names = ["Bolt", "Nut"].map(String::from);
    assert!(insert_all(&ctx, names).await.unwrap().is_empty());

    let one = orders.get(order.id).await.unwrap();
    let recent = orders
        .find()
        .filter(orders::Column::Title.contains("Sec"))
        .order_by_desc(orders::Column::Created)
        .limit(20)
        .all()
        .await
        .unwrap();
    let n = orders.find().count().await.unwrap();
    let rows = orders
        .find()
        .contain(OrdersDome::CUSTOMER)
        .contain(OrdersDome::ITEMS)
        .all()
        .await
        .unwrap();
    for row in &rows {
        let customer = row.related(OrdersDome::CUSTOMER).expect("contained");
        let items = row.related(OrdersDome::ITEMS).expect("contained");
        assert!(customer.is_some());
        assert_eq!(items.len(), 1);
    }
    let json = orders.to_json(&rows).await.unwrap();
    let items = orders.load(&recent, OrdersDome::ITEMS).await.unwrap();
    assert_eq!(one.title, "Second");
    assert_eq!(n, 1);
    assert_eq!(json.len(), 1);
    assert_eq!(items[&order.id].len(), 1);
    let can_delete = orders.can(Action::Delete).await.unwrap();
    assert!(can_delete);

    let body = json!({"data": {"title": "Third"}});
    let patch = orders.patch(Some(order.id), &body).await.unwrap();
    let saved = orders.save_patch(patch).await.unwrap();
    assert_eq!(saved.title, "Third");
    let read_at = orders.get(order.id).await.unwrap().modified;
    let body = json!({"data": {"title": "Fourth"}});
    let patch = orders.patch(Some(order.id), &body).await.unwrap();
    let saved = orders
        .save_patch_if(patch, orders::Column::Modified.eq(read_at))
        .await
        .unwrap();
    assert_eq!(saved.title, "Fourth");
    match orders.patch(None, &json!({"data": {"title": ""}})).await {
        Err(PatchError::Invalid(errors)) => {
            let _ = serde_json::to_value(&errors).unwrap();
        }
        Ok(p) => match orders.save_patch(p).await {
            Err(PatchError::Invalid(errors)) => {
                let _ = serde_json::to_value(&errors).unwrap();
            }
            other => panic!("{:?}", other.err()),
        },
        Err(e) => panic!("{e:?}"),
    }

    let refused = orders.delete(order.id).await;
    assert!(matches!(refused, Err(RepoError::Restricted(_))));
    let tx = ctx.begin().await.unwrap();
    let in_tx = tx.repo::<OrdersDome>();
    in_tx
        .has_many(OrdersDome::ITEMS, order.id)
        .delete_all()
        .await
        .unwrap();
    in_tx
        .belongs_to_many(OrdersDome::TAGS, order.id)
        .detach_all()
        .await
        .unwrap();
    in_tx.delete(order.id).await.unwrap();
    tx.commit().await.unwrap();
    let draft = orders
        .save(orders::ActiveModel {
            customer_id: Set(customer.id),
            title: Set("Draft".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    orders.purge(draft.id).await.unwrap();
    assert!(ctx.authz().is_marked());
}

#[tokio::test]
async fn guide_schema_example_runs() {
    let db = support::db().await;
    let identity = BasicIdentity::user(1, None, PermissionSet::new(["*"]));
    let ctx = Context::new(identity, db.clone(), AuthzMark::default(), build_registry());
    let schema = ctx.repo::<OrdersDome>().schema().build().await.unwrap();
    let summary: Vec<Value> = schema
        .fields
        .iter()
        .map(field_summary)
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        summary,
        vec![
            json!({"name": "id", "type": "big_integer", "readOnly": true}),
            json!({"name": "customer_id", "type": "big_integer", "readOnly": false}),
            json!({"name": "title", "type": "string", "readOnly": false}),
            json!({"name": "created", "type": "datetime", "readOnly": true}),
            json!({"name": "modified", "type": "datetime", "readOnly": true}),
        ]
    );
}

//! The examples of the usage guide, run on SQLite so that they keep compiling.

#![allow(dead_code)]
#[path = "db/backend/mod.rs"]
mod backend;
#[path = "common/mod.rs"]
mod common;
#[path = "db/entities.rs"]
mod entities;
#[path = "db/support.rs"]
mod support;

use std::marker::PhantomData;
use std::sync::Arc;

use cakedome::association::{FinderFuture, LoadQuery};
use cakedome::observer::{Change, ChangeObserver};
use cakedome::prelude::*;
use cakedome::repo::{FindOptions, FindQuery};
use cakedome::schema::{FieldSchema, Schema};
use sea_orm::entity::prelude::*;
use sea_orm::{Condition, IntoActiveModel, Set};
use serde_json::{Map, Value, json};

use entities::{customer_notes, customers, master_tags, order_items, orders, setting_order_tags};

/// Who is asking. The application defines it and sets it on the `Context`.
pub struct AppUser {
    pub id: i64,
    pub admin: bool,
}

fn is_admin(ctx: &Context) -> bool {
    ctx.extension::<AppUser>().is_some_and(|user| user.admin)
}

/// The Dome of a table without rules of its own: users read it and admins write it.
pub struct AppDome<E>(PhantomData<fn() -> E>);

impl<E> AppDome<E> {
    pub(crate) const fn new() -> Self {
        Self(PhantomData)
    }
}

#[async_trait]
impl<E: DomeEntity> Dome for AppDome<E> {
    type Entity = E;

    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        let Some(user) = ctx.extension::<AppUser>() else {
            return Ok(false); // not logged in
        };
        Ok(user.admin || action == Action::View)
    }
}

type CustomersDome = AppDome<customers::Entity>;
type OrderItemsDome = AppDome<order_items::Entity>;
type TagsDome = AppDome<master_tags::Entity>;

/// The settings of the tables with a soft-delete flag and both timestamps.
fn tracked<E: EntityTrait>(
    e: DomeConfig<'_, E>,
    flag: E::Column,
    created: E::Column,
    modified: E::Column,
) -> DomeConfig<'_, E> {
    e.soft_deleted_when_false(flag)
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
            .association(Self::CUSTOMER)
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        vec!["customer", "items"]
    }

    async fn validate(
        &self,
        input: &ValidationInput<'_, orders::Entity>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        if input
            .after
            .title
            .try_as_ref()
            .is_some_and(|t| t.trim().is_empty())
        {
            errors.add("title", "required", "Enter a title");
        }
        Ok(())
    }

    async fn before_save(
        &self,
        ctx: &Context,
        am: &mut orders::ActiveModel,
        mode: WriteMode,
        before: Option<&orders::Model>,
    ) -> Result<(), RepoError> {
        if mode == WriteMode::Add && am.title.is_not_set() {
            am.title = Set("Untitled".to_string());
        }
        let Some(before) = before else {
            return Ok(()); // a new order
        };
        let rows = ctx
            .repo::<OrdersDome>()
            .find()
            .filter(orders::Column::Id.eq(before.id))
            .lock_exclusive()
            .all()
            .await?;
        match rows.first() {
            Some(order) if !order.title.starts_with("closed") => Ok(()),
            _ => Err(RepoError::Forbidden),
        }
    }

    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        let logged_in = ctx.extension::<AppUser>().is_some();
        Ok(logged_in && (action != Action::Delete || is_admin(ctx)))
    }

    async fn row_access(&self, ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        if action == Action::View || is_admin(ctx) {
            return Ok(Condition::all());
        }
        Ok(Condition::all().add(orders::Column::Title.not_like("locked%")))
    }

    async fn column_access(
        &self,
        ctx: &Context,
    ) -> Result<ColumnAccess<orders::Entity>, RepoError> {
        let access = ColumnAccess::all();
        Ok(if is_admin(ctx) {
            access
        } else {
            access.read_only(orders::Column::Title)
        })
    }

    async fn before_delete(&self, ctx: &Context, order: &orders::Model) -> Result<(), RepoError> {
        let items = order_items::Entity::find()
            .filter(order_items::Column::OrderId.eq(order.id))
            .filter(order_items::Column::IsActive.eq(true))
            .count(&ctx.conn())
            .await?;
        if items > 0 {
            return Err(RepoError::Restricted);
        }
        Ok(())
    }
}

async fn is_inactive_tag(ctx: &Context, id: i64) -> Result<bool, RepoError> {
    let inactive = ctx
        .repo::<TagsDome>()
        .find()
        .filter(master_tags::Column::Id.eq(id))
        .filter(master_tags::Column::IsActive.eq(false))
        .count()
        .await?;
    Ok(inactive > 0)
}

pub struct OrderTagsDome;

#[async_trait]
impl Dome for OrderTagsDome {
    type Entity = setting_order_tags::Entity;

    async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(ctx.extension::<AppUser>().is_some())
    }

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

    async fn validate(
        &self,
        input: &ValidationInput<'_, setting_order_tags::Entity>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        if let Set(tag_id) = input.after.tag_id
            && is_inactive_tag(input.ctx, tag_id).await?
        {
            errors.add("tag_id", "inactive", "This tag is no longer in use");
        }
        Ok(())
    }
}

struct NotesDome;

#[async_trait]
impl Dome for NotesDome {
    type Entity = customer_notes::Entity;

    fn initialize(
        e: DomeConfig<'_, customer_notes::Entity>,
    ) -> DomeConfig<'_, customer_notes::Entity> {
        e.created_column(customer_notes::Column::Created)
            .modified_column(customer_notes::Column::Modified)
            .default(customer_notes::Column::Body, json!("(empty)"))
    }

    async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(ctx.extension::<AppUser>().is_some())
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

fn label<'a>(entity: &str, field: &'a str) -> &'a str {
    match (entity, field) {
        ("orders", "title") => "Title",
        ("orders", "customer_id") => "Customer",
        _ => field,
    }
}

fn field_json(schema: &Schema, field: &FieldSchema) -> Result<Value, &'static str> {
    let (kind, max_length) = match &field.column_type {
        ColumnType::String(StringLen::N(max)) => ("string", Some(*max)),
        ColumnType::String(_) | ColumnType::Text => ("text", None),
        ColumnType::Integer | ColumnType::BigInteger => ("integer", None),
        ColumnType::TimestampWithTimeZone => ("datetime", None),
        _ => return Err("unsupported column type"),
    };
    let choices = schema
        .foreign_keys
        .iter()
        .find(|k| k.column == field.name)
        .map(|k| k.target.as_str());
    Ok(json!({
        "name": field.name,
        "label": label(&schema.entity.name, &field.name),
        "type": kind,
        "maxLength": max_length,
        "onAdd": field.insertable,
        "onEdit": field.updatable,
        "required": !field.nullable && field.insertable,
        "choices": choices,
    }))
}

fn build_registry() -> Arc<Registry> {
    let mut registry = Registry::new();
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
        .default(master_tags::Column::IsActive, json!(true));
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

/// Changes only the items of an order, unless someone has changed the order since `read_at`.
async fn add_item(
    ctx: &Context,
    order_id: i64,
    read_at: DateTimeUtc,
    item: order_items::ActiveModel,
) -> Result<order_items::Model, RepoError> {
    let tx = ctx.begin().await?;
    let in_tx = tx.repo::<OrdersDome>();
    let locked = in_tx
        .find()
        .filter(orders::Column::Id.eq(order_id))
        .lock_exclusive()
        .all()
        .await?;
    let current = locked.first().ok_or(RepoError::NotFound)?;
    if current.modified != read_at {
        return Err(RepoError::Conflict);
    }
    let added = in_tx
        .has_many(OrdersDome::ITEMS, order_id)
        .insert(item)
        .await?;
    in_tx.touch(order_id).await?;
    tx.commit().await?;
    Ok(added)
}

#[tokio::test]
async fn guide_examples_run() {
    let db = support::db().await;
    let registry = build_registry();
    let ctx = Context::new(db.clone(), registry.clone())
        .with_extension(AppUser { id: 1, admin: true })
        .with_extension(RequestInfo {
            locale: "ja".into(),
        });
    let _locale = ctx.extension::<RequestInfo>().map(|r| r.locale.as_str());

    let customer = ctx
        .repo::<CustomersDome>()
        .insert(customers::ActiveModel {
            name: Set("Acme".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let tag = support::insert_tag(&db, "t", true).await;

    let orders = ctx.repo::<OrdersDome>();
    let order = orders
        .insert(orders::ActiveModel {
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
    let retired = support::insert_tag(&db, "retired", false).await;
    let refused = tags.attach(vec![retired.id]).await;
    assert!(
        matches!(refused, Err(RepoError::IndexedValidation { .. })),
        "{refused:?}"
    );

    let tx = ctx.begin().await.unwrap();
    let current = tx.repo::<OrdersDome>().get(order.id).await.unwrap();
    let changes = orders::ActiveModel {
        title: Set("Second".into()),
        ..Default::default()
    };
    tx.repo::<OrdersDome>()
        .update_if(
            order.id,
            changes,
            orders::Column::Modified.eq(current.modified),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let read_at = orders.get(order.id).await.unwrap().modified;
    let washer = order_items::ActiveModel {
        name: Set("Washer".into()),
        ..Default::default()
    };
    let washer = add_item(&ctx, order.id, read_at, washer).await.unwrap();
    let late = add_item(&ctx, order.id, read_at, washer.clone().into_active_model()).await;
    assert!(matches!(late, Err(RepoError::Conflict)), "{late:?}");
    let items = ctx.repo::<OrderItemsDome>();
    items.delete(washer.id).await.unwrap();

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
    let latest = orders
        .find()
        .order_by_desc(orders::Column::Created)
        .first()
        .await
        .unwrap();
    let n = orders.find().count().await.unwrap();
    let by_customer = orders
        .find()
        .order_by_related(
            OrdersDome::CUSTOMER,
            customers::Column::Name,
            sea_orm::Order::Asc,
        )
        .order_by_desc(orders::Column::Id)
        .limit(20)
        .all()
        .await
        .unwrap();
    assert_eq!(by_customer.len(), 1);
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
    assert_eq!(latest.map(|order| order.id), Some(order.id));
    assert_eq!(n, 1);
    assert_eq!(json.len(), 1);
    assert_eq!(items[&order.id].len(), 1);
    let can_delete = orders.can(Action::Delete).await.unwrap();
    assert!(can_delete);

    let mut columns = Map::new();
    columns.insert("title".into(), json!("Third"));
    let am = orders.patch(Some(order.id), &columns).await.unwrap();
    let saved = orders.update(order.id, am).await.unwrap();
    assert_eq!(saved.title, "Third");
    let read_at = orders.get(order.id).await.unwrap().modified;
    columns.insert("title".into(), json!("Fourth"));
    let am = orders.patch(Some(order.id), &columns).await.unwrap();
    let saved = orders
        .update_if(order.id, am, orders::Column::Modified.eq(read_at))
        .await
        .unwrap();
    assert_eq!(saved.title, "Fourth");
    columns.insert("title".into(), json!(""));
    match orders.patch(None, &columns).await {
        Err(RepoError::Validation(errors)) => {
            let _ = serde_json::to_value(&errors).unwrap();
        }
        Ok(am) => match orders.insert(am).await {
            Err(RepoError::Validation(errors)) => {
                let _ = serde_json::to_value(&errors).unwrap();
            }
            other => panic!("{:?}", other.err()),
        },
        Err(e) => panic!("{e:?}"),
    }

    let refused = orders.delete(order.id).await;
    assert!(matches!(refused, Err(RepoError::Restricted)));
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
        .insert(orders::ActiveModel {
            customer_id: Set(customer.id),
            title: Set("Draft".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let changes = orders::ActiveModel {
        title: Set("closed".into()),
        ..Default::default()
    };
    let tx = ctx.begin().await.unwrap();
    let in_tx = tx.repo::<OrdersDome>();
    let locked = in_tx
        .find()
        .filter(orders::Column::Id.eq(draft.id))
        .lock_exclusive()
        .all()
        .await
        .unwrap();
    assert!(!locked.is_empty());
    in_tx.update(draft.id, changes).await.unwrap();
    tx.commit().await.unwrap();
    let reopening = orders::ActiveModel {
        title: Set("Reopened".into()),
        ..Default::default()
    };
    let refused = orders.update(draft.id, reopening).await;
    assert!(matches!(refused, Err(RepoError::Forbidden)));
    orders.purge(draft.id).await.unwrap();
}

#[tokio::test]
async fn guide_schema_example_runs() {
    let db = support::db().await;
    let ctx =
        Context::new(db.clone(), build_registry()).with_extension(AppUser { id: 1, admin: true });
    let schema = ctx.repo::<OrdersDome>().schema().await.unwrap();
    let fields: Vec<Value> = schema
        .fields
        .iter()
        .map(|field| field_json(&schema, field))
        .collect::<Result<_, _>>()
        .unwrap();
    let read_only = |name: &str, kind: &str| {
        json!({
            "name": name, "label": name, "type": kind, "maxLength": null, "onAdd": false,
            "onEdit": false, "required": false, "choices": null,
        })
    };
    assert_eq!(
        fields,
        vec![
            read_only("id", "integer"),
            json!({
                "name": "customer_id", "label": "Customer", "type": "integer", "maxLength": null,
                "onAdd": true, "onEdit": true, "required": true, "choices": "customers",
            }),
            json!({
                "name": "title", "label": "Title", "type": "string", "maxLength": 50,
                "onAdd": true, "onEdit": true, "required": true, "choices": null,
            }),
            read_only("created", "datetime"),
            read_only("modified", "datetime"),
        ]
    );
}

#[derive(Debug)]
enum Added {
    Saved(customers::Model),
    /// Nothing is saved; ask the user, then call again with `confirmed`.
    NeedsConfirmation(&'static str),
}

async fn add_customer(
    ctx: &Context,
    customer: customers::ActiveModel,
    confirmed: bool,
) -> Result<Added, RepoError> {
    let tx = ctx.begin().await?;
    let repo = tx.repo::<CustomersDome>();
    let saved = repo.insert(customer).await?;
    let same_name = repo
        .find()
        .filter(customers::Column::Name.eq(saved.name.as_str()))
        .filter(customers::Column::Id.ne(saved.id))
        .count()
        .await?;
    if same_name > 0 && !confirmed {
        tx.rollback().await?;
        return Ok(Added::NeedsConfirmation("name.duplicate"));
    }
    tx.commit().await?;
    Ok(Added::Saved(saved))
}

#[tokio::test]
async fn guide_confirmation_example_runs() {
    let db = support::db().await;
    let ctx =
        Context::new(db.clone(), build_registry()).with_extension(AppUser { id: 1, admin: true });
    let customer = || customers::ActiveModel {
        name: Set("Acme".into()),
        ..Default::default()
    };
    let count = async || customers::Entity::find().count(&*db).await.unwrap();

    let first = add_customer(&ctx, customer(), false).await.unwrap();
    assert!(matches!(first, Added::Saved(_)), "{first:?}");

    let asked = add_customer(&ctx, customer(), false).await.unwrap();
    assert!(
        matches!(asked, Added::NeedsConfirmation("name.duplicate")),
        "{asked:?}"
    );
    assert_eq!(count().await, 1);

    let confirmed = add_customer(&ctx, customer(), true).await.unwrap();
    assert!(matches!(confirmed, Added::Saved(_)), "{confirmed:?}");
    assert_eq!(count().await, 2);
}

/// Items that stay with their order.
struct FixedItemsDome;

#[async_trait]
impl Dome for FixedItemsDome {
    type Entity = order_items::Entity;

    async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(ctx.extension::<AppUser>().is_some())
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<order_items::Entity>, RepoError> {
        Ok(ColumnAccess::all().read_only(order_items::Column::OrderId))
    }
}

struct ItemizedOrdersDome;

impl ItemizedOrdersDome {
    const ITEMS: HasManyOf<Self, FixedItemsDome> =
        HasManyOf::new("items", order_items::Column::OrderId);
}

#[async_trait]
impl Dome for ItemizedOrdersDome {
    type Entity = orders::Entity;

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.association(Self::ITEMS)
    }

    async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(ctx.extension::<AppUser>().is_some())
    }
}

#[tokio::test]
async fn guide_child_from_request_data_runs() {
    let db = support::db().await;
    let mut registry = Registry::new();
    tracked(
        registry.add(FixedItemsDome),
        order_items::Column::IsActive,
        order_items::Column::Created,
        order_items::Column::Modified,
    );
    registry.add(ItemizedOrdersDome);
    registry.verify();
    let ctx = Context::new(db.clone(), Arc::new(registry)).with_extension(AppUser {
        id: 1,
        admin: false,
    });
    let order = support::insert_order_of_new_customer(&db, "First").await;
    let items = ctx.repo::<FixedItemsDome>();
    let orders = ctx.repo::<ItemizedOrdersDome>();
    let of_order = orders.has_many(ItemizedOrdersDome::ITEMS, order.id);

    let mut columns = common::columns(json!({"name": "Pen", "seq": 1}));
    let am = items.patch(None, &columns).await.unwrap();
    let item = of_order.insert(am).await.unwrap();
    assert_eq!((item.order_id, item.name.as_str()), (order.id, "Pen"));

    columns.insert("name".into(), json!("Pencil"));
    let am = items.patch(Some(item.id), &columns).await.unwrap();
    let item = of_order.update(item.id, am).await.unwrap();
    assert_eq!((item.order_id, item.name.as_str()), (order.id, "Pencil"));

    columns.insert("order_id".into(), json!(order.id));
    match items.patch(None, &columns).await {
        Err(RepoError::Validation(errors)) => assert_eq!(errors.0["order_id"][0].code, "read_only"),
        other => panic!("{other:?}"),
    }
}

/// Conditions by how far they reach: every read, or one association.
struct ListedOrdersDome;

impl ListedOrdersDome {
    const ITEMS: HasManyOf<Self, OrderItemsDome> =
        HasManyOf::new("items", order_items::Column::OrderId);
    const FIRST_ITEMS: HasManyOf<Self, OrderItemsDome> =
        HasManyOf::new("first_items", order_items::Column::OrderId).filter(first_items);
    const SHOWN_ITEMS: HasManyOf<Self, OrderItemsDome> =
        HasManyOf::new("shown_items", order_items::Column::OrderId).finder(shown_items);
}

fn first_items() -> Condition {
    Condition::all().add(order_items::Column::Seq.lte(3))
}

fn shown_items(
    ctx: &Context,
    query: LoadQuery<OrderItemsDome>,
) -> FinderFuture<'_, OrderItemsDome> {
    Box::pin(async move {
        Ok(if is_admin(ctx) {
            query
        } else {
            query.filter(order_items::Column::Name.not_like("internal%"))
        })
    })
}

#[async_trait]
impl Dome for ListedOrdersDome {
    type Entity = orders::Entity;

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.association(Self::ITEMS)
            .association(Self::FIRST_ITEMS)
            .association(Self::SHOWN_ITEMS)
    }

    async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(ctx.extension::<AppUser>().is_some())
    }

    async fn before_find(
        &self,
        _ctx: &Context,
        query: &mut FindQuery<orders::Entity>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        query.filter(orders::Column::Title.not_like("legacy%"));
        query.order_by_desc(orders::Column::Created);
        Ok(())
    }
}

#[tokio::test]
async fn guide_places_for_conditions_run() {
    let db = support::db().await;
    let mut registry = Registry::new();
    registry.add(OrderItemsDome::new());
    registry.add(ListedOrdersDome);
    registry.verify();
    let ctx = Context::new(db.clone(), Arc::new(registry)).with_extension(AppUser {
        id: 1,
        admin: false,
    });
    let customer = support::insert_customer(&db, "Acme", true).await;
    let legacy = support::insert_order(&db, customer.id, "legacy 1").await;
    let closed = support::insert_order(&db, customer.id, "closed 1").await;
    let open = support::insert_order(&db, customer.id, "open 1").await;
    support::insert_item(&db, open.id, "Pen", 1).await;
    support::insert_item(&db, open.id, "internal", 4).await;
    support::insert_item(&db, open.id, "Paper", 5).await;
    let orders = ctx.repo::<ListedOrdersDome>();
    let rename = || orders::ActiveModel {
        title: Set("renamed".into()),
        ..Default::default()
    };

    let listed = orders
        .find()
        .filter(orders::Column::Title.not_like("closed%"))
        .contain(ListedOrdersDome::ITEMS)
        .contain(ListedOrdersDome::FIRST_ITEMS)
        .contain(ListedOrdersDome::SHOWN_ITEMS)
        .all()
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    let row = &listed[0];
    assert_eq!(row.id, open.id);
    let count = |items: HasManyOf<_, _>| row.related(items).unwrap().len();
    assert_eq!(count(ListedOrdersDome::ITEMS), 3);
    assert_eq!(count(ListedOrdersDome::FIRST_ITEMS), 1);
    assert_eq!(count(ListedOrdersDome::SHOWN_ITEMS), 2);

    orders.update(closed.id, rename()).await.unwrap();
    let hidden = orders.update(legacy.id, rename()).await;
    assert!(matches!(hidden, Err(RepoError::NotFound)), "{hidden:?}");
}

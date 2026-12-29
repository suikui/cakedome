//! The examples of the usage guide, run on SQLite so that they keep compiling.

#![allow(dead_code)]
#[path = "db_support/backend/mod.rs"]
mod backend;
#[path = "common/mod.rs"]
mod common;
#[path = "db_support/entities.rs"]
mod entities;
#[path = "db_support/support.rs"]
mod support;

use std::marker::PhantomData;
use std::sync::Arc;

use cakedome::association::{FinderFuture, LoadQuery};
use cakedome::observer::{Change, ChangeObserver};
use cakedome::prelude::*;
use cakedome::repo::{FindOptions, FindQuery};
use cakedome::schema::{FieldSchema, Schema};
use sea_orm::entity::prelude::*;
use sea_orm::{Condition, DerivePartialModel, JoinType, QueryOrder, QuerySelect, Set};
use serde_json::Map;
use serde_json::{Value, json};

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

    async fn before_delete(&self, _ctx: &Context, model: &orders::Model) -> Result<(), RepoError> {
        if model.customer_id == 0 {
            return Err(RepoError::Forbidden);
        }
        Ok(())
    }
}

/// The hooks that lock the order, and that keep an order with items.
mod locking {
    use super::*;

    pub struct OrdersDome;

    #[async_trait]
    impl Dome for OrdersDome {
        type Entity = orders::Entity;

        fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
            use orders::Column::{Created, IsActive, Modified};
            tracked(e, IsActive, Created, Modified)
        }

        async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
            Ok(ctx.extension::<AppUser>().is_some())
        }

        async fn before_save(
            &self,
            ctx: &Context,
            _am: &mut orders::ActiveModel,
            _mode: WriteMode,
            before: Option<&orders::Model>,
        ) -> Result<(), RepoError> {
            let Some(before) = before else {
                return Ok(()); // a new order
            };
            let current = ctx
                .repo::<OrdersDome>()
                .find()
                .filter(orders::Column::Id.eq(before.id))
                .lock_exclusive()
                .first()
                .await?;
            match current {
                Some(order) if !order.title.starts_with("closed") => Ok(()),
                _ => Err(RepoError::Forbidden),
            }
        }

        async fn before_delete(
            &self,
            ctx: &Context,
            order: &orders::Model,
        ) -> Result<(), RepoError> {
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
        tracing::info!(dome = change.dome, id = %change.id, kind = change.kind.as_str());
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
        ColumnType::Boolean => ("boolean", None),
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
    let registry = Arc::new(registry);
    assert!(registry.association("orders", "items").is_some());
    registry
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
        match tx.repo::<CustomersDome>().insert(customer).await {
            Ok(_) => {}
            Err(RepoError::Validation(errors)) => skipped.push(errors),
            Err(error) => return Err(error),
        }
    }
    tx.commit().await?;
    Ok(skipped)
}

/// Adds an order with SeaORM alone, and undoes it if it cannot be read back.
async fn insert_directly(
    ctx: &Context,
    order: orders::ActiveModel,
) -> Result<orders::Model, RepoError> {
    let tx = ctx.begin().await?;
    let result = order.insert(&tx.conn()).await;
    let order = tx.finish(result).await?;
    Ok(order)
}

/// Changes only the items of an order, unless someone has changed the order since `read_at`.
async fn add_item(
    ctx: &Context,
    order_id: i64,
    read_at: DateTimeUtc,
    item: order_items::ActiveModel,
) -> Result<(), RepoError> {
    let tx = ctx.begin().await?;
    let in_tx = tx.repo::<OrdersDome>();
    let current = in_tx
        .find()
        .filter(orders::Column::Id.eq(order_id))
        .lock_exclusive()
        .first()
        .await?
        .ok_or(RepoError::NotFound)?;
    if current.modified != read_at {
        return Err(RepoError::Conflict);
    }
    in_tx
        .has_many(OrdersDome::ITEMS, order_id)
        .insert(item)
        .await?;
    in_tx.touch(order_id).await?;
    tx.commit().await?;
    Ok(())
}

struct Fixture {
    db: support::TestDb,
    ctx: Context,
    customer: customers::Model,
    tag: master_tags::Model,
}

async fn fixture() -> Fixture {
    let db = support::db().await;
    let registry = build_registry();
    let ctx =
        Context::new(db.clone(), registry.clone()).with_extension(AppUser { id: 1, admin: true });
    let customer = support::insert_customer(&db, "Acme", true).await;
    let tag = support::insert_tag(&db, "t", true).await;
    Fixture {
        db,
        ctx,
        customer,
        tag,
    }
}

impl Fixture {
    /// An order with the item `Pen` and the tag.
    async fn order(&self) -> Result<orders::Model, RepoError> {
        let order = support::insert_order(&self.db, self.customer.id, "Second").await;
        support::insert_item(&self.db, order.id, "Pen", 1).await;
        support::insert_link(&self.db, order.id, self.tag.id, 7).await;
        Ok(order)
    }
}

#[tokio::test]
async fn guide_writing_examples_run() -> Result<(), RepoError> {
    let Fixture {
        db,
        ctx,
        customer,
        tag,
    } = fixture().await;

    let orders = ctx.repo::<OrdersDome>();
    let order = orders
        .insert(orders::ActiveModel {
            customer_id: Set(customer.id),
            title: Set("First".into()),
            ..Default::default()
        })
        .await?;

    let item = order_items::ActiveModel {
        name: Set("Pen".into()),
        seq: Set(1),
        ..Default::default()
    };
    let tx = ctx.begin().await?;
    let in_tx = tx.repo::<OrdersDome>();
    in_tx
        .has_many(OrdersDome::ITEMS, order.id)
        .insert(item)
        .await?;
    in_tx
        .belongs_to_many(OrdersDome::TAGS, order.id)
        .sync(vec![tag.id])
        .await?;
    tx.commit().await?;

    let tags = orders.belongs_to_many(OrdersDome::TAGS, order.id);
    tags.detach(vec![tag.id]).await?;
    tags.attach(vec![tag.id]).await?;

    let seq_5 = setting_order_tags::ActiveModel {
        seq: Set(5),
        ..Default::default()
    };
    tags.attach_with(vec![(tag.id, seq_5)]).await?;
    let link = tags.update_join(tag.id, Default::default()).await?;
    assert_eq!(link.seq, 5);

    let retired = support::insert_tag(&db, "retired", false).await;
    let refused = tags.attach(vec![retired.id]).await;
    assert!(
        matches!(refused, Err(RepoError::IndexedValidation { .. })),
        "{refused:?}"
    );

    let tx = ctx.begin().await?;
    let current = tx.repo::<OrdersDome>().get(order.id).await?;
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
        .await?; // Conflict if someone saved in between
    tx.commit().await?;
    assert_eq!(orders.get(order.id).await?.title, "Second");

    let read_at = orders.get(order.id).await?.modified;
    let washer = || order_items::ActiveModel {
        name: Set("Washer".into()),
        ..Default::default()
    };
    add_item(&ctx, order.id, read_at, washer()).await?;
    let late = add_item(&ctx, order.id, read_at, washer()).await;
    assert!(matches!(late, Err(RepoError::Conflict)), "{late:?}");
    let items = ctx.repo::<OrderItemsDome>().find().all().await?;
    assert_eq!(items.len(), 2);

    let names = ["Bolt", "Nut"].map(String::from);
    assert!(insert_all(&ctx, names).await?.is_empty());
    let customer = support::insert_customer(&db, "Direct", true).await;
    let direct = support::order_row(customer.id, "Direct");
    assert_eq!(insert_directly(&ctx, direct).await?.title, "Direct");

    let changes = orders::ActiveModel {
        title: Set("Third".into()),
        ..Default::default()
    };
    let item = &items[0];
    let tx = ctx.begin().await?;
    tx.repo::<OrdersDome>().update(order.id, changes).await?;
    tx.repo::<OrderItemsDome>().delete(item.id).await?;
    tx.commit().await?;

    let tx = ctx.begin_immediate().await?;
    let current = tx.repo::<OrdersDome>().get(order.id).await?;
    // decide from `current`, then save through `tx`
    tx.commit().await?;
    assert_eq!(current.title, "Third");
    Ok(())
}

#[tokio::test]
async fn guide_reading_examples_run() -> Result<(), RepoError> {
    let fixture = fixture().await;
    let order = fixture.order().await?;
    let untouched = support::insert_order(&fixture.db, fixture.customer.id, "legacy Second").await;
    let ctx = &fixture.ctx;

    let orders = ctx.repo::<OrdersDome>();
    let one = orders.get(order.id).await?;
    let recent = orders
        .find()
        .filter(orders::Column::Title.contains("Sec"))
        .order_by_desc(orders::Column::Created)
        .limit(20)
        .all()
        .await?;
    let latest = orders
        .find()
        .order_by_desc(orders::Column::Created)
        .first()
        .await?; // Option<Loaded<orders::Model>>
    let n = orders.find().count().await?;
    assert_eq!((recent.len(), latest.is_some(), n), (2, true, 2));

    let open = || {
        orders
            .find()
            .filter(orders::Column::Title.not_like("closed%"))
    };
    let total = open().count().await?;
    let page = open()
        .order_by_desc(orders::Column::Id)
        .limit(20)
        .all()
        .await?;
    assert_eq!((total, page.len()), (2, 2));

    let list = orders.to_json(&recent).await?;
    let json = orders.to_json_one(&Loaded::from(one)).await?;
    assert_eq!((&json["title"], list.len()), (&json!("Second"), 2));

    let rows = orders
        .find()
        .contain(OrdersDome::CUSTOMER)
        .contain(OrdersDome::ITEMS)
        .all()
        .await?;
    for row in &rows {
        let customer = row.related(OrdersDome::CUSTOMER).expect("contained"); // Option<&Loaded<..>>
        let items = row.related(OrdersDome::ITEMS).expect("contained"); // &[Loaded<..>]
        assert!(customer.is_some());
        assert_eq!(items.len(), usize::from(row.id == order.id));
    }
    let json = orders.to_json(&rows).await?;
    assert_eq!(json[0]["items"][0]["name"], "Pen");

    for with_items in [true, false] {
        let mut detailed = orders.find().order_by_desc(orders::Column::Created);
        if with_items {
            detailed = detailed.contain(OrdersDome::ITEMS);
        }
        let rows = detailed.all().await?;
        assert_eq!(rows[0].related(OrdersDome::ITEMS).is_ok(), with_items);
    }

    let rows = orders
        .find()
        .contain(OrdersDome::ITEMS.query(|q| {
            q.filter(order_items::Column::Name.eq("Pen"))
                .order_by_desc(order_items::Column::Id)
        }))
        .all()
        .await?;
    assert_eq!(rows.len(), 2);

    let items = orders.load(&recent, OrdersDome::ITEMS).await?; // order id -> Vec<order_items::Model>
    let pens = orders
        .load_where(&recent, OrdersDome::ITEMS, |q| {
            q.filter(order_items::Column::Name.eq("Pen"))
        })
        .await?;
    assert_eq!(items[&order.id], pens[&order.id]);

    let rows = orders.find().contain(OrdersDome::TAGS).all().await?;
    for tag in rows[0].related(OrdersDome::TAGS)? {
        let link = tag.join_data(OrdersDome::TAGS).expect("read through TAGS"); // &setting_order_tags::Model
        assert_eq!(link.seq, 7);
    }

    let with_items = orders.find().has(OrdersDome::ITEMS).all().await?;
    let with_pen = orders
        .find()
        .has_where(OrdersDome::ITEMS, order_items::Column::Name.eq("Pen"))
        .all()
        .await?;
    let untagged = orders.find().doesnt_have(OrdersDome::TAGS).all().await?;
    let id = |rows: &[Loaded<orders::Model>]| rows.iter().map(|row| row.id).collect::<Vec<_>>();
    assert_eq!(id(&with_items), [order.id]);
    assert_eq!(id(&with_pen), [order.id]);
    assert_eq!(id(&untagged), [untouched.id]);

    let rows = orders
        .find()
        .with_count(OrdersDome::ITEMS)
        .with_exists(OrdersDome::ITEMS)
        .all()
        .await?;
    for row in &rows {
        let count = row.count(OrdersDome::ITEMS)?; // u64
        let any = row.exists(OrdersDome::ITEMS)?; // bool
        assert_eq!(
            (count, any),
            if row.id == order.id {
                (1, true)
            } else {
                (0, false)
            }
        );
    }
    let json = orders.to_json(&rows).await?; // each with "items_count" and "items_exists"
    for (row, json) in rows.iter().zip(&json) {
        assert_eq!(json["items_count"], row.count(OrdersDome::ITEMS)?);
        assert_eq!(json["items_exists"], row.exists(OrdersDome::ITEMS)?);
    }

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
        .await?;
    assert_eq!(id(&by_customer), [untouched.id, order.id]);

    let mut read = Vec::new();
    let mut chunks = orders.find().contain(OrdersDome::ITEMS).chunk_by_id(500)?;
    while let Some(page) = chunks.next_page().await? {
        for order in &page {
            read.push(order.id);
        }
    }
    assert_eq!(read, [order.id, untouched.id]);

    orders.delete(untouched.id).await?;
    let trash = orders.find().only_deleted().all().await?; // only the deleted ones
    let all = orders.find().with_deleted().all().await?; // the deleted ones too
    assert_eq!((id(&trash), all.len()), (vec![untouched.id], 2));
    assert!(orders.can(Action::Delete).await?);
    Ok(())
}

#[derive(Debug, DerivePartialModel)]
#[sea_orm(entity = "orders::Entity")]
struct Choice {
    id: i64,
    title: String,
}

#[tokio::test]
async fn guide_seaorm_query_examples_run() -> Result<(), RepoError> {
    use sea_orm::sea_query::{Expr, ExprTrait};

    let fixture = fixture().await;
    let order = fixture.order().await?;
    let Fixture {
        db, ctx, customer, ..
    } = fixture;
    let orders = ctx.repo::<OrdersDome>();

    let per_customer: Vec<(i64, i64)> = orders
        .find()
        .into_select()
        .await?
        .select_only()
        .column(orders::Column::CustomerId)
        .column_as(orders::Column::Id.count(), "orders")
        .group_by(orders::Column::CustomerId)
        .into_tuple()
        .all(&ctx.conn())
        .await?;
    assert_eq!(per_customer, [(customer.id, 1)]);

    let choices: Vec<Choice> = orders
        .find()
        .into_select()
        .await?
        .order_by_asc(orders::Column::Title)
        .into_partial_model()
        .all(&ctx.conn())
        .await?;
    assert_eq!(
        (choices[0].id, choices[0].title.as_str()),
        (order.id, "Second")
    );

    let to_customer: RelationDef = orders::Entity::belongs_to(customers::Entity)
        .from(orders::Column::CustomerId)
        .to(customers::Column::Id)
        .into();
    let visible = ctx.repo::<CustomersDome>().scope(Action::View).await?;
    let titles_and_names: Vec<(String, String)> = orders
        .find()
        .into_select()
        .await?
        .join(JoinType::InnerJoin, to_customer)
        .filter(visible)
        .select_only()
        .column(orders::Column::Title)
        .column(customers::Column::Name)
        .into_tuple()
        .all(&ctx.conn())
        .await?;
    assert_eq!(
        titles_and_names,
        [("Second".to_string(), "Acme".to_string())]
    );

    let now = customer.created;
    let row = |name: &str, seq: i32| order_items::ActiveModel {
        order_id: Set(order.id),
        name: Set(name.into()),
        seq: Set(seq),
        is_active: Set(true),
        created: Set(now),
        modified: Set(now),
        ..Default::default()
    };
    let rows = [row("Ink", 2), row("Cap", 3)];
    if !ctx.repo::<OrderItemsDome>().can(Action::Add).await? {
        return Err(RepoError::Forbidden);
    }
    order_items::Entity::insert_many(rows)
        .exec_without_returning(&ctx.conn())
        .await?;

    let editable = ctx.repo::<OrderItemsDome>().scope(Action::Edit).await?;
    let moved = order_items::Entity::update_many()
        .col_expr(
            order_items::Column::Seq,
            Expr::col(order_items::Column::Seq).add(1),
        )
        .filter(editable)
        .filter(order_items::Column::OrderId.eq(order.id))
        .filter(order_items::Column::Seq.gte(2))
        .exec(&ctx.conn())
        .await?; // moved.rows_affected
    assert_eq!(moved.rows_affected, 2);
    let items = order_items::Entity::find().all(&*db).await?;
    let mut seqs: Vec<i32> = items.iter().map(|item| item.seq).collect();
    seqs.sort();
    assert_eq!(seqs, [1, 3, 4]);
    Ok(())
}

#[tokio::test]
async fn guide_request_data_examples_run() -> Result<(), RepoError> {
    let fixture = fixture().await;
    let order = fixture.order().await?;
    let orders = fixture.ctx.repo::<OrdersDome>();

    let mut columns = Map::new();
    columns.insert("title".into(), json!("Third"));
    let am = orders.patch(Some(order.id), &columns).await?; // set or change columns of `am` as needed
    let saved = orders.update(order.id, am).await?;
    assert_eq!(saved.title, "Third");

    let read_at = orders.get(order.id).await?.modified;
    columns.insert("title".into(), json!("Fourth"));
    let am = orders.patch(Some(order.id), &columns).await?;
    let saved = orders
        .update_if(order.id, am, orders::Column::Modified.eq(read_at))
        .await?;
    assert_eq!(saved.title, "Fourth");

    columns.insert("customer_id".into(), json!(fixture.customer.id));
    columns.insert("title".into(), json!(""));
    let am = orders.patch(None, &columns).await?;
    match orders.insert(am).await {
        Err(RepoError::Validation(errors)) => assert_eq!(errors.0["title"][0].code, "required"),
        other => panic!("{other:?}"),
    }
    Ok(())
}

#[tokio::test]
async fn guide_deleting_examples_run() -> Result<(), RepoError> {
    let fixture = fixture().await;
    let order = fixture.order().await?;
    let ctx = &fixture.ctx;
    let orders = ctx.repo::<OrdersDome>();

    let tx = ctx.begin().await?;
    let in_tx = tx.repo::<OrdersDome>();
    in_tx
        .has_many(OrdersDome::ITEMS, order.id)
        .delete_all()
        .await?;
    in_tx
        .belongs_to_many(OrdersDome::TAGS, order.id)
        .detach_all()
        .await?;
    in_tx.delete(order.id).await?;
    tx.commit().await?;

    let restored = orders.restore(order.id).await?;
    assert!(restored.is_active);
    orders.purge(order.id).await?;
    Ok(())
}

#[tokio::test]
async fn guide_locking_examples_run() -> Result<(), RepoError> {
    use locking::OrdersDome;

    let db = support::db().await;
    let mut registry = Registry::new();
    registry.add(OrdersDome);
    registry.verify();
    let ctx = Context::new(db.clone(), Arc::new(registry)).with_extension(AppUser {
        id: 1,
        admin: false,
    });
    let orders = ctx.repo::<OrdersDome>();
    let order = support::insert_order_of_new_customer(&db, "First").await;
    let title = |title: &str| orders::ActiveModel {
        title: Set(title.into()),
        ..Default::default()
    };

    let changes = title("closed");
    let tx = ctx.begin().await?;
    let in_tx = tx.repo::<OrdersDome>();
    in_tx
        .find()
        .filter(orders::Column::Id.eq(order.id))
        .lock_exclusive()
        .first()
        .await?
        .ok_or(RepoError::NotFound)?; // nothing was locked
    in_tx.update(order.id, changes).await?;
    tx.commit().await?;
    let refused = orders.update(order.id, title("Reopened")).await;
    assert!(matches!(refused, Err(RepoError::Forbidden)), "{refused:?}");

    let item = support::insert_item(&db, order.id, "Pen", 1).await;
    let refused = orders.delete(order.id).await;
    assert!(matches!(refused, Err(RepoError::Restricted)), "{refused:?}");
    order_items::Entity::delete_by_id(item.id)
        .exec(&*db)
        .await?;
    orders.delete(order.id).await?;
    Ok(())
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
            read_only("is_active", "boolean"),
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
mod from_request_data {
    use super::*;

    struct OrderItemsDome;

    #[async_trait]
    impl Dome for OrderItemsDome {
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

    struct OrdersDome;

    impl OrdersDome {
        const ITEMS: HasManyOf<Self, OrderItemsDome> =
            HasManyOf::new("items", order_items::Column::OrderId);
    }

    #[async_trait]
    impl Dome for OrdersDome {
        type Entity = orders::Entity;

        fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
            e.association(Self::ITEMS)
        }

        async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
            Ok(ctx.extension::<AppUser>().is_some())
        }
    }

    #[tokio::test]
    async fn guide_child_from_request_data_runs() -> Result<(), RepoError> {
        let db = support::db().await;
        let mut registry = Registry::new();
        tracked(
            registry.add(OrderItemsDome),
            order_items::Column::IsActive,
            order_items::Column::Created,
            order_items::Column::Modified,
        );
        registry.add(OrdersDome);
        registry.verify();
        let ctx = Context::new(db.clone(), Arc::new(registry)).with_extension(AppUser {
            id: 1,
            admin: false,
        });
        let order = support::insert_order_of_new_customer(&db, "First").await;
        let items = ctx.repo::<OrderItemsDome>();
        let orders = ctx.repo::<OrdersDome>();

        let mut columns = common::columns(json!({"name": "Pen", "seq": 1}));
        let am = ctx.repo::<OrderItemsDome>().patch(None, &columns).await?; // without `order_id`
        let item = orders
            .has_many(OrdersDome::ITEMS, order.id)
            .insert(am)
            .await?;
        assert_eq!((item.order_id, item.name.as_str()), (order.id, "Pen"));

        columns.insert("name".into(), json!("Pencil"));
        let am = items.patch(Some(item.id), &columns).await?;
        let of_order = orders.has_many(OrdersDome::ITEMS, order.id);
        let item = of_order.update(item.id, am).await?;
        assert_eq!((item.order_id, item.name.as_str()), (order.id, "Pencil"));

        columns.insert("order_id".into(), json!(order.id));
        match items.patch(None, &columns).await {
            Err(RepoError::Validation(errors)) => {
                assert_eq!(errors.0["order_id"][0].code, "read_only")
            }
            other => panic!("{other:?}"),
        }
        Ok(())
    }
}

/// Conditions by how far they reach: every read, or one association.
struct ListedOrdersDome;

impl ListedOrdersDome {
    const ITEMS: HasManyOf<Self, OrderItemsDome> =
        HasManyOf::new("items", order_items::Column::OrderId);
    pub const FIRST_ITEMS: HasManyOf<Self, OrderItemsDome> =
        HasManyOf::new("first_items", order_items::Column::OrderId).filter(first_items);
    pub const SHOWN_ITEMS: HasManyOf<Self, OrderItemsDome> =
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

    let open_orders = async || -> Result<Vec<Loaded<orders::Model>>, RepoError> {
        let open = orders
            .find()
            .filter(orders::Column::Title.not_like("closed%"))
            .all()
            .await?;
        Ok(open)
    };
    assert_eq!(open_orders().await.unwrap().len(), 1);

    orders.update(closed.id, rename()).await.unwrap();
    let hidden = orders.update(legacy.id, rename()).await;
    assert!(matches!(hidden, Err(RepoError::NotFound)), "{hidden:?}");
}

/// A condition that one caller leaves out.
mod legacy {
    use super::*;

    struct OrdersDome;

    /// Passed to read the orders of the old system too.
    struct WithLegacy;

    #[async_trait]
    impl Dome for OrdersDome {
        type Entity = orders::Entity;

        async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
            Ok(ctx.extension::<AppUser>().is_some())
        }

        async fn before_find(
            &self,
            _ctx: &Context,
            query: &mut FindQuery<orders::Entity>,
            options: &FindOptions,
            _primary: bool,
        ) -> Result<(), RepoError> {
            if options.contains::<WithLegacy>() {
                return Ok(());
            }
            query.filter(orders::Column::Title.not_like("legacy%"));
            Ok(())
        }
    }

    #[tokio::test]
    async fn guide_option_example_runs() -> Result<(), RepoError> {
        let db = support::db().await;
        let mut registry = Registry::new();
        registry.add(OrdersDome);
        registry.verify();
        let ctx = Context::new(db.clone(), Arc::new(registry)).with_extension(AppUser {
            id: 1,
            admin: false,
        });
        support::insert_order_of_new_customer(&db, "legacy 1").await;
        let orders = ctx.repo::<OrdersDome>();

        let every = orders.find().option(WithLegacy).all().await?;
        assert_eq!((every.len(), orders.find().count().await?), (1, 0));
        Ok(())
    }
}

/// The table the users are in, whose `can` reads the row of the user, and orders that keep who
/// made them.
mod members {
    use super::*;

    struct MembersDome;

    /// The orders of the users, with the user in `customer_id`.
    struct RequestsDome;

    impl RequestsDome {
        const CREATOR: BelongsToOf<Self, MembersDome> =
            BelongsToOf::new("creator", orders::Column::CustomerId);
    }

    #[async_trait]
    impl Dome for RequestsDome {
        type Entity = orders::Entity;

        fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
            use orders::Column::{Created, IsActive, Modified};
            tracked(e, IsActive, Created, Modified).association(Self::CREATOR)
        }

        async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
            Ok(ctx.extension::<AppUser>().is_some())
        }

        async fn before_save(
            &self,
            ctx: &Context,
            am: &mut orders::ActiveModel,
            _mode: WriteMode,
            _before: Option<&orders::Model>,
        ) -> Result<(), RepoError> {
            if let Some(user) = ctx.extension::<AppUser>()
                && am.customer_id.is_not_set()
            {
                am.customer_id = Set(user.id);
            }
            Ok(())
        }
    }

    #[async_trait]
    impl Dome for MembersDome {
        type Entity = customers::Entity;

        async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
            let Some(user) = ctx.extension::<AppUser>() else {
                return Ok(false);
            };
            let row = customers::Entity::find_by_id(user.id)
                .one(&ctx.conn())
                .await?;
            Ok(row.is_some_and(|row| row.is_active))
        }

        async fn row_access(&self, ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
            let Some(user) = ctx.extension::<AppUser>() else {
                return Err(RepoError::Forbidden);
            };
            if user.admin {
                return Ok(Condition::all());
            }
            Ok(Condition::all().add(customers::Column::Id.eq(user.id)))
        }
    }

    #[tokio::test]
    async fn guide_a_user_who_sees_their_own_row_can_be_the_creator() -> Result<(), RepoError> {
        let db = support::db().await;
        let mut registry = Registry::new();
        registry.add(MembersDome);
        registry.add(RequestsDome);
        registry.verify();
        let user = support::insert_customer(&db, "User", true).await;
        let other = support::insert_customer(&db, "Other", true).await;
        let ctx = Context::new(db.clone(), Arc::new(registry)).with_extension(AppUser {
            id: user.id,
            admin: false,
        });
        let requests = ctx.repo::<RequestsDome>();
        let request = orders::ActiveModel {
            title: Set("Holiday".into()),
            ..Default::default()
        };

        let saved = requests.insert(request.clone()).await?;
        assert_eq!(saved.customer_id, user.id);
        let of_other = orders::ActiveModel {
            customer_id: Set(other.id),
            ..request
        };
        match requests.insert(of_other).await {
            Err(RepoError::Validation(errors)) => {
                assert_eq!(errors.0["customer_id"][0].code, "invalid_ref");
            }
            other => panic!("{other:?}"),
        }
        Ok(())
    }

    #[tokio::test]
    async fn guide_permission_from_the_own_table_runs() -> Result<(), RepoError> {
        let db = support::db().await;
        let mut registry = Registry::new();
        registry.add(MembersDome);
        registry.verify();
        let registry = Arc::new(registry);
        let active = support::insert_customer(&db, "Active", true).await;
        let left = support::insert_customer(&db, "Left", false).await;
        for (id, allowed) in [(active.id, true), (left.id, false)] {
            let ctx = Context::new(db.clone(), registry.clone())
                .with_extension(AppUser { id, admin: false });
            assert_eq!(ctx.repo::<MembersDome>().can(Action::View).await?, allowed);
        }
        Ok(())
    }
}

/// Employees, who see themselves and each other's names, but not the managers.
mod staff {
    use super::*;
    use sea_orm::sea_query::{Expr, ExprTrait};

    mod employees {
        use sea_orm::entity::prelude::*;
        use serde::{Deserialize, Serialize};

        #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
        #[sea_orm(table_name = "employees")]
        pub struct Model {
            #[sea_orm(primary_key)]
            pub id: i64,
            pub name: String,
            pub boss_id: Option<i64>,
            pub is_secret: bool,
        }

        #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
        pub enum Relation {}

        impl ActiveModelBehavior for ActiveModel {}
    }

    struct EmployeesDome;

    #[async_trait]
    impl Dome for EmployeesDome {
        type Entity = employees::Entity;

        async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
            Ok(true)
        }

        async fn row_access(
            &self,
            _ctx: &Context,
            _action: Action,
        ) -> Result<Condition, RepoError> {
            Ok(Condition::all().add(employees::Column::IsSecret.eq(false)))
        }
    }

    #[tokio::test]
    async fn guide_self_join_example_runs() -> Result<(), RepoError> {
        let db = support::db().await;
        support::create_table(&db, employees::Entity).await;
        let mut registry = Registry::new();
        registry.add(EmployeesDome);
        registry.verify();
        let ctx = Context::new(db.clone(), Arc::new(registry));
        for (id, name, boss_id, is_secret) in [
            (1, "Secret", None, true),
            (2, "Lead", Some(1), false),
            (3, "Member", Some(2), false),
        ] {
            let row = employees::ActiveModel {
                id: Set(id),
                name: Set(name.into()),
                boss_id: Set(boss_id),
                is_secret: Set(is_secret),
            };
            employees::Entity::insert(row).exec(&*db).await?;
        }

        let to_boss = || -> RelationDef {
            employees::Entity::belongs_to(employees::Entity)
                .from(employees::Column::BossId)
                .to(employees::Column::Id)
                .into()
        };
        let scope = ctx.repo::<EmployeesDome>().scope(Action::View).await?;
        let not_narrowed: Vec<String> = ctx
            .repo::<EmployeesDome>()
            .find()
            .into_select()
            .await?
            .join_as(JoinType::InnerJoin, to_boss(), "boss")
            .filter(scope)
            .select_only()
            .column_as(Expr::col(("boss", employees::Column::Name)), "boss_name")
            .order_by_asc(employees::Column::Id)
            .into_tuple()
            .all(&ctx.conn())
            .await?;
        assert_eq!(not_narrowed, ["Secret", "Lead"], "the scope does not reach");

        let to_boss: RelationDef = employees::Entity::belongs_to(employees::Entity)
            .from(employees::Column::BossId)
            .to(employees::Column::Id)
            .into();
        let staff = ctx.repo::<EmployeesDome>();
        let visible = staff.find().subquery(employees::Column::Id).await?;
        let names_and_bosses: Vec<(String, String)> = staff
            .find()
            .into_select()
            .await?
            .join_as(JoinType::InnerJoin, to_boss, "boss")
            .filter(Expr::col(("boss", employees::Column::Id)).in_subquery(visible))
            .select_only()
            .column(employees::Column::Name)
            .column_as(Expr::col(("boss", employees::Column::Name)), "boss_name")
            .into_tuple()
            .all(&ctx.conn())
            .await?;
        assert_eq!(
            names_and_bosses,
            [("Member".to_string(), "Lead".to_string())]
        );
        Ok(())
    }
}

/// A column that no request may set, and that the code of the application changes.
mod approvals {
    use super::*;

    mod requests {
        use sea_orm::entity::prelude::*;
        use serde::{Deserialize, Serialize};

        #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
        #[sea_orm(table_name = "requests")]
        pub struct Model {
            #[sea_orm(primary_key)]
            pub id: i64,
            #[serde(skip_deserializing)]
            pub status: String,
            pub title: String,
        }

        #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
        pub enum Relation {}

        impl ActiveModelBehavior for ActiveModel {}
    }

    type RequestsDome = AppDome<requests::Entity>;

    #[tokio::test]
    async fn guide_column_set_only_by_code_example_runs() -> Result<(), RepoError> {
        let db = support::db().await;
        support::create_table(&db, requests::Entity).await;
        let mut registry = Registry::new();
        registry.add(RequestsDome::new());
        registry.verify();
        let ctx = Context::new(db.clone(), Arc::new(registry))
            .with_extension(AppUser { id: 1, admin: true });
        let requests = ctx.repo::<RequestsDome>();

        let columns = common::columns(json!({"title": "Holiday"}));
        let mut am = requests.patch(None, &columns).await?;
        am.status = Set("pending".into());
        let request = requests.insert(am).await?;

        let columns = common::columns(json!({"status": "approved"}));
        match requests.patch(Some(request.id), &columns).await {
            Err(RepoError::Validation(errors)) => {
                assert_eq!(errors.0["status"][0].code, "read_only");
            }
            other => panic!("{other:?}"),
        }

        let approved = requests::ActiveModel {
            status: Set("approved".into()),
            ..Default::default()
        };
        let request = requests.update(request.id, approved).await?;
        assert_eq!(
            requests.to_json_one(&request.into()).await?,
            json!({"id": 1, "title": "Holiday", "status": "approved"})
        );
        let schema = requests.schema().await?;
        let status = schema.fields.iter().find(|field| field.name == "status");
        let status = status.expect("shown in the schema");
        assert!(!status.insertable && !status.updatable);
        Ok(())
    }
}

/// The attributes of serde on an Entity, and a column that SeaORM reads as text.
mod json_of_a_column {
    use cakedome::prelude::*;
    use sea_orm::Set;
    use serde_json::json;
    use std::sync::Arc;

    use super::{AppUser, common, support};

    mod tickets {
        use sea_orm::entity::prelude::*;
        use serde::{Deserialize, Deserializer, Serialize};

        #[derive(
            Clone, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize,
        )]
        #[sea_orm(rs_type = "String", db_type = "String(StringLen::N(1))")]
        #[serde(rename_all = "snake_case")]
        pub enum Priority {
            #[sea_orm(string_value = "L")]
            Low,
            #[sea_orm(string_value = "H")]
            High,
        }

        #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
        #[sea_orm(table_name = "tickets")]
        #[serde(rename_all = "camelCase")]
        pub struct Model {
            #[sea_orm(primary_key)]
            pub id: i64,
            pub priority: Priority,
            #[serde(deserialize_with = "postal_code")]
            pub postal_code: String,
            #[sea_orm(column_type = "Inet", select_as = "text", save_as = "inet")]
            pub address: String,
        }

        fn postal_code<'de, D: Deserializer<'de>>(json: D) -> Result<String, D::Error> {
            let code = String::deserialize(json)?;
            match code.split_once('-') {
                Some((area, town)) if area.len() == 3 && town.len() == 4 => Ok(code),
                _ => Err(serde::de::Error::custom("use the form 100-0001")),
            }
        }

        #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
        pub enum Relation {}

        impl ActiveModelBehavior for ActiveModel {}
    }

    struct TicketsDome;

    #[async_trait]
    impl Dome for TicketsDome {
        type Entity = tickets::Entity;

        fn initialize(e: DomeConfig<'_, tickets::Entity>) -> DomeConfig<'_, tickets::Entity> {
            e.json_example(tickets::Column::PostalCode, json!("100-0001"))
        }

        async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
            Ok(ctx.extension::<AppUser>().is_some())
        }
    }

    #[tokio::test]
    async fn guide_json_of_a_column_example_runs() -> Result<(), RepoError> {
        let db = support::db().await;
        let mut registry = Registry::new();
        registry.add(TicketsDome);
        registry.verify();
        let ctx = Context::new(db.clone(), Arc::new(registry)).with_extension(AppUser {
            id: 1,
            admin: false,
        });
        let tickets = ctx.repo::<TicketsDome>();

        let columns = common::columns(json!({"priority": "high", "postalCode": "060-0001"}));
        let am = tickets.patch(Some(1), &columns).await?;
        assert_eq!(am.priority, Set(tickets::Priority::High));
        assert_eq!(am.postal_code, Set("060-0001".to_string()));
        let row = tickets::Model {
            id: 1,
            priority: tickets::Priority::Low,
            postal_code: "100-0001".to_string(),
            address: "10.0.0.1".to_string(),
        };
        assert_eq!(
            tickets.to_json_one(&row.into()).await?,
            json!({"id": 1, "priority": "low", "postalCode": "100-0001", "address": "10.0.0.1"})
        );

        let columns = common::columns(json!({"priority": "urgent", "postalCode": "0600001"}));
        match tickets.patch(Some(1), &columns).await {
            Err(RepoError::Validation(errors)) => assert_eq!(
                json!(errors),
                json!({
                    "postalCode": [{
                        "code": "type",
                        "params": {"detail": "use the form 100-0001"},
                        "message": "The value has an invalid format",
                    }],
                    "priority": [{
                        "code": "invalid_choice",
                        "params": {"choices": ["low", "high"]},
                        "message": "This value is not one of the choices",
                    }],
                })
            ),
            other => panic!("{other:?}"),
        }
        Ok(())
    }
}

/// Virtual fields, and the rows of their owner.
mod virtual_fields {
    use cakedome::prelude::*;
    use sea_orm::entity::prelude::*;
    use sea_orm::{Condition, Set};
    use serde_json::json;
    use std::sync::Arc;

    use super::{AppUser, support};

    mod users {
        use sea_orm::entity::prelude::*;
        use serde::{Deserialize, Serialize};

        #[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
        #[sea_orm(table_name = "users")]
        pub struct Model {
            #[sea_orm(primary_key)]
            pub id: i64,
            pub owner_id: i64,
            pub first_name: String,
            pub last_name: String,
            pub salary: Option<i64>,
        }

        #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
        pub enum Relation {}

        impl ActiveModelBehavior for ActiveModel {}
    }

    use users::Column;

    struct UsersDome;

    impl UsersDome {
        const FULL_NAME: VirtualField<users::Entity, String> = VirtualField::new("full_name");
    }

    const OWN_SALARY: VirtualField<users::Entity, Option<i64>> = VirtualField::new("own_salary");

    fn full_name<'a>(_ctx: &'a Context, row: &'a users::Model) -> VirtualFuture<'a, String> {
        Box::pin(async move { Ok(format!("{} {}", row.last_name, row.first_name)) })
    }

    fn own_salary<'a>(ctx: &'a Context, row: &'a users::Model) -> VirtualFuture<'a, Option<i64>> {
        let own = ctx
            .extension::<AppUser>()
            .is_some_and(|user| user.id == row.id);
        Box::pin(async move { Ok(if own { row.salary } else { None }) })
    }

    #[async_trait]
    impl Dome for UsersDome {
        type Entity = users::Entity;

        fn initialize(e: DomeConfig<'_, users::Entity>) -> DomeConfig<'_, users::Entity> {
            e.virtual_field(Self::FULL_NAME, |f| f.value(full_name))
                .virtual_field(OWN_SALARY, |f| f.value(own_salary))
        }

        async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
            Ok(ctx.extension::<AppUser>().is_some())
        }

        async fn row_access(&self, ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
            let Some(user) = ctx.extension::<AppUser>() else {
                return Err(RepoError::Forbidden); // not reached: `can` refuses them first
            };
            Ok(Condition::all().add(Column::OwnerId.eq(user.id)))
        }

        async fn column_access(
            &self,
            _ctx: &Context,
        ) -> Result<ColumnAccess<users::Entity>, RepoError> {
            Ok(ColumnAccess::all().hide(Column::Salary))
        }
    }

    #[tokio::test]
    async fn guide_virtual_field_examples_run() -> Result<(), RepoError> {
        let db = support::db().await;
        support::create_table(&db, users::Entity).await;
        let mut registry = Registry::new();
        registry.add(UsersDome);
        registry.verify();
        let ctx = Context::new(db.clone(), Arc::new(registry)).with_extension(AppUser {
            id: 1,
            admin: false,
        });
        for (id, owner_id) in [(1, 1), (2, 1), (3, 2)] {
            let row = users::ActiveModel {
                id: Set(id),
                owner_id: Set(owner_id),
                first_name: Set("Ada".into()),
                last_name: Set("Lovelace".into()),
                salary: Set(Some(100)),
            };
            users::Entity::insert(row).exec(&*db).await?;
        }

        let users = ctx.repo::<UsersDome>();
        let rows = users.find().order_by_asc(Column::Id).all().await?;
        let shown: Vec<_> = users
            .to_json(&rows)
            .await?
            .iter()
            .map(|row| (row["full_name"].clone(), row["own_salary"].clone()))
            .collect();
        assert_eq!(
            shown,
            [
                (json!("Lovelace Ada"), json!(100)),
                (json!("Lovelace Ada"), json!(null)),
            ]
        );
        Ok(())
    }
}

/// Another association for one screen.
mod screens {
    use super::*;

    struct CorporateScreen;

    struct ProductItemsDome;

    impl ProductItemsDome {
        const PRODUCT: BelongsToOf<Self, TagsDome> =
            BelongsToOf::new("product", order_items::Column::TagId);
    }

    #[async_trait]
    impl Dome for ProductItemsDome {
        type Entity = order_items::Entity;

        fn initialize(
            e: DomeConfig<'_, order_items::Entity>,
        ) -> DomeConfig<'_, order_items::Entity> {
            e.association(Self::PRODUCT)
        }

        async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
            Ok(ctx.extension::<AppUser>().is_some())
        }
    }

    struct OrdersDome;

    impl OrdersDome {
        const CUSTOMER: BelongsToOf<Self, CustomersDome> =
            BelongsToOf::new("customer", orders::Column::CustomerId);
        const CORPORATE_CUSTOMER: BelongsToOf<Self, CustomersDome> =
            BelongsToOf::new("corporate_customer", orders::Column::CustomerId);
        const ITEMS: HasManyOf<Self, ProductItemsDome> =
            HasManyOf::new("items", order_items::Column::OrderId);
    }

    impl OrdersDome {
        fn customer_for(ctx: &Context) -> BelongsToOf<Self, CustomersDome> {
            if ctx.extension::<CorporateScreen>().is_some() {
                Self::CORPORATE_CUSTOMER
            } else {
                Self::CUSTOMER
            }
        }
    }

    #[async_trait]
    impl Dome for OrdersDome {
        type Entity = orders::Entity;

        fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
            e.association(Self::CUSTOMER)
                .association(Self::CORPORATE_CUSTOMER)
                .association(Self::ITEMS)
        }

        async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
            Ok(ctx.extension::<AppUser>().is_some())
        }

        fn default_contain(&self, ctx: &Context) -> Vec<&'static str> {
            vec![Self::customer_for(ctx).name(), "items.product"]
        }
    }

    fn context(db: &DatabaseConnection) -> Context {
        let mut registry = Registry::new();
        registry.add(CustomersDome::new());
        registry.add(TagsDome::new());
        registry.add(ProductItemsDome);
        registry.add(OrdersDome);
        registry.verify();
        Context::new(db.clone(), Arc::new(registry)).with_extension(AppUser {
            id: 1,
            admin: false,
        })
    }

    #[tokio::test]
    async fn guide_default_contain_example_runs() -> Result<(), RepoError> {
        let db = support::db().await;
        let ctx = context(&db);
        let order = support::insert_order_of_new_customer(&db, "First").await;
        support::insert_item(&db, order.id, "Pen", 1).await;

        let order = ctx.repo::<OrdersDome>().get_detail(order.id).await?;
        assert!(order.related(OrdersDome::CUSTOMER)?.is_some());
        let items = order.related(OrdersDome::ITEMS)?;
        assert!(items[0].related(ProductItemsDome::PRODUCT)?.is_none());

        let ctx = ctx.with_extension(CorporateScreen);
        let order = ctx.repo::<OrdersDome>().get_detail(order.id).await?;
        assert!(order.related(OrdersDome::CORPORATE_CUSTOMER)?.is_some());
        assert!(order.related(OrdersDome::CUSTOMER).is_err());
        Ok(())
    }

    /// The associations that this list offers.
    const CHOICES: [&str; 3] = ["customer", "items", "items.product"];

    #[tokio::test]
    async fn guide_contain_path_example_runs() -> Result<(), RepoError> {
        let db = support::db().await;
        let ctx = context(&db);
        let order = support::insert_order_of_new_customer(&db, "First").await;
        support::insert_item(&db, order.id, "Pen", 1).await;
        let orders = ctx.repo::<OrdersDome>();
        let chosen: Vec<String> = ["items.product", "corporate_customer"]
            .map(String::from)
            .to_vec();

        let mut listed = orders.find();
        for path in chosen
            .iter()
            .filter(|path| CHOICES.contains(&path.as_str()))
        {
            listed = listed.contain_path(path);
        }
        let rows = listed.all().await?;

        let items = rows[0].related(OrdersDome::ITEMS)?;
        assert!(items[0].related(ProductItemsDome::PRODUCT)?.is_none());
        assert!(rows[0].related(OrdersDome::CORPORATE_CUSTOMER).is_err());
        Ok(())
    }

    /// The columns that this list can be ordered by.
    const SORTS: [&str; 2] = ["title", "customer.name"];

    #[tokio::test]
    async fn guide_order_by_path_example_runs() -> Result<(), RepoError> {
        let db = support::db().await;
        let ctx = context(&db);
        for name in ["Ant", "Zoo"] {
            let customer = support::insert_customer(&db, name, true).await;
            support::insert_order(&db, customer.id, "First").await;
        }
        let orders = ctx.repo::<OrdersDome>();
        let sort = String::from("customer.name");

        let mut listed = orders.find();
        if SORTS.contains(&sort.as_str()) {
            listed = listed.order_by_path(&sort, sea_orm::Order::Asc);
        }
        let rows = listed.order_by_desc(orders::Column::Id).all().await?;

        assert!(rows[0].id < rows[1].id, "Ant is the older one");
        Ok(())
    }

    #[tokio::test]
    async fn guide_filter_path_example_runs() -> Result<(), RepoError> {
        use cakedome::repo::PathFilter;
        use sea_orm::ExprTrait;

        let db = support::db().await;
        let ctx = context(&db);
        let mut ids = Vec::new();
        for (customer, items) in [
            ("Yamada", &["Pen"][..]),
            ("Tanaka", &[]),
            ("Tanaka", &["Ink", "Pen"]),
            ("Tanaka", &["Pen", "Ink"]),
        ] {
            let customer = support::insert_customer(&db, customer, true).await;
            let order = support::insert_order(&db, customer.id, "First").await;
            for (seq, item) in (1..).zip(items) {
                support::insert_item(&db, order.id, item, seq).await;
            }
            ids.push(order.id);
        }
        let orders = ctx.repo::<OrdersDome>();
        let name = String::from("Yamada");

        let filter = PathFilter::any()
            .column("customer.name", move |column| column.eq(name.as_str()))
            .doesnt_have("items", PathFilter::all())
            .has(
                "items",
                PathFilter::all()
                    .column("name", |column| column.eq("Pen"))
                    .column("seq", |column| column.gt(1)),
            );
        let rows = orders.find().filter_path(filter).all().await?;

        let mut found: Vec<_> = rows.iter().map(|row| row.id).collect();
        found.sort_unstable();
        assert_eq!(found, ids[..3]);
        Ok(())
    }
}

/// Hooks that need a table or a service of their own; compiled only.
mod hooks {
    use super::*;

    mod lines {
        use sea_orm::entity::prelude::*;
        use serde::{Deserialize, Serialize};

        #[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
        #[sea_orm(table_name = "lines")]
        pub struct Model {
            #[sea_orm(primary_key)]
            pub id: i64,
            pub quantity: i64,
            pub price: i64,
            pub amount: i64,
        }

        #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
        pub enum Relation {}

        impl ActiveModelBehavior for ActiveModel {}
    }

    fn set_amount(am: &mut lines::ActiveModel) {
        if let (Some(quantity), Some(price)) = (am.quantity.try_as_ref(), am.price.try_as_ref()) {
            am.amount = Set(quantity * price); // also when only the price changes
        }
    }

    #[derive(Debug, thiserror::Error)]
    #[error("out of stock")]
    struct StockError;

    struct StockClient;

    impl StockClient {
        async fn reserve(&self, _sku: &str, _quantity: i64) -> Result<(), StockError> {
            Err(StockError)
        }
    }

    async fn reserve(stock_client: &StockClient, sku: &str) -> Result<(), RepoError> {
        stock_client.reserve(sku, 3).await.map_err(RepoError::app)?;
        Ok(())
    }

    #[allow(unused_variables)]
    async fn add(orders: &Repo<'_, OrdersDome>, am: orders::ActiveModel) {
        match orders.insert(am).await {
            Err(RepoError::App(error)) if error.is::<StockError>() => { /* the stock service failed */
            }
            other => { /* ... */ }
        }
    }

    async fn add_and_log(orders: &Repo<'_, OrdersDome>, am: orders::ActiveModel) {
        let saved = orders.insert(am).await;
        if let Err(RepoError::Db(error)) = &saved {
            tracing::error!(%error, "could not save the order");
        }
    }

    #[allow(unused_variables)]
    fn request_context(db: DatabaseConnection, registry: Arc<Registry>, user: AppUser) {
        let ctx = Context::new(db, registry)
            .with_extension(user)
            .with_extension(RequestInfo {
                locale: "ja".into(),
            });
        let locale = ctx.extension::<RequestInfo>().map(|r| r.locale.as_str());
    }
}

/// What SQLite does not have; compiled only.
mod other_databases {
    use super::*;

    async fn read_at_one_time(ctx: &Context) -> Result<Vec<Loaded<orders::Model>>, RepoError> {
        let tx = ctx
            .begin_with(sea_orm::IsolationLevel::RepeatableRead)
            .await?;
        let rows = tx
            .repo::<OrdersDome>()
            .find()
            .with_count(OrdersDome::ITEMS)
            .all()
            .await?;
        tx.commit().await?;
        Ok(rows)
    }

    async fn mysql(url: String) -> Result<DatabaseConnection, DbErr> {
        use sea_orm::{ConnectOptions, Database, sqlx::Executor as _};

        let mut options = ConnectOptions::new(url);
        options.map_sqlx_mysql_pool_opts(|pool| {
            pool.after_connect(|conn, _| {
                Box::pin(async move {
                    conn.execute("SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED")
                        .await?;
                    Ok(())
                })
            })
        });
        let db = Database::connect(options).await?;
        Ok(db)
    }
}

/// The code without comments, white space and the commas rustfmt adds when it breaks a line.
fn squeeze(code: &str) -> String {
    let mut squeezed = String::new();
    for line in code.lines() {
        let line = line.split("//").next().unwrap_or_default();
        let mut rest = line;
        while let Some((before, after)) = rest.split_once("/*") {
            squeezed.extend(before.split_whitespace());
            rest = after.split_once("*/").map_or("", |(_, after)| after);
        }
        squeezed.extend(rest.split_whitespace());
    }
    [")", "]", "}"].iter().fold(squeezed, |code, close| {
        code.replace(&format!(",{close}"), close)
    })
}

/// The parts of the rust examples, with the line of the example. A blank line, a line with only a
/// comment and an import end a part, and the braces that close it are left out: the test may go on
/// where the example stops.
fn example_parts(guide: &str) -> Vec<(usize, String)> {
    let mut parts = Vec::new();
    let mut lines = guide.lines().enumerate();
    while let Some((start, line)) = lines.next() {
        if line.trim_start() != "```rust" {
            continue;
        }
        let example: Vec<&str> = lines
            .by_ref()
            .map(|(_, line)| line.trim())
            .take_while(|line| *line != "```")
            .collect();
        let mut part = String::new();
        for line in example.into_iter().chain([""]) {
            let import = line.starts_with("use ");
            if import || line.is_empty() || line.starts_with("//") {
                parts.push((start + 1, std::mem::take(&mut part)));
            }
            if import {
                parts.push((start + 1, line.to_string()));
            } else {
                part.push_str(line);
                part.push('\n');
            }
        }
    }
    parts
        .into_iter()
        .map(|(line, part)| (line, squeeze(&part).trim_end_matches('}').to_string()))
        .filter(|(_, part)| !part.is_empty())
        .collect()
}

#[test]
fn every_example_of_the_guide_is_in_this_file() {
    let here = squeeze(include_str!("guide.rs"));
    for (name, guide) in [
        ("guide.md", include_str!("../docs/guide.md")),
        ("guide.ja.md", include_str!("../docs/guide.ja.md")),
    ] {
        let parts = example_parts(guide);
        assert!(parts.len() > 100, "{name}: {}", parts.len());
        let missing: Vec<_> = parts
            .iter()
            .filter(|(_, part)| !here.contains(part.as_str()))
            .collect();
        assert!(missing.is_empty(), "{name}: {missing:#?}");
    }
}

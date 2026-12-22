//! `cakedome::schema`: the schema of an entity for the current Identity, from `Repo::schema`,
//! `Repo::new_schema` and `layer::schema_for_response`, compared as typed values.

use crate::common::Conventions;
use std::sync::Arc;

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, HasOneOf, ManyToManyOf};
use cakedome::dome::{DefaultDome, Dome, DomeConfig};
use cakedome::key::KeyKind;
use cakedome::layer::{self, ContainTree, SchemaUsage};
use cakedome::policy::{BasicIdentity, ColumnAccess};
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnType, DatabaseConnection};

use crate::common::registry;
use crate::entities::{
    configs, countries, customer_billings, customers, documents, master_tags, measures,
    order_items, orders, prices, setting_order_tags,
};
use crate::schema_view::{
    ALL_PERMISSIONS, BelongsTo, Entity, Field, Nested, Relation, belongs_to, entity, field, fields,
    id_field, managed, names, nested, permissions, relation_names, relations, string,
};
use crate::support::{db, identity};

type Billings = DefaultDome<customer_billings::Entity>;
type Tags = DefaultDome<master_tags::Entity>;
type OrderTags = DefaultDome<setting_order_tags::Entity>;
type Countries = DefaultDome<countries::Entity>;

const LINK_TAG: BelongsToOf<OrderTags, Tags> =
    BelongsToOf::new("tag", setting_order_tags::Column::TagId);

struct CustomersDome;

impl CustomersDome {
    const ORDERS: HasManyOf<Self, OrdersDome> =
        HasManyOf::new("orders", orders::Column::CustomerId);
    const BILLING: HasOneOf<Self, Billings> =
        HasOneOf::new("billing", customer_billings::Column::CustomerId);
}

impl Dome for CustomersDome {
    type Entity = customers::Entity;

    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.conventions()
            .association(Self::ORDERS)
            .association(Self::BILLING)
    }
}

struct OrdersDome;

impl OrdersDome {
    const CUSTOMER: BelongsToOf<Self, CustomersDome> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    const ITEMS: HasManyOf<Self, ItemsDome> = HasManyOf::new("items", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, OrderTags, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

impl Dome for OrdersDome {
    type Entity = orders::Entity;

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .display_field(orders::Column::Title)
            .association(Self::CUSTOMER)
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        vec!["customer", "items", "items.tag"]
    }
}

struct ItemsDome;

impl ItemsDome {
    const TAG: BelongsToOf<Self, Tags> = BelongsToOf::new("tag", order_items::Column::TagId);
}

impl Dome for ItemsDome {
    type Entity = order_items::Entity;

    fn initialize(e: DomeConfig<'_, order_items::Entity>) -> DomeConfig<'_, order_items::Entity> {
        e.conventions().association(Self::TAG)
    }
}

/// Orders whose title is read-only and whose `created` cannot be read.
struct GuardedOrders;

impl GuardedOrders {
    const CUSTOMER: BelongsToOf<Self, CustomersDome> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
}

#[async_trait]
impl Dome for GuardedOrders {
    type Entity = orders::Entity;

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::CUSTOMER)
    }

    async fn column_access(&self, _: &Context) -> Result<ColumnAccess<orders::Entity>, RepoError> {
        Ok(ColumnAccess::all()
            .read_only(orders::Column::Title)
            .hide(orders::Column::Created))
    }
}

fn full_registry() -> Registry {
    let mut r = registry();
    r.add(CustomersDome);
    r.add(Billings::new()).conventions();
    r.add(OrdersDome);
    r.add(ItemsDome);
    r.add(Tags::new()).conventions();
    r.add(OrderTags::new()).conventions().association(LINK_TAG);
    r.add(Countries::new()).conventions();
    r.add(DefaultDome::<prices::Entity>::new()).conventions();
    r.add(DefaultDome::<configs::Entity>::new()).conventions();
    r.add(DefaultDome::<measures::Entity>::new()).conventions();
    r.add(DefaultDome::<documents::Entity>::new()).conventions();
    r.verify();
    r
}

const ALL: &[&str] = &[
    "entity.customers.*",
    "entity.customer_billings.*",
    "entity.orders.*",
    "entity.order_items.*",
    "entity.master_tags.*",
    "entity.setting_order_tags.*",
    "entity.countries.*",
    "entity.prices.*",
    "entity.configs.*",
    "entity.measures.*",
    "entity.documents.*",
];

const NO_CUSTOMERS: &[&str] = &[
    "entity.orders.*",
    "entity.order_items.*",
    "entity.master_tags.*",
    "entity.setting_order_tags.*",
];

const NO_TAGS: &[&str] = &[
    "entity.customers.*",
    "entity.orders.*",
    "entity.order_items.*",
    "entity.setting_order_tags.*",
];

fn context_on(db: &DatabaseConnection, patterns: &[&str], registry: Arc<Registry>) -> Context {
    Context::new(identity(patterns), db.clone(), registry)
}

fn context(db: &DatabaseConnection, patterns: &[&str]) -> Context {
    context_on(db, patterns, Arc::new(full_registry()))
}

fn big_integer(name: &'static str) -> Field<'static> {
    Field::new(name, ColumnType::BigInteger)
}

#[tokio::test]
async fn the_schema_of_existing_rows() {
    let db = db().await;
    let ctx = context(&db, ALL);

    let schema = ctx
        .repo::<OrdersDome>()
        .schema()
        .contain(OrdersDome::CUSTOMER)
        .contain(OrdersDome::ITEMS)
        .contain(OrdersDome::TAGS)
        .build()
        .await
        .unwrap();

    assert_eq!(
        entity(&schema),
        Entity {
            name: "orders",
            display_field: "title",
            key: KeyKind::BigInteger,
        }
    );
    assert_eq!(
        fields(&schema.fields),
        [
            id_field(),
            big_integer("customer_id"),
            Field::new("title", string(50)),
            managed("created"),
            managed("modified"),
        ]
    );
    assert_eq!(
        belongs_to(&schema.belongs_to),
        [BelongsTo::new("customer", "customer_id", "customers")]
    );
    assert_eq!(
        relations(&schema),
        [
            Relation::HasMany {
                name: "items",
                foreign_key: "order_id",
                target: "order_items",
                schema: Nested {
                    name: "order_items",
                    fields: vec![
                        id_field(),
                        Field::new("name", string(50)),
                        big_integer("tag_id").nullable(),
                        Field::new("seq", ColumnType::Integer),
                        managed("created"),
                        managed("modified"),
                    ],
                    belongs_to: vec![BelongsTo::new("tag", "tag_id", "master_tags")],
                    permissions: ALL_PERMISSIONS,
                },
            },
            Relation::ManyToMany {
                name: "tags",
                target: "master_tags",
                through: "setting_order_tags",
                join_schema: Nested {
                    name: "setting_order_tags",
                    fields: vec![
                        id_field(),
                        Field::new("seq", ColumnType::Integer),
                        Field::new("note", string(50)).nullable(),
                    ],
                    belongs_to: Vec::new(),
                    permissions: ALL_PERMISSIONS,
                },
            },
        ]
    );
    assert_eq!(permissions(&schema.permissions), ALL_PERMISSIONS);

    let items = names(&nested(&schema, "items").fields);
    assert!(!items.contains(&"order_id"), "{items:?}");
    let links = names(&nested(&schema, "tags").fields);
    assert!(
        !links.contains(&"order_id") && !links.contains(&"tag_id"),
        "{links:?}"
    );
}

#[tokio::test]
async fn a_has_one_and_a_has_many() {
    let db = db().await;
    let ctx = context(&db, ALL);

    let schema = ctx
        .repo::<CustomersDome>()
        .schema()
        .contain(CustomersDome::BILLING)
        .contain(CustomersDome::ORDERS)
        .build()
        .await
        .unwrap();

    let all = relations(&schema);
    assert_eq!(
        all[0],
        Relation::HasOne {
            name: "billing",
            foreign_key: "customer_id",
            target: "customer_billings",
            schema: Nested {
                name: "customer_billings",
                fields: vec![
                    id_field(),
                    Field::new("billing_name", string(50)),
                    Field::new("address", string(100)).nullable(),
                    managed("created"),
                    managed("modified"),
                ],
                belongs_to: Vec::new(),
                permissions: ALL_PERMISSIONS,
            },
        }
    );
    let Relation::HasMany {
        name,
        foreign_key,
        target,
        schema: orders,
    } = &all[1]
    else {
        panic!("{:?}", all[1]);
    };
    assert_eq!(
        (*name, *foreign_key, *target),
        ("orders", "customer_id", "orders")
    );
    let child: Vec<&str> = orders.fields.iter().map(|f| f.name).collect();
    assert_eq!(child, ["id", "title", "created", "modified"]);
    assert_eq!(orders.name, "orders");
    assert!(orders.belongs_to.is_empty(), "{:?}", orders.belongs_to);
}

#[tokio::test]
async fn types_and_sizes_follow_the_column_types() {
    let db = db().await;
    let ctx = context(&db, ALL);

    let prices = ctx
        .repo::<DefaultDome<prices::Entity>>()
        .schema()
        .build()
        .await
        .unwrap();
    let configs = ctx
        .repo::<DefaultDome<configs::Entity>>()
        .schema()
        .build()
        .await
        .unwrap();
    let measures = ctx
        .repo::<DefaultDome<measures::Entity>>()
        .schema()
        .build()
        .await
        .unwrap();
    let documents = ctx
        .repo::<DefaultDome<documents::Entity>>()
        .schema()
        .build()
        .await
        .unwrap();

    let decimal = |precision, scale| ColumnType::Decimal(Some((precision, scale)));
    assert_eq!(
        fields(&prices.fields),
        [
            id_field(),
            Field::new("amount", decimal(10, 2)),
            Field::new("discount", decimal(5, 2)).nullable(),
        ]
    );
    assert_eq!(
        fields(&configs.fields),
        [
            id_field(),
            Field::new("data", ColumnType::Json),
            Field::new("extra", ColumnType::Json).nullable(),
        ]
    );
    assert_eq!(
        fields(&measures.fields),
        [
            id_field(),
            Field::new("ratio", ColumnType::Double),
            Field::new("weight", ColumnType::Double).nullable(),
        ]
    );
    assert_eq!(
        entity(&documents),
        Entity {
            name: "documents",
            display_field: "id",
            key: KeyKind::Uuid,
        }
    );
    assert_eq!(
        fields(&documents.fields),
        [
            Field::new("id", ColumnType::Uuid).read_only(),
            Field::new("folder_id", ColumnType::Uuid).nullable(),
            Field::new("title", string(50)),
        ]
    );
    assert!(documents.relations.is_empty(), "{:?}", documents.relations);
    assert_eq!(permissions(&documents.permissions), ALL_PERMISSIONS);
}

#[tokio::test]
async fn primary_keys_are_read_only_in_both_new_and_existing_schemas() {
    let db = db().await;
    let ctx = context(&db, ALL);
    let repo = ctx.repo::<Countries>();

    let existing = repo.schema().build().await.unwrap();
    let adding = repo.new_schema().build().await.unwrap();

    assert_eq!(field(&existing.fields, "id"), id_field());
    assert_eq!(field(&adding.fields, "id"), id_field());
    assert_eq!(existing.entity.key, KeyKind::BigInteger);
}

#[tokio::test]
async fn the_default_contain_stops_at_an_unusable_level() {
    let db = db().await;

    let full = context(&db, ALL)
        .repo::<OrdersDome>()
        .schema()
        .build()
        .await
        .unwrap();
    let ctx = context(&db, NO_CUSTOMERS);
    let no_customers = ctx.repo::<OrdersDome>().schema().build().await.unwrap();
    let ctx = context(&db, NO_TAGS);
    let no_tags = ctx.repo::<OrdersDome>().schema().build().await.unwrap();

    let ctx = context(&db, &["entity.orders.*", "entity.customers.*"]);
    let no_items = ctx.repo::<OrdersDome>().schema().build().await.unwrap();

    for schema in [&full, &no_customers, &no_tags] {
        assert_eq!(relation_names(schema), ["items"]);
    }
    assert!(no_items.relations.is_empty(), "{:?}", no_items.relations);
}

#[tokio::test]
async fn belongs_to_lists_the_usable_associations_of_the_shown_foreign_keys() {
    let db = db().await;
    let customer = || BelongsTo::new("customer", "customer_id", "customers");
    let tag = || BelongsTo::new("tag", "tag_id", "master_tags");

    let full = context(&db, ALL);
    let schema = full.repo::<OrdersDome>().schema().build().await.unwrap();
    let new = full
        .repo::<OrdersDome>()
        .new_schema()
        .contain(OrdersDome::TAGS)
        .build()
        .await
        .unwrap();
    let link = full.repo::<OrderTags>().schema().build().await.unwrap();
    assert_eq!(belongs_to(&schema.belongs_to), [customer()]);
    assert_eq!(belongs_to(&nested(&schema, "items").belongs_to), [tag()]);
    assert_eq!(belongs_to(&new.belongs_to), [customer()]);
    assert!(nested(&new, "tags").belongs_to.is_empty());
    assert_eq!(belongs_to(&link.belongs_to), [tag()]);

    let ctx = context(&db, NO_CUSTOMERS);
    let no_customers = ctx.repo::<OrdersDome>().schema().build().await.unwrap();
    assert!(no_customers.belongs_to.is_empty());
    assert_eq!(
        field(&no_customers.fields, "customer_id"),
        big_integer("customer_id")
    );

    let ctx = context(&db, NO_TAGS);
    let no_tags = ctx.repo::<OrdersDome>().schema().build().await.unwrap();
    let items = nested(&no_tags, "items");
    assert_eq!(belongs_to(&no_tags.belongs_to), [customer()]);
    assert!(items.belongs_to.is_empty());
    assert_eq!(
        field(&items.fields, "tag_id"),
        big_integer("tag_id").nullable()
    );
}

#[tokio::test]
async fn an_explicit_contain_keeps_its_order_and_drops_a_repeat() {
    let db = db().await;
    let ctx = context(&db, ALL);

    let schema = ctx
        .repo::<OrdersDome>()
        .schema()
        .contain(OrdersDome::TAGS)
        .contain(OrdersDome::CUSTOMER)
        .contain(OrdersDome::ITEMS)
        .contain(OrdersDome::TAGS)
        .build()
        .await
        .unwrap();

    assert_eq!(relation_names(&schema), ["tags", "items"]);
    assert_eq!(
        belongs_to(&schema.belongs_to),
        [BelongsTo::new("customer", "customer_id", "customers")]
    );
}

#[tokio::test]
async fn an_explicit_contain_must_be_registered_and_usable() {
    let db = db().await;
    let ctx = context(&db, ALL);
    let ghost: BelongsToOf<OrdersDome, CustomersDome> =
        BelongsToOf::new("ghost", orders::Column::CustomerId);
    let other_kind: HasManyOf<OrdersDome, ItemsDome> =
        HasManyOf::new("customer", order_items::Column::OrderId);

    let unknown = ctx
        .repo::<OrdersDome>()
        .schema()
        .contain(ghost)
        .build()
        .await;
    let differs = ctx
        .repo::<OrdersDome>()
        .schema()
        .contain(other_kind)
        .build()
        .await;
    let limited = context(&db, NO_CUSTOMERS);
    let unusable = limited
        .repo::<OrdersDome>()
        .schema()
        .contain(OrdersDome::CUSTOMER)
        .build()
        .await;

    assert!(matches!(unknown, Err(RepoError::Db(_))), "{unknown:?}");
    assert!(matches!(differs, Err(RepoError::Db(_))), "{differs:?}");
    assert!(
        matches!(unusable, Err(RepoError::Forbidden)),
        "{unusable:?}"
    );
}

#[tokio::test]
async fn an_unregistered_dome_is_not_registered() {
    let db = db().await;
    let mut r = registry();
    r.add(Tags::new()).conventions();
    let ctx = context_on(&db, ALL, Arc::new(r));

    let res = ctx.repo::<OrdersDome>().schema().build().await;

    assert!(matches!(res, Err(RepoError::NotRegistered(_))), "{res:?}");
}

#[tokio::test]
async fn schema_needs_view_and_new_schema_needs_add_which_the_system_has() {
    let db = db().await;
    let ctx = context(&db, &["entity.orders.view"]);
    let repo = ctx.repo::<OrdersDome>();

    let viewed = repo.schema().build().await.unwrap();
    let added = repo.new_schema().build().await;
    let system = Context::new(
        BasicIdentity::system(),
        db.clone(),
        Arc::new(full_registry()),
    );
    let system_added = system
        .repo::<OrdersDome>()
        .new_schema()
        .build()
        .await
        .unwrap();
    let everything = context(&db, ALL);
    let everything_added = everything
        .repo::<OrdersDome>()
        .new_schema()
        .build()
        .await
        .unwrap();
    let nobody = context(&db, &[]);
    let hidden = nobody.repo::<OrdersDome>().schema().build().await;
    let anonymous = Context::new(
        BasicIdentity::anonymous(),
        db.clone(),
        Arc::new(full_registry()),
    );
    let unauthenticated = anonymous.repo::<OrdersDome>().schema().build().await;

    assert_eq!(
        permissions(&viewed.permissions),
        [true, false, false, false]
    );
    assert!(matches!(added, Err(RepoError::Forbidden)), "{added:?}");
    assert_eq!(system_added, everything_added);
    assert_eq!(permissions(&system_added.permissions), ALL_PERMISSIONS);
    assert!(matches!(hidden, Err(RepoError::Forbidden)), "{hidden:?}");
    assert!(
        matches!(unauthenticated, Err(RepoError::Unauthenticated)),
        "{unauthenticated:?}"
    );
}

#[tokio::test]
async fn an_activatable_table_cannot_be_deleted() {
    let db = db().await;
    let ctx = context(&db, ALL);

    let schema = ctx.repo::<Tags>().schema().build().await.unwrap();

    assert_eq!(permissions(&schema.permissions), [true, true, true, false]);
    assert_eq!(
        field(&schema.fields, "is_active"),
        Field::new("is_active", ColumnType::Boolean)
    );
}

#[tokio::test]
async fn fields_follow_the_column_access() {
    let db = db().await;
    let mut guarded = registry();
    guarded.add(GuardedOrders);
    guarded.add(CustomersDome);
    guarded.add(Billings::new()).conventions();
    let guarded = context_on(&db, ALL, Arc::new(guarded));

    let schema = guarded
        .repo::<GuardedOrders>()
        .schema()
        .build()
        .await
        .unwrap();

    assert_eq!(
        names(&schema.fields),
        ["id", "customer_id", "title", "modified"]
    );
    assert_eq!(
        field(&schema.fields, "title"),
        Field::new("title", string(50)).read_only()
    );
}

#[tokio::test]
async fn the_layer_entry_gives_the_same_schema_as_the_builder() {
    let db = db().await;
    let ctx = context(&db, ALL);
    let meta = ctx.registry().meta_of::<orders::Entity>().unwrap();
    let mut tree = layer::default_contain_tree(&ctx, meta).await.unwrap();
    let (tags, complete) = layer::trace(&ctx, meta, "tags").await.unwrap();
    assert!(complete);
    tree.insert(&tags);
    let repo = ctx.repo::<OrdersDome>();

    let read = layer::schema_for_response::<OrdersDome>(&ctx, SchemaUsage::Read, &tree)
        .await
        .unwrap();
    let new = layer::schema_for_response::<OrdersDome>(&ctx, SchemaUsage::New, &tree)
        .await
        .unwrap();
    let typed = repo
        .schema()
        .contain(OrdersDome::CUSTOMER)
        .contain(OrdersDome::ITEMS)
        .contain(OrdersDome::TAGS)
        .build()
        .await
        .unwrap();
    let typed_new = repo
        .new_schema()
        .contain(OrdersDome::CUSTOMER)
        .contain(OrdersDome::ITEMS)
        .contain(OrdersDome::TAGS)
        .build()
        .await
        .unwrap();
    let empty =
        layer::schema_for_response::<OrdersDome>(&ctx, SchemaUsage::Read, &ContainTree::default())
            .await
            .unwrap();

    assert_eq!(read, typed);
    assert_eq!(new, typed_new);
    assert!(empty.relations.is_empty(), "{:?}", empty.relations);
    assert_eq!(empty.fields, read.fields);
    assert_eq!(empty.belongs_to, read.belongs_to);
}

#[tokio::test]
async fn each_usage_checks_its_own_action() {
    let db = db().await;
    let adder = context(&db, &["entity.countries.add"]);
    let editor = context(&db, &["entity.countries.edit"]);
    let tree = ContainTree::default();
    let schema = layer::schema_for_response::<Countries>;

    let after_add = schema(&adder, SchemaUsage::AfterAdd, &tree).await.unwrap();
    let new = schema(&adder, SchemaUsage::New, &tree).await.unwrap();
    let read = schema(&adder, SchemaUsage::Read, &tree).await;
    let edit_by_adder = schema(&adder, SchemaUsage::AfterEdit, &tree).await;
    let after_edit = schema(&editor, SchemaUsage::AfterEdit, &tree)
        .await
        .unwrap();

    assert!(field(&after_add.fields, "id").read_only);
    assert!(field(&new.fields, "id").read_only);
    assert!(field(&after_edit.fields, "id").read_only);
    assert!(matches!(read, Err(RepoError::Forbidden)), "{read:?}");
    assert!(
        matches!(edit_by_adder, Err(RepoError::Forbidden)),
        "{edit_by_adder:?}"
    );
}

#[tokio::test]
async fn the_layer_entry_drops_unusable_relations_and_rejects_foreign_ones() {
    let db = db().await;
    let registry = Arc::new(full_registry());
    let full = context_on(&db, ALL, registry.clone());
    let limited = context_on(&db, NO_CUSTOMERS, registry.clone());
    let orders_meta = full.registry().meta_of::<orders::Entity>().unwrap();
    let customers_meta = full.registry().meta_of::<customers::Entity>().unwrap();
    let tree = layer::default_contain_tree(&full, orders_meta)
        .await
        .unwrap();
    let (found, _) = layer::trace(&full, customers_meta, "orders").await.unwrap();
    let mut foreign = ContainTree::default();
    foreign.insert(&found);

    let dropped = layer::schema_for_response::<OrdersDome>(&limited, SchemaUsage::Read, &tree)
        .await
        .unwrap();
    let rejected =
        layer::schema_for_response::<OrdersDome>(&full, SchemaUsage::Read, &foreign).await;

    assert_eq!(relation_names(&dropped), ["items"]);
    assert!(dropped.belongs_to.is_empty());
    assert!(matches!(rejected, Err(RepoError::Db(_))), "{rejected:?}");
}

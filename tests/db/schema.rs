//! `cakedome::schema`: the schema of an entity for the current Identity, from `Repo::schema`,
//! `Repo::new_schema` and `layer::schema_for_response`, and its JSON.

use crate::common::Conventions;
use std::sync::Arc;

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, HasOneOf, ManyToManyOf};
use cakedome::dome::{DefaultDome, Dome, DomeConfig};
use cakedome::layer::{self, ContainTree, SchemaUsage};
use cakedome::policy::{AuthzMark, BasicIdentity, ColumnAccess};
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use cakedome::schema::Schema;
use sea_orm::DatabaseConnection;
use sea_orm::prelude::async_trait::async_trait;
use serde_json::{Value, json};

use crate::common::registry;
use crate::entities::{
    configs, countries, customer_billings, customers, documents, master_tags, measures,
    order_items, orders, prices, setting_order_tags,
};
use crate::support::{db, identity};

type Billings = DefaultDome<customer_billings::Entity>;
type Tags = DefaultDome<master_tags::Entity>;
type OrderTags = DefaultDome<setting_order_tags::Entity>;
type Countries = DefaultDome<countries::Entity>;

struct CustomersDome;

impl CustomersDome {
    const ORDERS: HasManyOf<Self, OrdersDome> =
        HasManyOf::new("orders", orders::Column::CustomerId);
    const BILLING: HasOneOf<Self, Billings> =
        HasOneOf::new("billing", customer_billings::Column::CustomerId).label("請求先");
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
            .label("注文")
            .labels([
                (orders::Column::Title, "件名"),
                (orders::Column::CustomerId, "顧客"),
            ])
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
        e.conventions().label("明細").association(Self::TAG)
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
    r.add(OrderTags::new()).conventions();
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
    Context::new(
        identity(patterns),
        db.clone(),
        AuthzMark::default(),
        registry,
    )
}

fn context(db: &DatabaseConnection, patterns: &[&str]) -> Context {
    context_on(db, patterns, Arc::new(full_registry()))
}

fn to_json(schema: &Schema) -> Value {
    serde_json::to_value(schema).unwrap()
}

fn relation_names(schema: &Schema) -> Vec<String> {
    to_json(schema)["relations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap().to_string())
        .collect()
}

fn field<'a>(json: &'a Value, name: &str) -> &'a Value {
    json["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == name)
        .unwrap_or_else(|| panic!("no field {name}: {json}"))
}

fn id_field() -> Value {
    json!({"name": "id", "type": "big_integer", "label": "id",
           "required": false, "nullable": false, "readOnly": true})
}

fn managed(name: &str) -> Value {
    json!({"name": name, "type": "datetime", "label": name,
           "required": false, "nullable": false, "readOnly": true})
}

fn all_permissions() -> Value {
    json!({"view": true, "add": true, "edit": true, "delete": true})
}

#[tokio::test]
async fn the_schema_of_existing_rows_as_json() {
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
        to_json(&schema),
        json!({
            "entity": {"name": "orders", "label": "注文", "displayField": "title",
                       "key": "big_integer"},
            "fields": [
                id_field(),
                {"name": "customer_id", "type": "big_integer", "label": "顧客",
                 "required": true, "nullable": false,
                 "readOnly": false, "ref": {"entity": "customers", "relation": "customer"}},
                {"name": "title", "type": "string", "label": "件名",
                 "required": true, "nullable": false, "readOnly": false, "maxLength": 50},
                managed("created"),
                managed("modified"),
            ],
            "relations": [
                {"kind": "belongs_to", "name": "customer", "label": "顧客",
                 "field": "customer_id", "ref": {"entity": "customers"}},
                {"kind": "has_many", "name": "items", "label": "明細", "foreignKey": "order_id",
                 "ref": {"entity": "order_items"}, "orderBy": "seq",
                 "schema": {
                     "entity": {"name": "order_items", "label": "明細"},
                     "fields": [
                         id_field(),
                         {"name": "name", "type": "string", "label": "name",
                          "required": true, "nullable": false, "readOnly": false,
                          "maxLength": 50},
                         {"name": "tag_id", "type": "big_integer", "label": "tag_id",
                          "required": false, "nullable": true,
                          "readOnly": false, "ref": {"entity": "master_tags", "relation": "tag"}},
                         {"name": "seq", "type": "integer", "label": "seq",
                          "required": true, "nullable": false, "readOnly": false},
                         managed("created"),
                         managed("modified"),
                     ],
                     "permissions": all_permissions(),
                 }},
                {"kind": "many_to_many", "name": "tags", "label": "master_tags",
                 "ref": {"entity": "master_tags", "through": "setting_order_tags"},
                 "joinSchema": {
                     "entity": {"name": "setting_order_tags", "label": "setting_order_tags"},
                     "fields": [
                         id_field(),
                         {"name": "seq", "type": "integer", "label": "seq",
                          "required": true, "nullable": false, "readOnly": false},
                         {"name": "note", "type": "string", "label": "note",
                          "required": false, "nullable": true, "readOnly": false,
                          "maxLength": 50},
                     ],
                     "permissions": all_permissions(),
                 }},
            ],
            "permissions": all_permissions(),
        })
    );
    assert!(schema.permissions.edit);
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

    let json = to_json(&schema);
    assert_eq!(
        json["relations"][0],
        json!({"kind": "has_one", "name": "billing", "label": "請求先",
        "foreignKey": "customer_id", "ref": {"entity": "customer_billings"},
        "schema": {
            "entity": {"name": "customer_billings", "label": "customer_billings"},
            "fields": [
                id_field(),
                {"name": "billing_name", "type": "string", "label": "billing_name",
                 "required": true, "nullable": false, "readOnly": false,
                 "maxLength": 50},
                {"name": "address", "type": "string", "label": "address",
                 "required": false, "nullable": true, "readOnly": false,
                 "maxLength": 100},
                managed("created"),
                managed("modified"),
            ],
            "permissions": all_permissions(),
        }})
    );
    let orders = &json["relations"][1];
    assert_eq!(orders["kind"], "has_many");
    assert_eq!(orders["label"], "注文");
    assert_eq!(orders["orderBy"], "id");
    let names: Vec<&str> = orders["schema"]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["id", "title", "created", "modified"]);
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

    assert_eq!(
        to_json(&prices)["fields"],
        json!([
            id_field(),
            {"name": "amount", "type": "decimal", "label": "amount",
             "required": true, "nullable": false, "readOnly": false,
             "precision": 10, "scale": 2},
            {"name": "discount", "type": "decimal", "label": "discount",
             "required": false, "nullable": true, "readOnly": false,
             "precision": 5, "scale": 2},
        ])
    );
    assert_eq!(
        to_json(&configs)["fields"],
        json!([
            id_field(),
            {"name": "data", "type": "json", "label": "data",
             "required": true, "nullable": false, "readOnly": false},
            {"name": "extra", "type": "json", "label": "extra",
             "required": false, "nullable": true, "readOnly": false},
        ])
    );
    assert_eq!(
        to_json(&measures)["fields"],
        json!([
            id_field(),
            {"name": "ratio", "type": "double", "label": "ratio",
             "required": true, "nullable": false, "readOnly": false},
            {"name": "weight", "type": "double", "label": "weight",
             "required": false, "nullable": true, "readOnly": false},
        ])
    );
    assert_eq!(
        to_json(&documents),
        json!({
            "entity": {"name": "documents", "label": "documents", "displayField": "id",
                       "key": "uuid"},
            "fields": [
                {"name": "id", "type": "uuid", "label": "id",
                 "required": false, "nullable": false, "readOnly": true},
                {"name": "folder_id", "type": "uuid", "label": "folder_id",
                 "required": false, "nullable": true, "readOnly": false},
                {"name": "title", "type": "string", "label": "title",
                 "required": true, "nullable": false, "readOnly": false, "maxLength": 50},
            ],
            "relations": [],
            "permissions": all_permissions(),
        })
    );
}

#[tokio::test]
async fn primary_keys_are_read_only_in_both_new_and_existing_schemas() {
    let db = db().await;
    let ctx = context(&db, ALL);
    let repo = ctx.repo::<Countries>();

    let existing = to_json(&repo.schema().build().await.unwrap());
    let adding = to_json(&repo.new_schema().build().await.unwrap());

    assert_eq!(
        field(&existing, "id"),
        &json!({"name": "id", "type": "big_integer", "label": "id",
                "required": false, "nullable": false, "readOnly": true})
    );
    assert_eq!(field(&adding, "id"), field(&existing, "id"));
    assert_eq!(existing["entity"]["key"], "big_integer");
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

    assert_eq!(relation_names(&full), ["customer", "items"]);
    assert_eq!(relation_names(&no_customers), ["items"]);
    assert_eq!(relation_names(&no_tags), ["customer", "items"]);

    let json = to_json(&no_customers);
    assert_eq!(
        field(&json, "customer_id"),
        &json!({"name": "customer_id", "type": "big_integer", "label": "顧客",
                "required": true, "nullable": false, "readOnly": false})
    );

    let json = to_json(&no_tags);
    let items = &json["relations"][1]["schema"];
    assert_eq!(
        field(items, "tag_id"),
        &json!({"name": "tag_id", "type": "big_integer", "label": "tag_id",
                "required": false, "nullable": true, "readOnly": false})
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
        .contain(OrdersDome::TAGS)
        .build()
        .await
        .unwrap();

    assert_eq!(relation_names(&schema), ["tags", "customer"]);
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
        AuthzMark::default(),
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
        AuthzMark::default(),
        Arc::new(full_registry()),
    );
    let unauthenticated = anonymous.repo::<OrdersDome>().schema().build().await;

    assert_eq!(
        to_json(&viewed)["permissions"],
        json!({"view": true, "add": false, "edit": false, "delete": false})
    );
    assert!(matches!(added, Err(RepoError::Forbidden)), "{added:?}");
    assert_eq!(to_json(&system_added), to_json(&everything_added));
    assert_eq!(
        to_json(&system_added)["permissions"],
        json!({"view": true, "add": true, "edit": true, "delete": true})
    );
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

    assert_eq!(
        to_json(&schema)["permissions"],
        json!({"view": true, "add": true, "edit": true, "delete": false})
    );
    assert_eq!(
        field(&to_json(&schema), "is_active"),
        &json!({"name": "is_active", "type": "boolean", "label": "is_active",
                "required": true, "nullable": false, "readOnly": false})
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

    let schema = to_json(
        &guarded
            .repo::<GuardedOrders>()
            .schema()
            .build()
            .await
            .unwrap(),
    );

    let names: Vec<&str> = schema["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["id", "customer_id", "title", "modified"]);
    assert_eq!(
        field(&schema, "title"),
        &json!({"name": "title", "type": "string", "label": "title",
                "required": false, "nullable": false, "readOnly": true, "maxLength": 50})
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
    assert_eq!(relation_names(&empty), Vec::<String>::new());
    assert_eq!(empty.fields, read.fields);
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

    assert_eq!(field(&to_json(&after_add), "id")["readOnly"], true);
    assert_eq!(field(&to_json(&new), "id")["readOnly"], true);
    assert_eq!(field(&to_json(&after_edit), "id")["readOnly"], true);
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
    assert!(matches!(rejected, Err(RepoError::Db(_))), "{rejected:?}");
}

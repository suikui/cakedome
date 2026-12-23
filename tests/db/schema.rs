//! `Repo::schema`: the fields, foreign keys, associations and permissions of one entity for the
//! caller, compared as typed values.

use crate::common::{Conventions, PlainDome, User};
use std::sync::Arc;

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, HasOneOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::key::KeyKind;
use cakedome::patch::{PatchError, Patching};
use cakedome::policy::{Action, ColumnAccess};
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, ColumnType, Condition, DatabaseConnection};
use serde_json::json;

use crate::common::{columns, registry};
use crate::entities::{
    configs, countries, customer_billings, customers, documents, master_tags, measures,
    order_items, orders, prices, setting_order_tags,
};
use crate::schema_view::{
    ALL_PERMISSIONS, Field, Join, Relation, entity, field, fields, foreign_keys, id_field, managed,
    names, permissions, relation, relation_names, relations, string,
};
use crate::support::{db, insert_customer, past, user};

type Billings = PlainDome<customer_billings::Entity>;
type Tags = PlainDome<master_tags::Entity>;
type OrderTags = PlainDome<setting_order_tags::Entity>;
type Countries = PlainDome<countries::Entity>;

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

    crate::common::can_by_user!();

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

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::CUSTOMER)
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        vec!["nowhere"]
    }
}

struct ItemsDome;

impl ItemsDome {
    const TAG: BelongsToOf<Self, Tags> = BelongsToOf::new("tag", order_items::Column::TagId);
}

impl Dome for ItemsDome {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, order_items::Entity>) -> DomeConfig<'_, order_items::Entity> {
        e.conventions().association(Self::TAG)
    }
}

/// Orders whose title is read-only and whose `created` cannot be read.
struct GuardedOrders;

#[async_trait]
impl Dome for GuardedOrders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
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
    r.add(PlainDome::<prices::Entity>::new()).conventions();
    r.add(PlainDome::<configs::Entity>::new()).conventions();
    r.add(PlainDome::<measures::Entity>::new()).conventions();
    r.add(PlainDome::<documents::Entity>::new()).conventions();
    r.verify();
    r
}

const ALL: &[&str] = &["entity.*"];

fn context(db: &DatabaseConnection, patterns: &[&str]) -> Context {
    context_on(db, patterns, full_registry())
}

fn context_on(db: &DatabaseConnection, patterns: &[&str], registry: Registry) -> Context {
    Context::new(db.clone(), Arc::new(registry)).with_extension(user(patterns))
}

fn customer_relation() -> Relation<'static> {
    Relation::belongs_to("customer", "customers", Join::Direct("customer_id", "id"))
}

fn items_relation() -> Relation<'static> {
    Relation::has_many("items", "order_items", Join::Direct("id", "order_id"))
}

fn tags_relation() -> Relation<'static> {
    Relation::many_to_many(
        "tags",
        "master_tags",
        "setting_order_tags",
        Join::Through(["id", "order_id", "tag_id", "id"]),
    )
}

#[tokio::test]
async fn it_has_the_columns_the_foreign_keys_and_the_associations_of_one_entity() {
    let db = db().await;
    let ctx = context(&db, ALL);

    let schema = ctx.repo::<OrdersDome>().schema().await.unwrap();

    assert_eq!(entity(&schema), ("orders", KeyKind::BigInteger, Some("id")));
    assert_eq!(
        fields(&schema.fields),
        [
            id_field(),
            Field::new("customer_id", ColumnType::BigInteger),
            Field::new("title", string(50)),
            managed("created"),
            managed("modified"),
        ]
    );
    assert_eq!(foreign_keys(&schema), [("customer_id", "customers", "id")]);
    assert_eq!(
        relations(&schema),
        [customer_relation(), items_relation(), tags_relation()]
    );
    assert_eq!(permissions(&schema.permissions), ALL_PERMISSIONS);

    let customers = ctx.repo::<CustomersDome>().schema().await.unwrap();
    assert!(customers.foreign_keys.is_empty());
    assert_eq!(
        relations(&customers),
        [
            Relation::has_many("orders", "orders", Join::Direct("id", "customer_id")),
            Relation::has_one(
                "billing",
                "customer_billings",
                Join::Direct("id", "customer_id")
            ),
        ]
    );
}

/// `default_contain` of the Dome names an association that is not registered.
#[tokio::test]
async fn what_a_query_contains_does_not_change_it() {
    let db = db().await;
    let ctx = context(&db, ALL);
    let customer = insert_customer(&db, "顧客", true).await;
    let order = orders::ActiveModel {
        customer_id: Set(customer.id),
        title: Set("注文".to_string()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(&*db)
    .await
    .unwrap();
    let repo = ctx.repo::<OrdersDome>();

    let before = repo.schema().await.unwrap();
    let plain = repo.find().all().await.unwrap();
    let with_items = repo.find().contain(OrdersDome::ITEMS).all().await.unwrap();
    let by_default = repo.get_detail(order.id).await;
    let after = repo.schema().await.unwrap();

    assert_eq!(before, after);
    assert_eq!(plain.len(), 1);
    assert!(with_items[0].related(OrdersDome::ITEMS).unwrap().is_empty());
    assert!(with_items[0].related(OrdersDome::CUSTOMER).is_err());
    assert!(
        matches!(by_default, Err(RepoError::Db(_))),
        "{by_default:?}"
    );
}

#[tokio::test]
async fn an_association_with_the_own_entity_is_listed_once() {
    struct Folders;

    impl Folders {
        const PARENT: BelongsToOf<Self, Self> =
            BelongsToOf::new("parent", documents::Column::FolderId);
        const CHILDREN: HasManyOf<Self, Self> =
            HasManyOf::new("children", documents::Column::FolderId);
    }

    impl Dome for Folders {
        type Entity = documents::Entity;

        crate::common::can_by_user!();

        fn initialize(e: DomeConfig<'_, documents::Entity>) -> DomeConfig<'_, documents::Entity> {
            e.association(Self::PARENT).association(Self::CHILDREN)
        }
    }

    let db = db().await;
    let mut r = registry();
    r.add(Folders);
    r.verify();
    let ctx = context_on(&db, ALL, r);

    let schema = ctx.repo::<Folders>().schema().await.unwrap();

    assert_eq!(foreign_keys(&schema), [("folder_id", "documents", "id")]);
    assert_eq!(
        relations(&schema),
        [
            Relation::belongs_to("parent", "documents", Join::Direct("folder_id", "id")),
            Relation::has_many("children", "documents", Join::Direct("id", "folder_id")),
        ]
    );
}

#[tokio::test]
async fn types_and_sizes_follow_the_column_types() {
    let db = db().await;
    let ctx = context(&db, ALL);

    let prices = ctx.repo::<PlainDome<prices::Entity>>().schema().await;
    let configs = ctx.repo::<PlainDome<configs::Entity>>().schema().await;
    let measures = ctx.repo::<PlainDome<measures::Entity>>().schema().await;
    let documents = ctx.repo::<PlainDome<documents::Entity>>().schema().await;

    let decimal = |precision, scale| ColumnType::Decimal(Some((precision, scale)));
    assert_eq!(
        fields(&prices.unwrap().fields),
        [
            id_field(),
            Field::new("amount", decimal(10, 2)),
            Field::new("discount", decimal(5, 2)).nullable(),
        ]
    );
    assert_eq!(
        fields(&configs.unwrap().fields),
        [
            id_field(),
            Field::new("data", ColumnType::Json),
            Field::new("extra", ColumnType::Json).nullable(),
        ]
    );
    assert_eq!(
        fields(&measures.unwrap().fields),
        [
            id_field(),
            Field::new("ratio", ColumnType::Double),
            Field::new("weight", ColumnType::Double).nullable(),
        ]
    );
    let documents = documents.unwrap();
    assert_eq!(entity(&documents), ("documents", KeyKind::Uuid, Some("id")));
    assert_eq!(
        fields(&documents.fields),
        [
            Field::new("id", ColumnType::Uuid).read_only(),
            Field::new("folder_id", ColumnType::Uuid).nullable(),
            Field::new("title", string(50)),
        ]
    );
    assert!(documents.foreign_keys.is_empty() && documents.relations.is_empty());
    assert_eq!(permissions(&documents.permissions), ALL_PERMISSIONS);
}

#[tokio::test]
async fn an_unregistered_dome_is_not_registered() {
    let db = db().await;
    let mut r = registry();
    r.add(Tags::new()).conventions();
    let ctx = context_on(&db, ALL, r);

    let res = ctx.repo::<OrdersDome>().schema().await;

    assert!(matches!(res, Err(RepoError::NotRegistered(_))), "{res:?}");
}

#[tokio::test]
async fn each_action_shows_what_it_can_use() {
    let db = db().await;
    let targets = [
        "entity.customers.view",
        "entity.order_items.view",
        "entity.master_tags.view",
        "entity.setting_order_tags.view",
    ];
    let schema_of = async |action: &str| {
        let own = format!("entity.orders.{action}");
        let patterns: Vec<&str> = targets.into_iter().chain([own.as_str()]).collect();
        let ctx = context(&db, &patterns);
        ctx.repo::<OrdersDome>().schema().await
    };
    let columns = |insert, update| {
        [
            Field::new("customer_id", ColumnType::BigInteger).taken_by(insert, update),
            Field::new("title", string(50)).taken_by(insert, update),
        ]
    };
    let foreign_key = [("customer_id", "customers", "id")];

    let viewer = schema_of("view").await.unwrap();
    assert_eq!(
        permissions(&viewer.permissions),
        [true, false, false, false]
    );
    assert_eq!(viewer.entity.primary_key.as_deref(), Some("id"));
    assert_eq!(
        names(&viewer.fields),
        ["id", "customer_id", "title", "created", "modified"]
    );
    assert_eq!(fields(&viewer.fields)[1..3], columns(false, false));
    assert_eq!(foreign_keys(&viewer), foreign_key);
    assert_eq!(relation_names(&viewer), ["customer", "items", "tags"]);

    // Without View there is only what the caller may enter.
    let adder = schema_of("add").await.unwrap();
    assert_eq!(permissions(&adder.permissions), [false, true, false, false]);
    assert_eq!(entity(&adder), ("orders", KeyKind::BigInteger, None));
    assert_eq!(fields(&adder.fields), columns(true, false));
    assert_eq!(foreign_keys(&adder), foreign_key);
    assert!(adder.relations.is_empty());

    let editor = schema_of("edit").await.unwrap();
    assert_eq!(
        permissions(&editor.permissions),
        [false, false, true, false]
    );
    assert_eq!(entity(&editor), ("orders", KeyKind::BigInteger, None));
    assert_eq!(fields(&editor.fields), columns(false, true));
    assert_eq!(foreign_keys(&editor), foreign_key);
    assert!(editor.relations.is_empty());

    for action in ["delete", "nothing"] {
        let refused = schema_of(action).await;
        assert!(
            matches!(refused, Err(RepoError::Forbidden)),
            "{action}: {refused:?}"
        );
    }

    let system = Context::new(db.clone(), Arc::new(full_registry())).with_extension(User::system());
    let everything = context(&db, ALL);
    assert_eq!(
        system.repo::<OrdersDome>().schema().await.unwrap(),
        everything.repo::<OrdersDome>().schema().await.unwrap()
    );
}

#[tokio::test]
async fn a_caller_who_may_only_add_saves_without_seeing_the_row() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let ctx = context(&db, &["entity.orders.add", "entity.customers.view"]);
    let repo = ctx.repo::<OrdersDome>();
    let input = columns(json!({"customer_id": customer.id, "title": "注文"}));

    let patch = repo.patch(None, &input).await.unwrap();
    let saved = repo.save_patch(patch).await.unwrap();

    assert_eq!(saved.title, "注文");
    let read = repo.get(saved.id).await;
    assert!(matches!(read, Err(RepoError::Forbidden)), "{read:?}");
}

#[tokio::test]
async fn an_unusable_target_is_left_out_but_still_checked() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let without = |table: &str| {
        let granted: Vec<String> = [
            "customers",
            "orders",
            "order_items",
            "master_tags",
            "setting_order_tags",
        ]
        .into_iter()
        .filter(|t| *t != table)
        .map(|t| format!("entity.{t}.*"))
        .collect();
        let granted: Vec<&str> = granted.iter().map(String::as_str).collect();
        context(&db, &granted)
    };

    let no_customers = without("customers");
    let repo = no_customers.repo::<OrdersDome>();
    let schema = repo.schema().await.unwrap();
    assert!(schema.foreign_keys.is_empty());
    assert_eq!(relations(&schema), [items_relation(), tags_relation()]);
    assert_eq!(
        field(&schema.fields, "customer_id"),
        Field::new("customer_id", ColumnType::BigInteger)
    );
    let input = columns(json!({"customer_id": customer.id, "title": "注文"}));
    let patch = repo.patch(None, &input).await.unwrap();
    match repo.save_patch(patch).await {
        Err(PatchError::Invalid(errors)) => {
            assert_eq!(errors.0["customer_id"][0].code, "invalid_ref");
        }
        other => panic!("expected invalid input: {:?}", other.err()),
    }

    // A many-to-many needs both its target and its join table.
    for (table, left) in [
        ("master_tags", [customer_relation(), items_relation()]),
        (
            "setting_order_tags",
            [customer_relation(), items_relation()],
        ),
        ("order_items", [customer_relation(), tags_relation()]),
    ] {
        let ctx = without(table);
        let schema = ctx.repo::<OrdersDome>().schema().await.unwrap();
        assert_eq!(relations(&schema), left, "{table}");
        assert_eq!(foreign_keys(&schema), [("customer_id", "customers", "id")]);
    }
}

#[tokio::test]
async fn an_activatable_table_cannot_be_deleted() {
    let db = db().await;
    let ctx = context(&db, ALL);

    let schema = ctx.repo::<Tags>().schema().await.unwrap();

    assert_eq!(permissions(&schema.permissions), [true, true, true, false]);
    assert_eq!(
        field(&schema.fields, "is_active"),
        Field::new("is_active", ColumnType::Boolean)
    );
}

#[tokio::test]
async fn fields_follow_the_column_access() {
    let db = db().await;
    let mut r = registry();
    r.add(GuardedOrders);
    let ctx = context_on(&db, ALL, r);

    let schema = ctx.repo::<GuardedOrders>().schema().await.unwrap();

    assert_eq!(
        names(&schema.fields),
        ["id", "customer_id", "title", "modified"]
    );
    assert_eq!(
        field(&schema.fields, "title"),
        Field::new("title", string(50)).read_only()
    );
}

/// `patch` takes a column on an insert or an update exactly when the schema says so.
#[tokio::test]
async fn the_input_flags_agree_with_patch() {
    let db = db().await;
    let mut r = registry();
    r.add(GuardedOrders);
    let ctx = context_on(&db, ALL, r);
    let repo = ctx.repo::<GuardedOrders>();
    let schema = repo.schema().await.unwrap();

    let refused = async |id: Option<i64>, name: &str| {
        let input = columns(json!({name: null}));
        match repo.patch(id, &input).await {
            Err(PatchError::Invalid(errors)) => {
                errors.0.get(name).is_some_and(|e| e[0].code == "read_only")
            }
            Err(e) => panic!("{name}: {e:?}"),
            Ok(_) => false,
        }
    };
    for field in &schema.fields {
        let name = field.name.as_str();
        assert_eq!(!refused(None, name).await, field.insertable, "{name}");
        assert_eq!(!refused(Some(1), name).await, field.updatable, "{name}");
    }
}

/// Orders bound to the customers by their account number; `Hide` hides one of the join columns.
struct Accounts {
    hide: Hide,
}

#[derive(Clone, Copy, PartialEq)]
enum Hide {
    Nothing,
    AccountNo,
    AccountNoOfSome,
    OrderKeyOfSome,
    LinkTag,
}

struct AccountOrders {
    hide: Hide,
}

struct AccountLinks {
    hide: Hide,
}

impl Accounts {
    const ORDERS: HasManyOf<Self, AccountOrders> =
        HasManyOf::new("orders", orders::Column::CustomerId)
            .binding_key(customers::Column::AccountNo);
}

impl AccountOrders {
    const CUSTOMER: BelongsToOf<Self, Accounts> =
        BelongsToOf::new("customer", orders::Column::CustomerId)
            .binding_key(customers::Column::AccountNo);
    const TAGS: ManyToManyOf<Self, AccountLinks, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

#[async_trait]
impl Dome for Accounts {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.conventions().association(Self::ORDERS)
    }

    async fn column_access(
        &self,
        _: &Context,
    ) -> Result<ColumnAccess<customers::Entity>, RepoError> {
        let account = customers::Column::AccountNo;
        Ok(match self.hide {
            Hide::AccountNo => ColumnAccess::all().hide(account),
            Hide::AccountNoOfSome => ColumnAccess::all().read_where(
                account,
                Condition::all().add(customers::Column::Name.eq("public")),
            ),
            _ => ColumnAccess::all(),
        })
    }
}

#[async_trait]
impl Dome for AccountOrders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::CUSTOMER)
            .association(Self::TAGS)
    }

    async fn column_access(&self, _: &Context) -> Result<ColumnAccess<orders::Entity>, RepoError> {
        Ok(match self.hide {
            Hide::OrderKeyOfSome => ColumnAccess::all().read_where(
                orders::Column::CustomerId,
                Condition::all().add(orders::Column::Title.eq("public")),
            ),
            _ => ColumnAccess::all(),
        })
    }
}

#[async_trait]
impl Dome for AccountLinks {
    type Entity = setting_order_tags::Entity;

    crate::common::can_by_user!();

    async fn column_access(
        &self,
        _: &Context,
    ) -> Result<ColumnAccess<setting_order_tags::Entity>, RepoError> {
        Ok(match self.hide {
            Hide::LinkTag => ColumnAccess::all().hide(setting_order_tags::Column::TagId),
            _ => ColumnAccess::all(),
        })
    }
}

fn accounts_context(db: &DatabaseConnection, hide: Hide) -> Context {
    let mut r = registry();
    r.add(Accounts { hide });
    r.add(AccountOrders { hide });
    r.add(AccountLinks { hide });
    r.add(Tags::new()).conventions();
    r.verify();
    context_on(db, ALL, r)
}

#[tokio::test]
async fn a_join_names_its_columns_only_if_all_of_them_may_be_shown() {
    let db = db().await;
    let customer = || {
        Relation::belongs_to(
            "customer",
            "customers",
            Join::Direct("customer_id", "account_no"),
        )
    };
    let tags = tags_relation;

    for hide in [Hide::Nothing, Hide::AccountNoOfSome] {
        let ctx = accounts_context(&db, hide);
        let schema = ctx.repo::<AccountOrders>().schema().await.unwrap();
        assert_eq!(relations(&schema), [customer(), tags()]);
        assert_eq!(
            foreign_keys(&schema),
            [("customer_id", "customers", "account_no")]
        );
    }

    let ctx = accounts_context(&db, Hide::AccountNo);
    let schema = ctx.repo::<AccountOrders>().schema().await.unwrap();
    assert_eq!(relations(&schema), [customer().without_join(), tags()]);
    assert!(schema.foreign_keys.is_empty());
    let schema = ctx.repo::<Accounts>().schema().await.unwrap();
    assert_eq!(relation(&schema, "orders").join, None);

    // The belongsTo cannot be used at all: its foreign key is unreadable in some rows.
    let ctx = accounts_context(&db, Hide::OrderKeyOfSome);
    let schema = ctx.repo::<AccountOrders>().schema().await.unwrap();
    assert_eq!(relations(&schema), [tags()]);
    assert!(schema.foreign_keys.is_empty());
    assert!(names(&schema.fields).contains(&"customer_id"));
    // The name of the column is no secret, only its value in some rows is.
    let schema = ctx.repo::<Accounts>().schema().await.unwrap();
    assert_eq!(
        relation(&schema, "orders").join,
        Some(Join::Direct("account_no", "customer_id"))
    );

    let ctx = accounts_context(&db, Hide::LinkTag);
    let schema = ctx.repo::<AccountOrders>().schema().await.unwrap();
    assert_eq!(relations(&schema), [customer(), tags().without_join()]);
}

/// Refuses `can(Delete)` with an error of the database.
struct Broken;

#[async_trait]
impl Dome for Broken {
    type Entity = countries::Entity;

    async fn can(&self, _ctx: &Context, action: Action) -> Result<bool, RepoError> {
        match action {
            Action::Delete => Err(sea_orm::DbErr::Custom("broken".to_string()).into()),
            _ => Ok(true),
        }
    }
}

#[tokio::test]
async fn an_error_of_a_permission_method_is_returned() {
    let db = db().await;
    let mut r = registry();
    r.add(Broken);
    let ctx = context_on(&db, ALL, r);

    let res = ctx.repo::<Broken>().schema().await;

    assert!(matches!(res, Err(RepoError::Db(_))), "{res:?}");
}

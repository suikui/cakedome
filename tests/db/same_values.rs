//! Every update checks every column the caller sets before leaving out those equal to the current
//! row: an unwritable column is `Forbidden` even with its current value, and writable columns set to
//! their current values write nothing and call no hook.

use crate::common::Conventions;
use crate::common::PlainDome;

use cakedome::Context;
use cakedome::association::{HasManyOf, HasOneOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::observer::{Change, ChangeObserver};
use cakedome::policy::ColumnAccess;
use cakedome::repo::RepoError;
use cakedome::validate::ValidationInput;
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, IdenStatic, Iterable,
};

use crate::common::registry;
use crate::entities::setting_order_tags as links;
use crate::entities::{customer_billings, customers, master_tags, order_items, orders};
use crate::relation_edit::{record_sql, writes};
use crate::support::{Log, context, db, insert_customer, insert_tag, past, raw_customer, user};

const ALL: &[&str] = &["entity.*"];

type Tags = PlainDome<master_tags::Entity>;

/// Order items whose `tag_id` is read-only.
struct Items(Log);

#[async_trait]
impl Dome for Items {
    type Entity = order_items::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, order_items::Entity>) -> DomeConfig<'_, order_items::Entity> {
        t.conventions()
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<order_items::Entity>, RepoError> {
        Ok(ColumnAccess::all().read_only(order_items::Column::TagId))
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        _am: &mut order_items::ActiveModel,
        _mode: WriteMode,
        _before: Option<&order_items::Model>,
    ) -> Result<(), RepoError> {
        self.0.push("before_save");
        Ok(())
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        _model: &order_items::Model,
        _mode: WriteMode,
        _before: Option<&order_items::Model>,
    ) -> Result<(), RepoError> {
        self.0.push("after_save");
        Ok(())
    }
}

/// Billings whose `address` is read-only.
struct Billings(Log);

#[async_trait]
impl Dome for Billings {
    type Entity = customer_billings::Entity;

    crate::common::can_by_user!();

    fn initialize(
        t: DomeConfig<'_, customer_billings::Entity>,
    ) -> DomeConfig<'_, customer_billings::Entity> {
        t.conventions()
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<customer_billings::Entity>, RepoError> {
        Ok(ColumnAccess::all().read_only(customer_billings::Column::Address))
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        _am: &mut customer_billings::ActiveModel,
        _mode: WriteMode,
        _before: Option<&customer_billings::Model>,
    ) -> Result<(), RepoError> {
        self.0.push("before_save");
        Ok(())
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        _model: &customer_billings::Model,
        _mode: WriteMode,
        _before: Option<&customer_billings::Model>,
    ) -> Result<(), RepoError> {
        self.0.push("after_save");
        Ok(())
    }
}

/// Join rows whose `note` is read-only.
struct Links(Log);

#[async_trait]
impl Dome for Links {
    type Entity = links::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, links::Entity>) -> DomeConfig<'_, links::Entity> {
        t.conventions()
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<links::Entity>, RepoError> {
        Ok(ColumnAccess::all().read_only(links::Column::Note))
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        _am: &mut links::ActiveModel,
        _mode: WriteMode,
        _before: Option<&links::Model>,
    ) -> Result<(), RepoError> {
        self.0.push("before_save");
        Ok(())
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        _model: &links::Model,
        _mode: WriteMode,
        _before: Option<&links::Model>,
    ) -> Result<(), RepoError> {
        self.0.push("after_save");
        Ok(())
    }
}

struct Orders;

impl Orders {
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, Links, Tags> =
        ManyToManyOf::new("tags", links::Column::OrderId, links::Column::TagId);
}

#[async_trait]
impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions()
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }
}

struct Customers;

impl Customers {
    const BILLING: HasOneOf<Self, Billings> =
        HasOneOf::new("billing", customer_billings::Column::CustomerId);
}

#[async_trait]
impl Dome for Customers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        t.conventions().association(Self::BILLING)
    }
}

fn logged_context(db: &DatabaseConnection) -> (Context, Log) {
    let log = Log::default();
    let mut r = registry();
    r.add(Orders);
    r.add(Customers);
    r.add(Items(log.clone()));
    r.add(Billings(log.clone()));
    r.add(Links(log.clone()));
    r.add(Tags::new()).conventions();
    (context(db, user(ALL), r), log)
}

async fn insert_order(db: &DatabaseConnection) -> orders::Model {
    let customer = insert_customer(db, "顧客", true).await;
    orders::ActiveModel {
        customer_id: Set(customer.id),
        title: Set("注文".to_string()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn insert_tagged_item(db: &DatabaseConnection) -> (orders::Model, order_items::Model) {
    let order = insert_order(db).await;
    let tag = insert_tag(db, "a", true).await;
    let item = order_items::ActiveModel {
        order_id: Set(order.id),
        name: Set("鉛筆".to_string()),
        tag_id: Set(Some(tag.id)),
        seq: Set(0),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    (order, item)
}

async fn insert_billing(db: &DatabaseConnection) -> (customers::Model, customer_billings::Model) {
    let customer = insert_customer(db, "顧客", true).await;
    let billing = customer_billings::ActiveModel {
        customer_id: Set(customer.id),
        billing_name: Set("請求先".to_string()),
        address: Set(Some("住所".to_string())),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    (customer, billing)
}

async fn insert_link(db: &DatabaseConnection) -> (orders::Model, master_tags::Model, links::Model) {
    let order = insert_order(db).await;
    let tag = insert_tag(db, "a", true).await;
    let link = links::ActiveModel {
        order_id: Set(order.id),
        tag_id: Set(tag.id),
        seq: Set(3),
        note: Set(Some("メモ".to_string())),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    (order, tag, link)
}

fn assert_forbidden<T: std::fmt::Debug>(res: Result<T, RepoError>) {
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
}

#[tokio::test]
async fn has_many_update_refuses_an_unwritable_column_with_its_current_value() {
    let db = db().await;
    let (order, item) = insert_tagged_item(&db).await;
    let (ctx, log) = logged_context(&db);
    let items = ctx.repo::<Orders>().has_many(Orders::ITEMS, order.id);

    let alone = items
        .update(
            item.id,
            order_items::ActiveModel {
                tag_id: Set(item.tag_id),
                ..Default::default()
            },
        )
        .await;
    let with_a_change = items
        .update(
            item.id,
            order_items::ActiveModel {
                name: Set("ペン".to_string()),
                tag_id: Set(item.tag_id),
                ..Default::default()
            },
        )
        .await;

    assert_forbidden(alone);
    assert_forbidden(with_a_change);
    assert!(log.take().is_empty());
    let stored = order_items::Entity::find_by_id(item.id)
        .one(&*db)
        .await
        .unwrap();
    assert_eq!(stored, Some(item));
}

#[tokio::test]
async fn has_many_update_with_current_values_writes_nothing() {
    let db = db().await;
    let (order, item) = insert_tagged_item(&db).await;
    let (ctx, log) = logged_context(&db);
    let items = ctx.repo::<Orders>().has_many(Orders::ITEMS, order.id);

    let same = items
        .update(
            item.id,
            order_items::ActiveModel {
                name: Set(item.name.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(same, item);
    assert!(log.take().is_empty());

    let renamed = items
        .update(
            item.id,
            order_items::ActiveModel {
                name: Set("ペン".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(renamed.name, "ペン");
    assert_eq!(log.take(), ["before_save", "after_save"]);
}

#[tokio::test]
async fn has_one_update_refuses_an_unwritable_column_with_its_current_value() {
    let db = db().await;
    let (customer, billing) = insert_billing(&db).await;
    let (ctx, log) = logged_context(&db);

    let res = ctx
        .repo::<Customers>()
        .has_one(Customers::BILLING, customer.id)
        .update(customer_billings::ActiveModel {
            address: Set(billing.address.clone()),
            ..Default::default()
        })
        .await;

    assert_forbidden(res);
    assert!(log.take().is_empty());
    let stored = customer_billings::Entity::find_by_id(billing.id)
        .one(&*db)
        .await
        .unwrap();
    assert_eq!(stored, Some(billing));
}

#[tokio::test]
async fn has_one_update_with_current_values_writes_nothing() {
    let db = db().await;
    let (customer, billing) = insert_billing(&db).await;
    let (ctx, log) = logged_context(&db);

    let same = ctx
        .repo::<Customers>()
        .has_one(Customers::BILLING, customer.id)
        .update(customer_billings::ActiveModel {
            billing_name: Set(billing.billing_name.clone()),
            ..Default::default()
        })
        .await
        .unwrap();

    assert_eq!(same, billing);
    assert!(log.take().is_empty());
}

#[tokio::test]
async fn update_join_refuses_an_unwritable_column_with_its_current_value() {
    let db = db().await;
    let (order, tag, link) = insert_link(&db).await;
    let (ctx, log) = logged_context(&db);

    let res = ctx
        .repo::<Orders>()
        .belongs_to_many(Orders::TAGS, order.id)
        .update_join(
            tag.id,
            links::ActiveModel {
                note: Set(link.note.clone()),
                ..Default::default()
            },
        )
        .await;

    assert_forbidden(res);
    assert!(log.take().is_empty());
    let stored = links::Entity::find_by_id(link.id).one(&*db).await.unwrap();
    assert_eq!(stored, Some(link));
}

#[tokio::test]
async fn update_join_with_current_values_writes_nothing() {
    let db = db().await;
    let (order, tag, link) = insert_link(&db).await;
    let (ctx, log) = logged_context(&db);

    let same = ctx
        .repo::<Orders>()
        .belongs_to_many(Orders::TAGS, order.id)
        .update_join(
            tag.id,
            links::ActiveModel {
                seq: Set(link.seq),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert_eq!(same, link);
    assert!(log.take().is_empty());
}

// ---- save, update and save_if ----

/// Customers whose `account_no` is read-only. The hooks log the columns they are given.
struct Contacts(Log);

fn given(am: &customers::ActiveModel) -> String {
    let set: Vec<&str> = customers::Column::iter()
        .filter(|column| matches!(am.get(*column), Set(_)))
        .map(|column| column.as_str())
        .collect();
    set.join(",")
}

#[async_trait]
impl Dome for Contacts {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        t.conventions()
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<customers::Entity>, RepoError> {
        Ok(ColumnAccess::all().read_only(customers::Column::AccountNo))
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut customers::ActiveModel,
        _mode: WriteMode,
        before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        let name = before.map_or("", |row| row.name.as_str());
        self.0.push(format!("before_save:{}:{name}", given(am)));
        Ok(())
    }

    fn validate(&self, input: &ValidationInput<'_, customers::Entity>, _errors: &mut FieldErrors) {
        self.0.push(format!("validate:{}", given(input.after)));
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        _model: &customers::Model,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.0.push("after_save");
        Ok(())
    }
}

struct Observer(Log);

#[async_trait]
impl ChangeObserver for Observer {
    fn name(&self) -> &'static str {
        "observer"
    }

    async fn on_change(&self, _ctx: &Context, _change: &Change<'_>) -> Result<(), RepoError> {
        self.0.push("observer");
        Ok(())
    }
}

fn contacts_context(db: &DatabaseConnection) -> (Context, Log) {
    let log = Log::default();
    let mut r = registry();
    r.add(Contacts(log.clone()));
    r.observe(Observer(log.clone()));
    (context(db, user(ALL), r), log)
}

/// Runs `save`, `update` and `save_if` in turn with the same columns of the row `id`.
async fn each_update(
    ctx: &Context,
    id: i64,
    changes: customers::ActiveModel,
) -> [Result<customers::Model, RepoError>; 3] {
    let repo = ctx.repo::<Contacts>();
    let keyed = customers::ActiveModel {
        id: Unchanged(id),
        ..changes.clone()
    };
    [
        repo.save(keyed.clone()).await,
        repo.update(id, changes).await,
        repo.save_if(keyed, customers::Column::Id.eq(id)).await,
    ]
}

#[tokio::test]
async fn an_update_with_current_values_writes_nothing() {
    let mut db = db().await;
    let row = insert_customer(&db, "顧客", true).await;
    let sql = record_sql(&mut db);
    let (ctx, log) = contacts_context(&db);

    let same = customers::ActiveModel {
        name: Set(row.name.clone()),
        email: Set(row.email.clone()),
        ..Default::default()
    };
    for saved in each_update(&ctx, row.id, same).await {
        assert_eq!(saved.unwrap(), row);
    }

    assert!(writes(&sql.take()).is_empty());
    assert!(log.take().is_empty());
    assert_eq!(raw_customer(&db, row.id).await, Some(row));
}

#[tokio::test]
async fn an_update_gives_the_hooks_and_the_database_only_the_columns_that_differ() {
    let mut db = db().await;
    let row = insert_customer(&db, "顧客", true).await;
    let sql = record_sql(&mut db);
    let (ctx, log) = contacts_context(&db);
    let repo = ctx.repo::<Contacts>();
    let with_email = |email: &str| customers::ActiveModel {
        id: Unchanged(row.id),
        name: Set(row.name.clone()),
        email: Set(Some(email.to_string())),
        ..Default::default()
    };

    repo.save(with_email("a@example.com")).await.unwrap();
    repo.update(row.id, with_email("b@example.com"))
        .await
        .unwrap();
    let last = repo
        .save_if(
            with_email("c@example.com"),
            customers::Column::Email.eq("b@example.com"),
        )
        .await
        .unwrap();

    assert_eq!(last.email.as_deref(), Some("c@example.com"));
    assert!(last.modified > row.modified);
    let once = [
        "before_save:email:顧客",
        "validate:email",
        "after_save",
        "observer",
    ];
    assert_eq!(log.take(), once.repeat(3));
    let sql = sql.take();
    let updates = writes(&sql);
    assert_eq!(updates.len(), 3, "{updates:?}");
    for update in updates {
        let assignments = update.split(" WHERE ").next().unwrap();
        assert!(assignments.contains("email"), "{update}");
        assert!(!assignments.contains("name"), "{update}");
    }
}

#[tokio::test]
async fn an_update_refuses_an_unwritable_column_with_its_current_value() {
    let db = db().await;
    let row = insert_customer(&db, "顧客", true).await;
    let (ctx, log) = contacts_context(&db);

    let same = customers::ActiveModel {
        account_no: Set(row.account_no),
        ..Default::default()
    };
    for refused in each_update(&ctx, row.id, same).await {
        assert_forbidden(refused);
    }

    assert!(log.take().is_empty());
    assert_eq!(raw_customer(&db, row.id).await, Some(row));
}

//! An association kind of the application's own: it only reads, and takes no part in the checks of
//! the built-in declarations on the same foreign key.

use crate::common::{Conventions, PlainDome};
use std::any::Any;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use cakedome::Context;
use cakedome::association::{
    Association, AssociationType, BelongsToOf, Cardinality, Declaration, LoadQuery, Loadable,
    RelationInfo, RelationKind, target_subquery,
};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::policy::Action;
use cakedome::registry::{EntityMeta, Registry};
use cakedome::repo::{Containable, Loaded, Related, Repo, RepoError, typed_contain};
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, Condition, DatabaseConnection};
use serde_json::{Value, json};

use crate::common::registry;
use crate::entities::{customers, master_tags, orders};
use crate::schema_view::{Join, Relation, foreign_keys, relation_names, relations};
use crate::support::{context, db, insert_customer, insert_tag, user};

type Customers = PlainDome<customers::Entity>;
type Tags = PlainDome<master_tags::Entity>;
type Orders = PlainDome<orders::Entity>;

/// The old customer of an order, which was kept in `master_tags` under the same id.
#[derive(Debug)]
struct LegacyCustomer {
    inner: BelongsToOf<Orders, Tags>,
    verified: Arc<AtomicUsize>,
}

#[async_trait]
impl Association for LegacyCustomer {
    fn name(&self) -> &'static str {
        "legacy_customer"
    }

    fn target(&self) -> &'static str {
        self.inner.target()
    }

    fn info(&self) -> RelationInfo {
        let mut info = self.inner.info();
        info.name = "legacy_customer";
        info
    }

    fn cardinality(&self) -> Cardinality {
        self.inner.cardinality()
    }

    fn verify(&self, _owner: &EntityMeta, _registry: &Registry) {
        self.verified.fetch_add(1, Ordering::SeqCst);
    }

    async fn usable(&self, ctx: &Context) -> Result<bool, RepoError> {
        self.inner.usable(ctx).await
    }

    fn association_type(&self) -> AssociationType {
        self.inner.association_type()
    }

    async fn matching_condition(
        &self,
        ctx: &Context,
        target: Condition,
    ) -> Result<Condition, RepoError> {
        self.inner.matching_condition(ctx, target).await
    }

    fn typed_contain(&self) -> Box<dyn Any + Send + Sync> {
        Box::new(())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Declaration<orders::Entity> for LegacyCustomer {}

const CUSTOMER: BelongsToOf<Orders, Customers> =
    BelongsToOf::new("customer", orders::Column::CustomerId);

fn orders_context(
    db: &DatabaseConnection,
    configure: impl FnOnce(DomeConfig<'_, orders::Entity>),
) -> Context {
    let mut r = registry();
    r.add(Customers::new()).conventions();
    r.add(Tags::new()).conventions();
    configure(r.add(Orders::new()).conventions());
    r.verify();
    context(db, user(&["entity.*"]), r)
}

fn legacy(verified: &Arc<AtomicUsize>) -> LegacyCustomer {
    LegacyCustomer {
        inner: BelongsToOf::new("legacy", orders::Column::CustomerId),
        verified: Arc::clone(verified),
    }
}

fn order_of(customer: i64) -> orders::ActiveModel {
    orders::ActiveModel {
        customer_id: Set(customer),
        title: Set("注文".to_string()),
        ..Default::default()
    }
}

#[tokio::test]
async fn it_may_read_another_table_through_the_key_of_a_built_in_association() {
    let db = db().await;
    let customer = insert_customer(&db, "顧客", true).await;
    let verified = Arc::default();
    let ctx = orders_context(&db, |c| {
        c.association(legacy(&verified)).association(CUSTOMER);
    });
    assert_eq!(verified.load(Ordering::SeqCst), 1);
    let repo = ctx.repo::<Orders>();

    // The customer is checked and the tag, which does not exist, is not.
    let order = repo.insert(order_of(customer.id)).await.unwrap();
    let missing = repo.insert(order_of(customer.id + 1)).await;
    match missing {
        Err(RepoError::Validation(errors)) => {
            assert_eq!(errors.0["customer_id"][0].code, "invalid_ref");
        }
        other => panic!("expected a validation error: {other:?}"),
    }

    let old = async || {
        let condition = legacy(&verified)
            .matching_condition(&ctx, Condition::all())
            .await
            .unwrap();
        let rows = repo.find().filter(condition).all().await.unwrap();
        rows.into_iter().map(|row| row.id).collect::<Vec<_>>()
    };
    assert!(old().await.is_empty());
    let tag = insert_tag(&db, "旧顧客", true).await;
    assert_eq!(tag.id, customer.id);
    assert_eq!(old().await, [order.id]);
}

#[tokio::test]
async fn it_alone_adds_no_check_to_a_save() {
    let db = db().await;
    let ctx = orders_context(&db, |c| {
        c.association(legacy(&Arc::default()));
    });

    let order = ctx.repo::<Orders>().insert(order_of(999)).await.unwrap();

    assert_eq!(order.customer_id, 999);
}

#[tokio::test]
async fn the_schema_lists_it_without_its_join_and_without_a_foreign_key() {
    let db = db().await;
    let ctx = orders_context(&db, |c| {
        c.association(legacy(&Arc::default())).association(CUSTOMER);
    });

    let schema = ctx.repo::<Orders>().schema().await.unwrap();

    let join = Join::Direct("customer_id", "id");
    assert_eq!(
        relations(&schema),
        [
            Relation::belongs_to("legacy_customer", "master_tags", join).without_join(),
            Relation::belongs_to("customer", "customers", Join::Direct("customer_id", "id")),
        ]
    );
    assert_eq!(foreign_keys(&schema), [("customer_id", "customers", "id")]);

    let granted = ["entity.orders.*", "entity.customers.*"];
    let limited = ctx.with_extension(user(&granted));
    let schema = limited.repo::<Orders>().schema().await.unwrap();
    assert_eq!(relation_names(&schema), ["customer"]);
}

/// The tag whose code is the title of the order.
#[derive(Clone, Copy, Debug)]
struct TitleTag;

#[async_trait]
impl Association for TitleTag {
    fn name(&self) -> &'static str {
        "title_tag"
    }

    fn target(&self) -> &'static str {
        "master_tags"
    }

    fn info(&self) -> RelationInfo {
        RelationInfo {
            name: "title_tag",
            kind: RelationKind::Custom("by_code"),
            target: "master_tags",
            through: None,
            foreign_key: "title",
            target_foreign_key: None,
            binding_key: Some("code"),
            target_binding_key: None,
            filtered: false,
            finder: false,
            sort: Vec::new(),
        }
    }

    fn verify(&self, _owner: &EntityMeta, _registry: &Registry) {}

    async fn usable(&self, ctx: &Context) -> Result<bool, RepoError> {
        ctx.repo::<Tags>().can(Action::View).await
    }

    fn association_type(&self) -> AssociationType {
        AssociationType::ManyToOne
    }

    async fn matching_condition(
        &self,
        ctx: &Context,
        target: Condition,
    ) -> Result<Condition, RepoError> {
        let codes = target_subquery::<Tags>(ctx, "code", target).await?;
        Ok(Condition::all().add(orders::Column::Title.in_subquery(codes)))
    }

    fn typed_contain(&self) -> Box<dyn Any + Send + Sync> {
        typed_contain::<TitledOrders, _>(*self)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl Declaration<orders::Entity> for TitleTag {}

impl Related<orders::Model> for TitleTag {
    type Value = Option<Loaded<master_tags::Model>>;
    type Ref<'a> = Option<&'a Loaded<master_tags::Model>>;

    fn name(&self) -> &'static str {
        "title_tag"
    }

    fn pick(value: &Self::Value) -> Self::Ref<'_> {
        value.as_ref()
    }
}

#[async_trait]
impl Loadable<TitledOrders> for TitleTag {
    type Output = HashMap<String, master_tags::Model>;
    type Target = Tags;

    async fn load(
        self,
        handle: &Repo<'_, TitledOrders>,
        rows: &[orders::Model],
        query: LoadQuery<Tags>,
    ) -> Result<Self::Output, RepoError> {
        let titles = rows.iter().map(|row| row.title.as_str());
        let (condition, _) = query.into_parts();
        let tags = handle
            .context()
            .repo::<Tags>()
            .find()
            .for_association()
            .filter(condition.add(master_tags::Column::Code.is_in(titles)))
            .all()
            .await?;
        Ok(tags.into_iter().map(|t| (t.code.clone(), t)).collect())
    }
}

#[async_trait]
impl Containable<TitledOrders> for TitleTag {
    async fn fetch(
        self,
        handle: &Repo<'_, TitledOrders>,
        rows: &[orders::Model],
        query: LoadQuery<Tags>,
    ) -> Result<Vec<Vec<master_tags::Model>>, RepoError> {
        let tags = self.load(handle, rows, query).await?;
        let tag_of = |row: &orders::Model| tags.get(&row.title).cloned().into_iter().collect();
        Ok(rows.iter().map(tag_of).collect())
    }

    fn assemble(rows: Vec<Vec<Loaded<master_tags::Model>>>) -> Vec<Box<dyn Any + Send + Sync>> {
        rows.into_iter()
            .map(|tags| Box::new(tags.into_iter().next()) as Box<dyn Any + Send + Sync>)
            .collect()
    }
}

struct TitledOrders;

impl Dome for TitledOrders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions().association(TitleTag)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        vec!["title_tag"]
    }
}

#[tokio::test]
async fn a_kind_written_with_the_public_parts_is_read_like_a_built_in_one() {
    let db = db().await;
    let mut r = registry();
    r.add(Tags::new()).conventions();
    r.add(TitledOrders);
    r.verify();
    let ctx = context(&db, user(&["entity.*"]), r);
    let repo = ctx.repo::<TitledOrders>();
    let tag = insert_tag(&db, "urgent", true).await;
    let titled = |title: &str| orders::ActiveModel {
        title: Set(title.to_string()),
        ..order_of(1)
    };
    let tagged = repo.insert(titled(&tag.code)).await.unwrap();
    let plain = repo.insert(titled("other")).await.unwrap();

    let detail = repo.get_detail(tagged.id).await.unwrap();
    assert_eq!(detail.related(TitleTag).unwrap().unwrap().id, tag.id);
    let row = repo.to_json_one(&detail).await.unwrap();
    assert_eq!(row["title_tag"]["code"], json!(tag.code));
    let detail = repo.get_detail(plain.id).await.unwrap();
    let row = repo.to_json_one(&detail).await.unwrap();
    assert_eq!(row["title_tag"], Value::Null);

    let found = repo.find().has(TitleTag).all().await.unwrap();
    assert_eq!(found.iter().map(|o| o.id).collect::<Vec<_>>(), [tagged.id]);

    let limited = ctx.with_extension(user(&["entity.orders.*"]));
    let repo = limited.repo::<TitledOrders>();
    let detail = repo.get_detail(tagged.id).await.unwrap();
    assert!(detail.related(TitleTag).is_err());
}

#[tokio::test]
async fn its_string_column_is_saved_like_any_other() {
    let db = db().await;
    let mut r = registry();
    r.add(Tags::new()).conventions();
    r.add(TitledOrders);
    r.verify();
    let ctx = context(&db, user(&["entity.*"]), r);
    let repo = ctx.repo::<TitledOrders>();
    let untitled = orders::ActiveModel {
        title: Set(String::new()),
        ..Default::default()
    };

    let order = repo.insert(order_of(1)).await.unwrap();
    let saved = repo.update(order.id, untitled).await.unwrap();

    assert_eq!(saved.title, "");
}

//! The checks `attach` and `sync` make on the targets, also when the join table's Dome checks the
//! same rows through its own belongsTo associations.

use crate::common::Conventions;
use std::any::Any;

use cakedome::Context;
use cakedome::association::{
    Association, AssociationType, BelongsToOf, Cardinality, ManyToManyOf, RelationInfo,
};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::key::RowId;
use cakedome::marshal::WriteMode;
use cakedome::policy::Action;
use cakedome::registry::{EntityMeta, Registry};
use cakedome::repo::{FindOptions, FindQuery, RepoError};
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, EntityTrait, PaginatorTrait,
    QueryFilter,
};

use crate::common::registry;
use crate::entities::{master_tags, orders, setting_order_tags};
use crate::relation_edit::{indexed, insert_order, insert_pair, pairs_of, record_sql};
use crate::support::{db, insert_tag, system_context};

struct Orders;

impl Orders {
    const TAGS: ManyToManyOf<Self, Links, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

impl Dome for Orders {
    type Entity = orders::Entity;

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::TAGS)
    }
}

/// `row_access(View)` hides the code "hidden".
struct Tags;

#[async_trait]
impl Dome for Tags {
    type Entity = master_tags::Entity;

    async fn row_access(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::View => Condition::all().add(master_tags::Column::Code.ne("hidden")),
            _ => Condition::all(),
        })
    }
}

/// Another entity on the table of `Tags`.
mod strict_tags {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "master_tags")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub code: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// `row_access(View)` hides the code "strict", which `Tags` shows.
struct StrictTags;

#[async_trait]
impl Dome for StrictTags {
    type Entity = strict_tags::Entity;

    fn dome_name() -> &'static str {
        "strict_tags"
    }

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all().add(strict_tags::Column::Code.ne("strict")))
    }
}

/// The join rows, with a belongsTo on both keys. A new pair gets the position 0.
struct Links;

#[async_trait]
impl Dome for Links {
    type Entity = setting_order_tags::Entity;

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut setting_order_tags::ActiveModel,
        mode: WriteMode,
        _before: Option<&setting_order_tags::Model>,
    ) -> Result<(), RepoError> {
        if mode == WriteMode::Add {
            am.seq = Set(0);
        }
        Ok(())
    }
}

/// `strict` makes the tag of a join row belong to `StrictTags` rather than `Tags`.
fn links_context(db: &DatabaseConnection, strict: bool) -> Context {
    let mut r = registry();
    r.add(Orders);
    r.add(Tags).conventions();
    r.add(StrictTags);
    let links = r.add(Links).association(BelongsToOf::<Links, Orders>::new(
        "order",
        setting_order_tags::Column::OrderId,
    ));
    if strict {
        links.association(BelongsToOf::<Links, StrictTags>::new(
            "tag",
            setting_order_tags::Column::TagId,
        ));
    } else {
        links.association(BelongsToOf::<Links, Tags>::new(
            "tag",
            setting_order_tags::Column::TagId,
        ));
    }
    r.verify();
    system_context(db, r)
}

fn reads_of(sql: &[String], table: &str) -> usize {
    let quoted = [format!("FROM \"{table}\""), format!("FROM `{table}`")];
    sql.iter()
        .filter(|q| quoted.iter().any(|t| q.contains(t.as_str())))
        .count()
}

#[tokio::test]
async fn the_targets_are_read_once_however_many_are_linked() {
    let mut db = db().await;
    let order = insert_order(&db, "注文").await;
    let other = insert_order(&db, "別の注文").await;
    let mut tags = Vec::new();
    for i in 0..20 {
        tags.push(insert_tag(&db, &format!("t{i}"), true).await.id);
    }
    let sql = record_sql(&mut db);
    let ctx = links_context(&db, false);
    let repo = ctx.repo::<Orders>();

    let links = repo.belongs_to_many(Orders::TAGS, order.id);
    links.attach(tags.clone()).await.unwrap();
    let attached = sql.take();
    let links = repo.belongs_to_many(Orders::TAGS, other.id);
    links.sync(tags.clone()).await.unwrap();
    let synced = sql.take();

    for (name, sql) in [("attach", attached), ("sync", synced)] {
        assert_eq!(reads_of(&sql, "master_tags"), 1, "{name}: {sql:#?}");
        // The parent is locked first, and then checked once as the join rows' own belongsTo.
        assert_eq!(reads_of(&sql, "orders"), 2, "{name}: {sql:#?}");
    }
    for id in [order.id, other.id] {
        let linked: Vec<i64> = pairs_of(&db, id).await.into_iter().map(|p| p.0).collect();
        assert_eq!(linked, tags);
    }
}

#[tokio::test]
async fn each_target_that_cannot_be_linked_is_reported_at_its_position() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let linked = insert_tag(&db, "linked", true).await;
    let free = insert_tag(&db, "free", true).await;
    let hidden = insert_tag(&db, "hidden", true).await;
    let inactive = insert_tag(&db, "inactive", false).await;
    insert_pair(&db, order.id, linked.id, "memo").await;
    let ctx = links_context(&db, false);
    let links = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);

    let ids = vec![
        hidden.id,
        free.id,
        linked.id,
        inactive.id,
        free.id,
        hidden.id,
        9_999,
    ];
    let expected = (
        "tags",
        vec![
            (0, None, "invalid_ref"),
            (3, None, "invalid_ref"),
            (4, None, "duplicate"),
            (5, None, "duplicate"),
            (6, None, "invalid_ref"),
        ],
    );

    assert_eq!(indexed(links.attach(ids.clone()).await), expected);
    assert_eq!(indexed(links.sync(ids).await), expected);
    assert_eq!(pairs_of(&db, order.id).await.len(), 1);
}

/// The check of a belongsTo to another Dome is not the one `attach` made.
#[tokio::test]
async fn a_belongs_to_of_the_join_row_to_another_dome_is_still_checked() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let plain = insert_tag(&db, "plain", true).await;
    let strict = insert_tag(&db, "strict", true).await;
    let ctx = links_context(&db, true);

    let result = ctx
        .repo::<Orders>()
        .belongs_to_many(Orders::TAGS, order.id)
        .attach(vec![plain.id, strict.id])
        .await;

    let field = Some("tag_id".to_string());
    assert_eq!(indexed(result), ("tags", vec![(1, field, "invalid_ref")]));
    assert!(pairs_of(&db, order.id).await.is_empty());
}

/// The order of a join row. A save may refer to it only while it has no join row yet.
#[derive(Debug)]
struct EmptyOrder(BelongsToOf<Links, Orders>);

#[async_trait]
impl Association for EmptyOrder {
    fn name(&self) -> &'static str {
        self.0.name()
    }

    fn target(&self) -> &'static str {
        self.0.target()
    }

    fn info(&self) -> RelationInfo {
        self.0.info()
    }

    fn cardinality(&self) -> Cardinality {
        self.0.cardinality()
    }

    fn owner_foreign_key(&self) -> Option<&'static str> {
        self.0.owner_foreign_key()
    }

    fn verify(&self, _owner: &EntityMeta, _registry: &Registry) {}

    async fn usable(&self, ctx: &Context) -> Result<bool, RepoError> {
        self.0.usable(ctx).await
    }

    fn association_type(&self) -> AssociationType {
        self.0.association_type()
    }

    async fn matching_condition(
        &self,
        ctx: &Context,
        target: Condition,
    ) -> Result<Condition, RepoError> {
        self.0.matching_condition(ctx, target).await
    }

    fn typed_contain(&self) -> Box<dyn Any + Send + Sync> {
        self.0.typed_contain()
    }

    async fn check_exists(&self, ctx: &Context, id: &RowId) -> Result<bool, RepoError> {
        let pairs = setting_order_tags::Entity::find()
            .filter(setting_order_tags::Column::OrderId.eq(sea_orm::Value::from(id)))
            .count(&ctx.conn())
            .await?;
        Ok(pairs == 0)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[tokio::test]
async fn an_association_of_the_application_checks_every_join_row() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let first = insert_tag(&db, "t1", true).await;
    let second = insert_tag(&db, "t2", true).await;
    let mut r = registry();
    r.add(Orders);
    r.add(Tags).conventions();
    r.add(Links).add_association(EmptyOrder(BelongsToOf::new(
        "order",
        setting_order_tags::Column::OrderId,
    )));
    r.verify();
    let ctx = system_context(&db, r);
    let links = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);

    let ids = vec![first.id, second.id];
    let field = || Some("order_id".to_string());
    let expected = ("tags", vec![(1, field(), "invalid_ref")]);
    assert_eq!(indexed(links.attach(ids.clone()).await), expected);
    assert_eq!(indexed(links.sync(ids).await), expected);
    assert!(pairs_of(&db, order.id).await.is_empty());
}

/// Orders linked by their customer id, which is no key of theirs.
struct Peers;

impl Peers {
    const PEERS: ManyToManyOf<Self, PeerLinks, Peers, i64, i64> = ManyToManyOf::new(
        "peers",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    )
    .target_binding_key::<i64>(orders::Column::CustomerId);
}

impl Dome for Peers {
    type Entity = orders::Entity;

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::PEERS)
    }
}

/// Reading the pairs moves the order titled "moved" to the customer 999, as another transaction
/// can between the reads of `attach`.
struct PeerLinks;

#[async_trait]
impl Dome for PeerLinks {
    type Entity = setting_order_tags::Entity;

    fn initialize(
        e: DomeConfig<'_, setting_order_tags::Entity>,
    ) -> DomeConfig<'_, setting_order_tags::Entity> {
        e.association(
            BelongsToOf::<Self, Peers>::new("peer", setting_order_tags::Column::TagId)
                .binding_key::<i64>(orders::Column::CustomerId),
        )
    }

    async fn before_find(
        &self,
        ctx: &Context,
        _query: &mut FindQuery<setting_order_tags::Entity>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        let sql = "UPDATE orders SET customer_id = 999 WHERE title = 'moved'";
        ctx.conn().execute_unprepared(sql).await?;
        Ok(())
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut setting_order_tags::ActiveModel,
        _mode: WriteMode,
        _before: Option<&setting_order_tags::Model>,
    ) -> Result<(), RepoError> {
        am.seq = Set(0);
        Ok(())
    }
}

#[tokio::test]
async fn a_value_the_target_no_longer_has_is_not_linked() {
    let db = db().await;
    let order = insert_order(&db, "注文").await;
    let kept = insert_order(&db, "kept").await;
    let moved = insert_order(&db, "moved").await;
    let mut r = registry();
    r.add(Peers);
    r.add(PeerLinks);
    r.verify();
    let ctx = system_context(&db, r);
    let links = ctx.repo::<Peers>().belongs_to_many(Peers::PEERS, order.id);

    let field = Some("tag_id".to_string());
    assert_eq!(
        indexed(links.attach(vec![kept.id, moved.id]).await),
        ("peers", vec![(1, field, "invalid_ref")])
    );
    assert!(pairs_of(&db, order.id).await.is_empty());

    links.attach(vec![kept.id]).await.unwrap();
    let linked: Vec<i64> = pairs_of(&db, order.id).await.iter().map(|p| p.0).collect();
    assert_eq!(linked, [kept.customer_id]);
}

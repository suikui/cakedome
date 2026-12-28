//! The checks `attach` and `sync` make on the targets, also when the join table's Dome checks the
//! same rows through its own belongsTo associations.

use crate::common::Conventions;

use cakedome::Context;
use cakedome::association::{BelongsToOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::policy::{Action, ColumnAccess};
use cakedome::repo::{FindOptions, FindQuery, RepoError};
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, EntityTrait, PaginatorTrait,
    QueryFilter,
};
use serde_json::json;

use crate::common::{PlainDome, registry};
use crate::entities::{master_tags, orders, setting_order_tags};
use crate::entity_macro::entity;
use crate::relation_edit::insert_pair;
use crate::support::{
    create_table, db, in_transaction, indexed, insert_order_of_new_customer, insert_tag, pairs_of,
    record_sql, system_context,
};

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

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::TAGS)
    }
}

/// `row_access(View)` hides the code "hidden".
struct Tags;

#[async_trait]
impl Dome for Tags {
    type Entity = master_tags::Entity;

    crate::common::can_by_user!();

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
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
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

    crate::common::can_by_user!();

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

    crate::common::can_by_user!();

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
    let order = insert_order_of_new_customer(&db, "注文").await;
    let other = insert_order_of_new_customer(&db, "別の注文").await;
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
        // The parent is read first, and then checked once as the join rows' own belongsTo.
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
    let order = insert_order_of_new_customer(&db, "注文").await;
    let linked = insert_tag(&db, "linked", true).await;
    let free = insert_tag(&db, "free", true).await;
    let hidden = insert_tag(&db, "hidden", true).await;
    insert_pair(&db, order.id, linked.id, "memo").await;
    let ctx = links_context(&db, false);
    let links = ctx.repo::<Orders>().belongs_to_many(Orders::TAGS, order.id);

    let ids = vec![hidden.id, free.id, linked.id, free.id, hidden.id, 9_999];
    let expected = (
        "tags",
        vec![(0, None, "invalid_ref"), (5, None, "invalid_ref")],
    );

    assert_eq!(indexed(links.attach(ids.clone()).await), expected);
    assert_eq!(indexed(links.sync(ids).await), expected);
    assert_eq!(pairs_of(&db, order.id).await.len(), 1);
}

/// The check of a belongsTo to another Dome is not the one `attach` made.
#[tokio::test]
async fn a_belongs_to_of_the_join_row_to_another_dome_is_still_checked() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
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
    let linked: Vec<i64> = pairs_of(&db, order.id).await.iter().map(|p| p.0).collect();
    assert_eq!(linked, [plain.id]);
}

/// Adding the first pair of an order soft-deletes the tag "retired".
struct RetiringLinks;

#[async_trait]
impl Dome for RetiringLinks {
    type Entity = setting_order_tags::Entity;

    crate::common::can_by_user!();

    fn initialize(
        e: DomeConfig<'_, setting_order_tags::Entity>,
    ) -> DomeConfig<'_, setting_order_tags::Entity> {
        e.conventions()
            .association(BelongsToOf::<Self, RetiredTags>::new(
                "tag",
                setting_order_tags::Column::TagId,
            ))
    }

    async fn after_save(
        &self,
        ctx: &Context,
        _model: &setting_order_tags::Model,
        _mode: WriteMode,
        _before: Option<&setting_order_tags::Model>,
    ) -> Result<(), RepoError> {
        let sql = "UPDATE master_tags SET is_active = FALSE WHERE code = 'retired'";
        ctx.conn().execute_unprepared(sql).await?;
        Ok(())
    }
}

struct RetiredTags;

impl Dome for RetiredTags {
    type Entity = master_tags::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, master_tags::Entity>) -> DomeConfig<'_, master_tags::Entity> {
        e.soft_deleted_when_false(master_tags::Column::IsActive)
    }
}

struct RetiringOrders;

impl RetiringOrders {
    const TAGS: ManyToManyOf<Self, RetiringLinks, RetiredTags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

impl Dome for RetiringOrders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::TAGS)
    }
}

/// A check for each pair would not help: a hook of a later pair can delete an earlier target too.
#[tokio::test]
async fn a_target_that_a_hook_of_an_earlier_pair_deletes_is_still_linked() {
    let db = db().await;
    for syncing in [false, true] {
        let order = insert_order_of_new_customer(&db, "注文").await;
        let kept = insert_tag(&db, "kept", true).await.id;
        let retired = insert_tag(&db, "retired", true).await.id;
        let mut r = registry();
        r.add(RetiringOrders);
        r.add(RetiredTags);
        r.add(RetiringLinks);
        r.verify();
        let ctx = system_context(&db, r);
        let tags = ctx
            .repo::<RetiringOrders>()
            .belongs_to_many(RetiringOrders::TAGS, order.id);

        let ids = vec![kept, retired];
        if syncing {
            tags.sync(ids).await.unwrap();
        } else {
            tags.attach(ids).await.unwrap();
        }

        let linked: Vec<i64> = pairs_of(&db, order.id).await.iter().map(|p| p.0).collect();
        assert_eq!(linked, [kept, retired], "syncing: {syncing}");
        let deleted = master_tags::Entity::find_by_id(retired).one(&*db).await;
        assert!(!deleted.unwrap().unwrap().is_active);
    }
}

entity!(shops, "shops", {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
});
entity!(parts, "parts", {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
    pub code: i64,
    pub active: bool,
});
entity!(keyed_parts, "keyed_parts", {
    #[sea_orm(primary_key, auto_increment = false)]
    pub maker: i64,
    #[sea_orm(primary_key, auto_increment = false)]
    pub code: i64,
    pub active: bool,
});
entity!(shop_parts, "shop_parts", {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub shop_id: i64,
    pub part_code: i64,
});

type Shops = PlainDome<shops::Entity>;
type Parts = PlainDome<parts::Entity>;
type KeyedParts = PlainDome<keyed_parts::Entity>;

/// Adding a row deletes the part with the code 2.
struct ShopParts;

#[async_trait]
impl Dome for ShopParts {
    type Entity = shop_parts::Entity;

    crate::common::can_by_user!();

    async fn after_save(
        &self,
        ctx: &Context,
        _model: &shop_parts::Model,
        _mode: WriteMode,
        _before: Option<&shop_parts::Model>,
    ) -> Result<(), RepoError> {
        for table in ["parts", "keyed_parts"] {
            let sql = format!("UPDATE {table} SET active = FALSE WHERE code = 2");
            ctx.conn().execute_unprepared(&sql).await?;
        }
        Ok(())
    }
}

/// The value of a column that is no part of the primary key can belong to another row by then, so the
/// belongsTo of the join row looks for it again.
#[tokio::test]
async fn a_target_that_a_hook_deletes_is_refused_only_by_a_column_outside_its_key() {
    const PARTS: ManyToManyOf<Shops, ShopParts, Parts, i64, i64> = ManyToManyOf::new(
        "parts",
        shop_parts::Column::ShopId,
        shop_parts::Column::PartCode,
    )
    .target_binding_key::<i64>(parts::Column::Code);
    const KEYED_PARTS: ManyToManyOf<Shops, ShopParts, KeyedParts, i64, i64> = ManyToManyOf::new(
        "parts",
        shop_parts::Column::ShopId,
        shop_parts::Column::PartCode,
    )
    .target_binding_key::<i64>(keyed_parts::Column::Code);

    let db = db().await;
    create_table(&db, shops::Entity).await;
    create_table(&db, parts::Entity).await;
    create_table(&db, keyed_parts::Entity).await;
    create_table(&db, shop_parts::Entity).await;
    for shop in [1, 2] {
        let shop = shops::ActiveModel { id: Set(shop) };
        shops::Entity::insert(shop).exec(&*db).await.unwrap();
    }
    for code in [1, 2] {
        let part = parts::ActiveModel {
            id: Set(code + 10),
            code: Set(code),
            active: Set(true),
        };
        parts::Entity::insert(part).exec(&*db).await.unwrap();
        let part = keyed_parts::ActiveModel {
            maker: Set(7),
            code: Set(code),
            active: Set(true),
        };
        keyed_parts::Entity::insert(part).exec(&*db).await.unwrap();
    }

    let mut r = registry();
    r.add(Shops::new()).association(PARTS);
    r.add(Parts::new())
        .soft_deleted_when_false(parts::Column::Active);
    r.add(ShopParts).association(
        BelongsToOf::<ShopParts, Parts>::new("part", shop_parts::Column::PartCode)
            .binding_key::<i64>(parts::Column::Code),
    );
    r.verify();
    let ctx = system_context(&db, r);
    let refused = in_transaction(&ctx, async |tx| {
        let shops = tx.repo::<Shops>();
        shops.belongs_to_many(PARTS, 1).attach(vec![11, 12]).await
    })
    .await;
    let field = Some("part_code".to_string());
    assert_eq!(indexed(refused), ("parts", vec![(1, field, "invalid_ref")]));

    let mut r = registry();
    r.add(Shops::new()).association(KEYED_PARTS);
    r.add(KeyedParts::new())
        .soft_deleted_when_false(keyed_parts::Column::Active);
    r.add(ShopParts).association(
        BelongsToOf::<ShopParts, KeyedParts>::new("part", shop_parts::Column::PartCode)
            .binding_key::<i64>(keyed_parts::Column::Code),
    );
    r.verify();
    let ctx = system_context(&db, r);
    let shops = ctx.repo::<Shops>();
    let keys = vec![(7, 1), (7, 2)];
    let linked = shops.belongs_to_many(KEYED_PARTS, 2).attach(keys).await;
    linked.unwrap();

    let rows = shop_parts::Entity::find().all(&*db).await.unwrap();
    let mut rows: Vec<_> = rows.iter().map(|r| (r.shop_id, r.part_code)).collect();
    rows.sort();
    assert_eq!(rows, [(2, 1), (2, 2)]);
}

/// Join rows of which an order takes only one.
struct OnlyLink;

#[async_trait]
impl Dome for OnlyLink {
    type Entity = setting_order_tags::Entity;

    crate::common::can_by_user!();

    fn initialize(
        e: DomeConfig<'_, setting_order_tags::Entity>,
    ) -> DomeConfig<'_, setting_order_tags::Entity> {
        e.association(BelongsToOf::<Self, OneTagOrders>::new(
            "order",
            setting_order_tags::Column::OrderId,
        ))
    }

    async fn before_save(
        &self,
        ctx: &Context,
        am: &mut setting_order_tags::ActiveModel,
        _mode: WriteMode,
        _before: Option<&setting_order_tags::Model>,
    ) -> Result<(), RepoError> {
        am.seq = Set(0);
        let links = setting_order_tags::Entity::find()
            .filter(setting_order_tags::Column::OrderId.eq(*am.order_id.as_ref()))
            .count(&ctx.conn())
            .await?;
        if links == 0 {
            return Ok(());
        }
        let mut errors = FieldErrors::default();
        errors.add("order_id", "taken", "The order has a tag");
        Err(RepoError::Validation(errors))
    }
}

struct OneTagOrders;

impl OneTagOrders {
    const TAGS: ManyToManyOf<Self, OnlyLink, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

impl Dome for OneTagOrders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::TAGS)
    }
}

/// The order is checked once for all rows, but a condition of the application runs for each.
#[tokio::test]
async fn before_save_of_the_join_dome_runs_for_every_join_row() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await;
    let first = insert_tag(&db, "t1", true).await;
    let second = insert_tag(&db, "t2", true).await;
    let mut r = registry();
    r.add(OneTagOrders);
    r.add(Tags).conventions();
    r.add(OnlyLink);
    r.verify();
    let ctx = system_context(&db, r);

    let ids = vec![first.id, second.id];
    let field = || Some("order_id".to_string());
    let expected = ("tags", vec![(1, field(), "taken")]);
    for sync in [false, true] {
        let refused = in_transaction(&ctx, async |tx| {
            let orders = tx.repo::<OneTagOrders>();
            let links = orders.belongs_to_many(OneTagOrders::TAGS, order.id);
            match sync {
                true => links.sync(ids.clone()).await,
                false => links.attach(ids.clone()).await,
            }
        });
        assert_eq!(indexed(refused.await), expected);
    }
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

    crate::common::can_by_user!();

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

    crate::common::can_by_user!();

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
    let order = insert_order_of_new_customer(&db, "注文").await;
    let kept = insert_order_of_new_customer(&db, "kept").await;
    let moved = insert_order_of_new_customer(&db, "moved").await;
    let mut r = registry();
    r.add(Peers);
    r.add(PeerLinks);
    r.verify();
    let ctx = system_context(&db, r);
    let links = ctx.repo::<Peers>().belongs_to_many(Peers::PEERS, order.id);

    let field = Some("tag_id".to_string());
    let refused = in_transaction(&ctx, async |tx| {
        let links = tx.repo::<Peers>().belongs_to_many(Peers::PEERS, order.id);
        links.attach(vec![kept.id, moved.id]).await
    });
    assert_eq!(
        indexed(refused.await),
        ("peers", vec![(1, field, "invalid_ref")])
    );
    assert!(pairs_of(&db, order.id).await.is_empty());

    links.attach(vec![kept.id]).await.unwrap();
    let linked: Vec<i64> = pairs_of(&db, order.id).await.iter().map(|p| p.0).collect();
    assert_eq!(linked, [kept.customer_id]);
}

/// The join rows, whose keys the caller may not write.
struct FixedLinks;

#[async_trait]
impl Dome for FixedLinks {
    type Entity = setting_order_tags::Entity;

    crate::common::can_by_user!();

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<setting_order_tags::Entity>, RepoError> {
        Ok(ColumnAccess::all()
            .read_only(setting_order_tags::Column::OrderId)
            .hide(setting_order_tags::Column::TagId))
    }
}

struct FixedOrders;

impl FixedOrders {
    const TAGS: ManyToManyOf<Self, FixedLinks, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

impl Dome for FixedOrders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::TAGS)
    }
}

#[tokio::test]
async fn attach_and_sync_set_keys_the_caller_may_not_write() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "注文").await.id;
    let a = insert_tag(&db, "a", true).await.id;
    let b = insert_tag(&db, "b", true).await.id;
    let mut r = registry();
    r.add(FixedOrders);
    r.add(FixedLinks)
        .conventions()
        .default(setting_order_tags::Column::Seq, json!(0));
    r.add(Tags).conventions();
    let ctx = system_context(&db, r);
    let tags = ctx
        .repo::<FixedOrders>()
        .belongs_to_many(FixedOrders::TAGS, order);

    tags.attach(vec![a]).await.unwrap();
    tags.sync(vec![b]).await.unwrap();

    assert_eq!(pairs_of(&db, order).await, [(b, 0, None)]);
    let direct = setting_order_tags::ActiveModel {
        order_id: Set(order),
        tag_id: Set(a),
        ..Default::default()
    };
    let res = ctx.repo::<FixedLinks>().insert(direct).await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
}

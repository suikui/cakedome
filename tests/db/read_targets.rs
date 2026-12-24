//! What `load` and `contain` return for repeated parents, repeated join rows and targets that share
//! a key, and `related` with a declaration of another kind.

use crate::common::Conventions;
use crate::common::PlainDome;

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, HasOneOf, ManyToManyOf, SortOrder};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::repo::{Loaded, NotLoaded};
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, Set};

use crate::common::registry;
use crate::entities::{customers, master_tags, order_items, orders, setting_order_tags};
use crate::support::{db, insert_customer, insert_tag, past, system_context};

struct Orders;

impl Orders {
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, Links, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );

    /// Not registered: the names of the associations above with another kind.
    const ONE_ITEM: HasOneOf<Self, Items> = HasOneOf::new("items", order_items::Column::OrderId);
    const ONE_CUSTOMER: HasOneOf<Self, Customers> =
        HasOneOf::new("customer", customers::Column::AccountNo);
    const MANY_TAGS: HasManyOf<Self, Tags> = HasManyOf::new("tags", master_tags::Column::Id);
}

impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::CUSTOMER)
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }
}

/// Orders with the first item only.
struct OrdersWithOneItem;

impl OrdersWithOneItem {
    const ITEM: HasOneOf<Self, Items> = HasOneOf::new("item", order_items::Column::OrderId);
}

impl Dome for OrdersWithOneItem {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::ITEM)
    }
}

/// Orders whose join rows store the target order's customer id, which several orders share.
struct OrdersByCustomer;

impl OrdersByCustomer {
    const PEERS: ManyToManyOf<Self, Links, Self, i64, i64> = ManyToManyOf::new(
        "peers",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    )
    .target_binding_key::<i64>(orders::Column::CustomerId)
    .sort(&[(orders::Column::Title, SortOrder::Asc)]);
}

impl Dome for OrdersByCustomer {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions().association(Self::PEERS)
    }
}

type Customers = PlainDome<customers::Entity>;
type Items = PlainDome<order_items::Entity>;
type Tags = PlainDome<master_tags::Entity>;
type Links = PlainDome<setting_order_tags::Entity>;

fn shop<D: Dome<Entity = orders::Entity>>(db: &DatabaseConnection, dome: D) -> Context {
    let mut r = registry();
    r.add(dome);
    r.add(Customers::new()).conventions();
    r.add(Items::new()).conventions();
    r.add(Tags::new()).conventions();
    r.add(Links::new()).conventions();
    r.verify();
    system_context(db, r)
}

async fn order(db: &DatabaseConnection, customer_id: i64, title: &str) -> orders::Model {
    orders::ActiveModel {
        customer_id: Set(customer_id),
        title: Set(title.to_string()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn item(db: &DatabaseConnection, order_id: i64, name: &str, seq: i32) {
    order_items::ActiveModel {
        order_id: Set(order_id),
        name: Set(name.to_string()),
        seq: Set(seq),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
}

async fn link(db: &DatabaseConnection, order_id: i64, tag_id: i64, seq: i32, note: &str) {
    setting_order_tags::ActiveModel {
        order_id: Set(order_id),
        tag_id: Set(tag_id),
        seq: Set(seq),
        note: Set(Some(note.to_string())),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
}

fn names(items: &[order_items::Model]) -> Vec<&str> {
    items.iter().map(|i| i.name.as_str()).collect()
}

#[tokio::test]
async fn a_parent_given_twice_is_loaded_like_one() {
    let db = db().await;
    let customer = insert_customer(&db, "A", true).await;
    let tag = insert_tag(&db, "t", true).await;
    let o = order(&db, customer.id, "注文").await;
    let empty = order(&db, customer.id, "明細なし").await;
    item(&db, o.id, "1", 1).await;
    item(&db, o.id, "2", 2).await;
    link(&db, o.id, tag.id, 1, "n").await;
    let rows = [o.clone(), empty.clone(), o.clone()];

    let ctx = shop(&db, Orders);
    let repo = ctx.repo::<Orders>();
    let items = repo.load(&rows, Orders::ITEMS).await.unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(names(&items[&o.id]), ["1", "2"]);
    assert!(items[&empty.id].is_empty());

    let tags = repo.load(&rows, Orders::TAGS).await.unwrap();
    assert_eq!(tags.len(), 2);
    assert_eq!(tags[&o.id], [tag]);
    assert!(tags[&empty.id].is_empty());

    let customers = repo.load(&rows, Orders::CUSTOMER).await.unwrap();
    assert_eq!(customers.len(), 1);
    assert_eq!(customers[&customer.id], customer);

    let ctx = shop(&db, OrdersWithOneItem);
    let first = ctx
        .repo::<OrdersWithOneItem>()
        .load(&rows, OrdersWithOneItem::ITEM)
        .await
        .unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[&o.id].name, "1");
}

#[tokio::test]
async fn a_has_one_with_two_rows_gives_the_first_in_read_order() {
    let db = db().await;
    let customer = insert_customer(&db, "A", true).await;
    let o = order(&db, customer.id, "注文").await;
    item(&db, o.id, "後", 2).await;
    item(&db, o.id, "先", 1).await;

    let ctx = shop(&db, OrdersWithOneItem);
    let rows = ctx
        .repo::<OrdersWithOneItem>()
        .find()
        .contain(OrdersWithOneItem::ITEM)
        .all()
        .await
        .unwrap();
    let first = rows[0].related(OrdersWithOneItem::ITEM).unwrap().unwrap();
    assert_eq!(first.name, "先");
}

/// Without a unique index on the pair, the join table can hold it twice. The target is then there
/// for each join row, and carries the first of them.
#[tokio::test]
async fn a_pair_in_two_join_rows_gives_the_target_twice_with_the_first_row() {
    let db = db().await;
    let customer = insert_customer(&db, "A", true).await;
    let (t, u) = (
        insert_tag(&db, "t", true).await,
        insert_tag(&db, "u", true).await,
    );
    let o = order(&db, customer.id, "注文").await;
    link(&db, o.id, t.id, 1, "1").await;
    link(&db, o.id, u.id, 2, "2").await;
    link(&db, o.id, t.id, 3, "3").await;

    let ctx = shop(&db, Orders);
    let repo = ctx.repo::<Orders>();
    let loaded = repo
        .load(std::slice::from_ref(&o), Orders::TAGS)
        .await
        .unwrap();
    assert_eq!(loaded[&o.id], [t.clone(), u.clone(), t.clone()]);

    let rows = repo.find().contain(Orders::TAGS).all().await.unwrap();
    let read: Vec<(&str, Option<&str>)> = rows[0]
        .related(Orders::TAGS)
        .unwrap()
        .iter()
        .map(|tag| {
            let link = tag.join_data(Orders::TAGS).unwrap();
            (tag.code.as_str(), link.note.as_deref())
        })
        .collect();
    assert_eq!(read, [("t", Some("1")), ("u", Some("2")), ("t", Some("1"))]);
}

#[tokio::test]
async fn targets_that_share_a_key_give_the_first_one_at_its_own_place() {
    let db = db().await;
    let (a, b, c) = (
        insert_customer(&db, "A", true).await,
        insert_customer(&db, "B", true).await,
        insert_customer(&db, "C", true).await,
    );
    let o = order(&db, c.id, "注文").await;
    order(&db, a.id, "1 A").await;
    order(&db, b.id, "2 B").await;
    order(&db, a.id, "3 A").await;
    link(&db, o.id, b.id, 1, "b").await;
    link(&db, o.id, a.id, 2, "a").await;

    let ctx = shop(&db, OrdersByCustomer);
    let rows = ctx
        .repo::<OrdersByCustomer>()
        .find()
        .filter(orders::Column::Id.eq(o.id))
        .contain(OrdersByCustomer::PEERS)
        .all()
        .await
        .unwrap();
    let titles: Vec<&str> = rows[0]
        .related(OrdersByCustomer::PEERS)
        .unwrap()
        .iter()
        .map(|peer| peer.title.as_str())
        .collect();
    assert_eq!(titles, ["1 A", "2 B"]);
}

#[tokio::test]
async fn related_with_a_declaration_of_another_kind_is_not_loaded() {
    let db = db().await;
    let customer = insert_customer(&db, "A", true).await;
    let o = order(&db, customer.id, "注文").await;
    item(&db, o.id, "1", 1).await;
    let tag = insert_tag(&db, "t", true).await;
    link(&db, o.id, tag.id, 1, "n").await;

    let ctx = shop(&db, Orders);
    let rows: Vec<Loaded<orders::Model>> = ctx
        .repo::<Orders>()
        .find()
        .contain(Orders::ITEMS)
        .contain(Orders::CUSTOMER)
        .contain(Orders::TAGS.query(|q| q))
        .all()
        .await
        .unwrap();
    let row = &rows[0];
    assert_eq!(row.related(Orders::ITEMS).unwrap().len(), 1);
    assert_eq!(row.related(Orders::ITEMS.query(|q| q)).unwrap().len(), 1);
    assert!(row.related(Orders::CUSTOMER).unwrap().is_some());
    assert_eq!(row.related(Orders::TAGS).unwrap().len(), 1);

    let not_loaded = |name| NotLoaded { name };
    let one_item = row.related(Orders::ONE_ITEM);
    assert_eq!(one_item.unwrap_err(), not_loaded("items"));
    let one_customer = row.related(Orders::ONE_CUSTOMER);
    assert_eq!(one_customer.unwrap_err(), not_loaded("customer"));
    let many_tags = row.related(Orders::MANY_TAGS);
    assert_eq!(many_tags.unwrap_err(), not_loaded("tags"));
}

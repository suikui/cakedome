//! Operations on more rows than a database takes as the values of one statement.

use crate::common::Conventions;
use crate::common::PlainDome;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::policy::ColumnAccess;
use cakedome::repo::{IndexedFieldError, RepoError};
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, PaginatorTrait,
};

use crate::common::registry;
use crate::entities::{customers, master_tags, order_items, orders, setting_order_tags};
use crate::support::{db, insert_customer, past, system_context};

/// More than the 32,766 values SQLite takes. PostgreSQL and MySQL take 65,535; the tests check the
/// number of values on them rather than insert that many rows.
const ROWS: i64 = 33_000;
const MOST_VALUES: usize = 32_766;

/// The title is readable only in the orders not titled "secret".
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
}

#[async_trait]
impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::CUSTOMER)
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }

    async fn column_access(&self, _: &Context) -> Result<ColumnAccess<orders::Entity>, RepoError> {
        Ok(ColumnAccess::all().read_where(
            orders::Column::Title,
            Condition::all().add(orders::Column::Title.ne("secret")),
        ))
    }
}

/// Orders whose join rows store the target order's customer id.
struct OrdersByCustomer;

impl OrdersByCustomer {
    const PEERS: ManyToManyOf<Self, Links, Self, i64, i64> = ManyToManyOf::new(
        "peers",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    )
    .target_binding_key::<i64>(orders::Column::CustomerId);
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

/// A new pair gets the position 0.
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
        if mode == WriteMode::Add && matches!(am.seq, NotSet) {
            am.seq = Set(0);
        }
        Ok(())
    }
}

fn shop(db: &DatabaseConnection) -> Context {
    let mut r = registry();
    r.add(Orders);
    r.add(Customers::new()).conventions();
    r.add(Items::new()).conventions();
    r.add(Tags::new()).conventions();
    r.add(Links);
    r.verify();
    system_context(db, r)
}

async fn insert_all<A: ActiveModelTrait>(db: &DatabaseConnection, row: impl Fn(i64) -> A) {
    let ids: Vec<i64> = (1..=ROWS).collect();
    for ids in ids.chunks(3_000) {
        <A::Entity as EntityTrait>::insert_many(ids.iter().map(|&id| row(id)))
            .exec_without_returning(db)
            .await
            .unwrap();
    }
}

/// Orders 1 to `ROWS`, each of the customer with the same id. The last order is titled "secret".
async fn insert_orders(db: &DatabaseConnection) {
    insert_all(db, |id| customers::ActiveModel {
        id: Set(id),
        name: Set(format!("c{id}")),
        email: Set(None),
        account_no: Set(None),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
    })
    .await;
    insert_all(db, |id| orders::ActiveModel {
        id: Set(id),
        customer_id: Set(id),
        title: Set(if id == ROWS { "secret" } else { "open" }.to_string()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
    })
    .await;
}

/// Tags 1 to `ROWS`, all linked to the order 1.
async fn insert_linked_tags(db: &DatabaseConnection) {
    insert_all(db, |id| master_tags::ActiveModel {
        id: Set(id),
        code: Set(format!("t{id}")),
        name: Set(format!("t{id}")),
        is_active: Set(true),
    })
    .await;
    insert_all(db, |id| link(1, id)).await;
}

fn link(order_id: i64, tag_id: i64) -> setting_order_tags::ActiveModel {
    setting_order_tags::ActiveModel {
        id: NotSet,
        order_id: Set(order_id),
        tag_id: Set(tag_id),
        seq: Set(0),
        note: Set(None),
    }
}

async fn insert_item(db: &DatabaseConnection, order_id: i64, name: &str) {
    order_items::ActiveModel {
        order_id: Set(order_id),
        name: Set(name.to_string()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
}

/// Records the most values any statement binds from now on.
fn most_values(db: &mut DatabaseConnection) -> Arc<AtomicUsize> {
    let most = Arc::new(AtomicUsize::new(0));
    let seen = most.clone();
    db.set_metric_callback(move |info| {
        let values = info.statement.values.as_ref().map_or(0, |v| v.0.len());
        seen.fetch_max(values, Ordering::SeqCst);
    });
    most
}

fn assert_split(most: &AtomicUsize) {
    let most = most.load(Ordering::SeqCst);
    assert!(most <= MOST_VALUES, "a statement binds {most} values");
}

fn all_invalid(result: Result<(), RepoError>) -> bool {
    let Err(RepoError::IndexedValidation { errors, .. }) = result else {
        return false;
    };
    let is_invalid = |(i, e): (usize, &IndexedFieldError)| {
        e.index == i && e.field.is_none() && e.error.code == "invalid_ref"
    };
    errors.len() == ROWS as usize && errors.iter().enumerate().all(is_invalid)
}

#[tokio::test]
async fn associations_counts_and_json_of_many_rows_are_read_in_parts() {
    let mut db = db().await;
    insert_orders(&db).await;
    for (order, name) in [(1, "a"), (1, "b"), (ROWS, "c")] {
        insert_item(&db, order, name).await;
    }
    let most = most_values(&mut db);
    let ctx = shop(&db);
    let repo = ctx.repo::<Orders>();

    let rows = repo
        .find()
        .order_by_asc(orders::Column::Id)
        .contain(Orders::CUSTOMER)
        .contain(Orders::ITEMS)
        .with_count(Orders::ITEMS)
        .all()
        .await
        .unwrap();

    assert_eq!(rows.len(), ROWS as usize);
    for (id, items) in [(1, &["a", "b"][..]), (2, &[]), (ROWS, &["c"])] {
        let row = &rows[id as usize - 1];
        let customer = row.related(Orders::CUSTOMER).unwrap().unwrap();
        assert_eq!(customer.model().name, format!("c{id}"));
        let names: Vec<&str> = row
            .related(Orders::ITEMS)
            .unwrap()
            .iter()
            .map(|item| item.model().name.as_str())
            .collect();
        assert_eq!(names, items, "{id}");
        assert_eq!(row.count(Orders::ITEMS).unwrap(), items.len() as u64);
    }
    drop(rows);

    let plain = repo
        .find()
        .order_by_asc(orders::Column::Id)
        .contain_default();
    let json = repo.to_json(&plain.all().await.unwrap()).await.unwrap();
    assert_eq!(json.len(), ROWS as usize);
    for (id, readable) in [(1, true), (ROWS - 1, true), (ROWS, false)] {
        let title = json[id as usize - 1].get("title");
        assert_eq!(title.is_some_and(|t| t == "open"), readable, "{id}");
    }
    assert_split(&most);
}

#[tokio::test]
async fn many_links_of_one_row_are_read_and_checked_in_parts() {
    let mut db = db().await;
    insert_orders(&db).await;
    insert_linked_tags(&db).await;
    let most = most_values(&mut db);
    let ctx = shop(&db);
    let repo = ctx.repo::<Orders>();
    let tags = repo.belongs_to_many(Orders::TAGS, 1);
    let linked: Vec<i64> = (1..=ROWS).collect();
    let missing: Vec<i64> = (ROWS + 1..=2 * ROWS).collect();
    let pairs = async || {
        let count = setting_order_tags::Entity::find().count(&*db).await;
        count.unwrap() as i64
    };

    let first = repo.find().filter(orders::Column::Id.eq(1));
    let rows = first.contain(Orders::TAGS).all().await.unwrap();
    let read: Vec<i64> = rows[0]
        .related(Orders::TAGS)
        .unwrap()
        .iter()
        .map(|tag| tag.model().id)
        .collect();
    assert_eq!(read, linked);

    tags.sync(linked.clone()).await.unwrap();
    assert_eq!(pairs().await, ROWS);

    assert!(all_invalid(tags.attach(missing.clone()).await));
    let mut r = registry();
    r.add(OrdersByCustomer);
    r.add(Links);
    r.verify();
    let by_customer = system_context(&db, r);
    let peers = by_customer
        .repo::<OrdersByCustomer>()
        .belongs_to_many(OrdersByCustomer::PEERS, 1);
    assert!(all_invalid(peers.attach(missing.clone()).await));
    assert_eq!(pairs().await, ROWS);

    let mut detached = missing;
    detached.push(ROWS);
    tags.detach(detached).await.unwrap();
    assert_eq!(pairs().await, ROWS - 1);
    assert_split(&most);
}

/// The customers named like the code of a tag.
struct CodedTags;

impl CodedTags {
    const NAMED: HasManyOf<Self, Customers, String> =
        HasManyOf::<Self, Customers>::new("named", customers::Column::Name)
            .binding_key::<String>(master_tags::Column::Code);
}

impl Dome for CodedTags {
    type Entity = master_tags::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, master_tags::Entity>) -> DomeConfig<'_, master_tags::Entity> {
        e.conventions().association(Self::NAMED)
    }
}

/// A collation may find keys equal that differ in Rust, as "a" and "A" on MySQL here, so that two
/// of the statements return the same child.
#[tokio::test]
async fn a_child_is_read_once_when_keys_of_different_parts_match_it() {
    let db = db().await;
    let mut r = registry();
    r.add(CodedTags);
    r.add(Customers::new()).conventions();
    r.verify();
    let ctx = system_context(&db, r);
    let child = insert_customer(&db, "a", true).await;
    let mut codes = vec!["a".to_string()];
    codes.extend((1..30_000).map(|n| n.to_string()));
    codes.push("A".to_string());
    let tags: Vec<master_tags::Model> = (1..)
        .zip(codes)
        .map(|(id, code)| master_tags::Model {
            id,
            name: code.clone(),
            code,
            is_active: true,
        })
        .collect();

    let named = ctx
        .repo::<CodedTags>()
        .load(&tags, CodedTags::NAMED)
        .await
        .unwrap();

    let ids: Vec<i64> = named["a"].iter().map(|customer| customer.id).collect();
    assert_eq!(ids, [child.id]);
    assert!(named["A"].is_empty());
}

//! Reading rows page by page in primary key order: `chunk_by_id` and `Chunks::next_page`.

use crate::common::Conventions;
use cakedome::Context;
use cakedome::association::HasManyOf;
use cakedome::policy::{Action, EntityPolicy, TablePolicy};
use cakedome::registry::{Registry, RepoConfig};
use cakedome::repo::{DefaultRepo, FindOptions, FindQuery, GuardedRepo, Loaded, Repo, RepoError};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, QueryFilter, Set,
};

use crate::common::registry;
use crate::entities::{countries, documents, order_items, orders};
use crate::support::{context, db, identity, insert_customer, past};

const ALL: &[&str] = &[
    "entity.orders.*",
    "entity.order_items.*",
    "entity.documents.*",
    "entity.countries.*",
];

type Documents = DefaultRepo<documents::Entity>;
type Countries = DefaultRepo<countries::Entity>;

struct ItemsRepo;

impl Repo for ItemsRepo {
    type Entity = order_items::Entity;
}

impl TablePolicy for ItemsRepo {}
impl EntityPolicy for ItemsRepo {}

fn not_done() -> Condition {
    Condition::all().add(order_items::Column::Name.ne("done"))
}

/// Orders titled "hidden" are hidden by the scope. `before_find` drops those titled "skip" and
/// orders by title descending, which a chunked read must ignore.
struct OrdersRepo;

impl OrdersRepo {
    const ITEMS: HasManyOf<Self, ItemsRepo> = HasManyOf::new("items", order_items::Column::OrderId);
    const PENDING: HasManyOf<Self, ItemsRepo> =
        HasManyOf::new("pending", order_items::Column::OrderId).filter(not_done);
}

#[async_trait]
impl Repo for OrdersRepo {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::ITEMS)
            .association(Self::PENDING)
    }

    async fn before_find(
        &self,
        _ctx: &Context,
        query: &mut FindQuery<orders::Entity>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        query.filter(orders::Column::Title.ne("skip"));
        query.order_by_desc(orders::Column::Title);
        Ok(())
    }
}

#[async_trait]
impl TablePolicy for OrdersRepo {
    async fn scope(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all().add(orders::Column::Title.ne("hidden")))
    }
}

impl EntityPolicy for OrdersRepo {}

fn setup(db: &DatabaseConnection) -> Context {
    let mut r: Registry = registry();
    r.add(ItemsRepo).conventions();
    r.add(OrdersRepo);
    r.add(Documents::new()).conventions();
    r.add(Countries::new()).conventions();
    r.verify();
    context(db, identity(ALL), r)
}

/// Inserts orders with the given titles, each with the given item names, and returns their ids.
async fn insert_orders(db: &DatabaseConnection, orders: &[(&str, &[&str])]) -> Vec<i64> {
    let c = insert_customer(db, "c", true).await;
    let mut ids = Vec::new();
    for (title, items) in orders {
        let o = orders::ActiveModel {
            customer_id: Set(c.id),
            title: Set(title.to_string()),
            is_active: Set(true),
            created: Set(past()),
            modified: Set(past()),
            ..Default::default()
        }
        .insert(db)
        .await
        .unwrap();
        for name in *items {
            order_items::ActiveModel {
                order_id: Set(o.id),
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
        ids.push(o.id);
    }
    ids
}

/// Reads every page; returns the page sizes and the rows in read order. Checks that the reader
/// keeps returning `None` at the end.
async fn read_all<R: GuardedRepo>(
    mut chunks: cakedome::repo::Chunks<'_, R>,
) -> (Vec<usize>, Vec<Loaded<<R::Entity as EntityTrait>::Model>>) {
    let mut sizes = Vec::new();
    let mut rows = Vec::new();
    while let Some(page) = chunks.next_page().await.unwrap() {
        sizes.push(page.len());
        rows.extend(page);
    }
    assert!(chunks.next_page().await.unwrap().is_none());
    (sizes, rows)
}

#[tokio::test]
async fn pages_follow_the_primary_key_for_each_key_type() {
    let db = db().await;
    let ctx = setup(&db);
    let titles: Vec<String> = (0..7).map(|i| format!("o{i}")).collect();
    let with_items: Vec<(&str, &[&str])> = titles
        .iter()
        .map(|t| (t.as_str(), &["a", "b"][..]))
        .collect();
    insert_orders(&db, &with_items).await;
    for i in 0..7 {
        documents::ActiveModel {
            id: Set(uuid::Uuid::new_v4()),
            title: Set(format!("d{i}")),
            ..Default::default()
        }
        .insert(&*db)
        .await
        .unwrap();
    }
    for code in [7, 4, 6, 3, 1, 2, 5] {
        countries::ActiveModel {
            id: Set(code),
            name: Set(format!("c{code}")),
            ..Default::default()
        }
        .insert(&*db)
        .await
        .unwrap();
    }

    let (sizes, orders) = read_all(
        ctx.repo::<OrdersRepo>()
            .find()
            .contain(OrdersRepo::ITEMS)
            .chunk_by_id(3)
            .unwrap(),
    )
    .await;
    let order_ids: Vec<i64> = orders.iter().map(|o| o.id).collect();
    let all_orders: Vec<i64> = orders::Entity::find()
        .all(&*db)
        .await
        .unwrap()
        .into_iter()
        .map(|o| o.id)
        .collect();
    let mut sorted_orders = all_orders.clone();
    sorted_orders.sort();
    assert_eq!(sizes, [3, 3, 1]);
    assert_eq!(order_ids, sorted_orders);
    assert!(
        orders
            .iter()
            .all(|o| o.related(OrdersRepo::ITEMS).unwrap().len() == 2)
    );

    let (sizes, docs) = read_all(ctx.repo::<Documents>().find().chunk_by_id(3).unwrap()).await;
    let expected: Vec<uuid::Uuid> = ctx
        .repo::<Documents>()
        .find()
        .order_by_asc(documents::Column::Id)
        .all()
        .await
        .unwrap()
        .into_iter()
        .map(|d| d.id)
        .collect();
    assert_eq!(sizes, [3, 3, 1]);
    assert_eq!(docs.iter().map(|d| d.id).collect::<Vec<_>>(), expected);

    let (sizes, countries) = read_all(ctx.repo::<Countries>().find().chunk_by_id(3).unwrap()).await;
    assert_eq!(sizes, [3, 3, 1]);
    assert_eq!(
        countries.iter().map(|c| c.id).collect::<Vec<_>>(),
        [1, 2, 3, 4, 5, 6, 7]
    );
}

#[tokio::test]
async fn the_scope_and_before_find_conditions_stay_and_its_order_is_dropped() {
    let db = db().await;
    let ctx = setup(&db);
    let ids = insert_orders(
        &db,
        &[
            ("b", &[]),
            ("skip", &[]),
            ("a", &[]),
            ("hidden", &[]),
            ("c", &[]),
        ],
    )
    .await;

    let (sizes, rows) = read_all(ctx.repo::<OrdersRepo>().find().chunk_by_id(2).unwrap()).await;

    assert_eq!(sizes, [2, 1]);
    assert_eq!(
        rows.iter().map(|o| o.id).collect::<Vec<_>>(),
        [ids[0], ids[2], ids[4]]
    );
}

#[tokio::test]
async fn has_and_aggregates_apply_on_every_page() {
    let db = db().await;
    let ctx = setup(&db);
    insert_orders(
        &db,
        &[
            ("p1", &["a", "done"]),
            ("d1", &["done"]),
            ("p2", &["a", "b"]),
            ("n1", &[]),
            ("p3", &["a"]),
        ],
    )
    .await;

    let (sizes, rows) = read_all(
        ctx.repo::<OrdersRepo>()
            .find()
            .has(OrdersRepo::PENDING)
            .with_count(OrdersRepo::ITEMS)
            .chunk_by_id(2)
            .unwrap(),
    )
    .await;

    assert_eq!(sizes, [2, 1]);
    let got: Vec<(String, u64)> = rows
        .iter()
        .map(|o| (o.title.clone(), o.count(OrdersRepo::ITEMS).unwrap()))
        .collect();
    assert_eq!(
        got,
        [
            ("p1".to_string(), 2),
            ("p2".to_string(), 2),
            ("p3".to_string(), 1)
        ]
    );
}

#[tokio::test]
async fn page_boundaries_neither_skip_nor_repeat_rows() {
    for (n, expected) in [(0, vec![]), (3, vec![3]), (4, vec![3, 1])] {
        let db = db().await;
        let ctx = setup(&db);
        let titles: Vec<String> = (0..n).map(|i| format!("o{i}")).collect();
        let rows: Vec<(&str, &[&str])> = titles.iter().map(|t| (t.as_str(), &[][..])).collect();
        let ids = insert_orders(&db, &rows).await;

        let (sizes, read) = read_all(ctx.repo::<OrdersRepo>().find().chunk_by_id(3).unwrap()).await;

        assert_eq!(sizes, expected, "{n} rows");
        assert_eq!(read.iter().map(|o| o.id).collect::<Vec<_>>(), ids);
    }
}

#[tokio::test]
async fn deleting_rows_already_read_does_not_shift_the_next_page() {
    let db = db().await;
    let ctx = setup(&db);
    let titles: Vec<String> = (0..7).map(|i| format!("o{i}")).collect();
    let rows: Vec<(&str, &[&str])> = titles.iter().map(|t| (t.as_str(), &[][..])).collect();
    let ids = insert_orders(&db, &rows).await;
    let mut chunks = ctx.repo::<OrdersRepo>().find().chunk_by_id(3).unwrap();

    let first: Vec<i64> = chunks
        .next_page()
        .await
        .unwrap()
        .unwrap()
        .iter()
        .map(|o| o.id)
        .collect();
    orders::Entity::delete_many()
        .filter(orders::Column::Id.is_in(first.clone()))
        .exec(&*db)
        .await
        .unwrap();
    let (sizes, rest) = read_all(chunks).await;

    assert_eq!(first, ids[..3]);
    assert_eq!(sizes, [3, 1]);
    assert_eq!(rest.iter().map(|o| o.id).collect::<Vec<_>>(), ids[3..]);
}

#[tokio::test]
async fn a_page_size_of_zero_or_a_caller_order_limit_or_offset_is_an_error() {
    let db = db().await;
    let ctx = setup(&db);
    let repo = || ctx.repo::<OrdersRepo>();

    let zero = repo().find().chunk_by_id(0);
    let ordered = repo()
        .find()
        .order_by_asc(orders::Column::Title)
        .chunk_by_id(2);
    let limited = repo().find().limit(5).chunk_by_id(2);
    let offset = repo().find().offset(1).chunk_by_id(2);
    let contained_limit = repo()
        .find()
        .limit(1)
        .contain(OrdersRepo::ITEMS)
        .chunk_by_id(2);
    let contained = repo().find().contain(OrdersRepo::ITEMS).chunk_by_id(2);

    assert!(matches!(zero, Err(RepoError::Db(_))));
    assert!(matches!(ordered, Err(RepoError::Db(_))));
    assert!(matches!(limited, Err(RepoError::Db(_))));
    assert!(matches!(offset, Err(RepoError::Db(_))));
    assert!(matches!(contained_limit, Err(RepoError::Db(_))));
    assert!(contained.is_ok());
}

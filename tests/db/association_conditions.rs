//! The `filter` and `finder` of an association definition: they decide which rows are related for
//! reads (`contain`, `load`, `load_where`, `matching_condition`) and for the belongsTo reference
//! check. A hasMany, hasOne or many-to-many declaration with either one only reads.

use crate::common::Conventions;
use std::collections::HashMap;

use cakedome::Context;
use cakedome::association::{
    Association, BelongsToOf, FinderFuture, HasManyOf, HasOneOf, LoadQuery, ManyToManyOf, SortOrder,
};
use cakedome::dome::{DefaultDome, Dome, DomeConfig};
use cakedome::key::Key;
use cakedome::patch::{PatchError, Patching};
use cakedome::registry::Registry;
use cakedome::repo::{Loaded, RepoError};
use sea_orm::ActiveValue::Set;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder,
};
use serde_json::{Value, json};

use crate::common::registry;
use crate::entities::{customers, master_tags, order_items, orders, setting_order_tags};
use crate::support::{context, db, identity, insert_customer, insert_tag, past, system_context};

type Customers = DefaultDome<customers::Entity>;
type Items = DefaultDome<order_items::Entity>;
type Tags = DefaultDome<master_tags::Entity>;
type Links = DefaultDome<setting_order_tags::Entity>;

const ALL: &[&str] = &[
    "entity.customers.*",
    "entity.orders.*",
    "entity.order_items.*",
    "entity.setting_order_tags.*",
    "entity.master_tags.*",
];

fn big_items() -> Condition {
    Condition::all().add(order_items::Column::Name.ne("one"))
}

fn active_tags() -> Condition {
    Condition::all().add(master_tags::Column::IsActive.eq(true))
}

fn not_blocked() -> Condition {
    Condition::all().add(order_items::Column::Name.ne("blocked"))
}

/// Every item but "one" for a viewer without `finder.all_items`, all items for one with it; biggest
/// seq first. The conditions use `name` because a replace renumbers `seq`.
fn finder_items(ctx: &Context, q: LoadQuery<Items>) -> FinderFuture<'_, Items> {
    Box::pin(async move {
        let q = if ctx.identity().can("finder.all_items") {
            q
        } else {
            q.filter(order_items::Column::Name.ne("one"))
        };
        Ok(q.order_by_desc(order_items::Column::Seq))
    })
}

fn huge_items(_ctx: &Context, q: LoadQuery<Items>) -> FinderFuture<'_, Items> {
    Box::pin(async move { Ok(q.filter(order_items::Column::Name.eq("ten"))) })
}

fn small_items(_ctx: &Context, q: LoadQuery<Items>) -> FinderFuture<'_, Items> {
    Box::pin(async move { Ok(q.filter(order_items::Column::Name.ne("big"))) })
}

/// Tags whose code does not end with "b", by code descending.
fn not_b_tags(_ctx: &Context, q: LoadQuery<Tags>) -> FinderFuture<'_, Tags> {
    Box::pin(async move {
        Ok(q.filter(master_tags::Column::Code.not_like("%b"))
            .order_by_desc(master_tags::Column::Code))
    })
}

/// Customers whose name does not end with "ng".
fn usable_customers(_ctx: &Context, q: LoadQuery<Customers>) -> FinderFuture<'_, Customers> {
    Box::pin(async move { Ok(q.filter(customers::Column::Name.not_like("%ng"))) })
}

fn broken(_ctx: &Context, _q: LoadQuery<Items>) -> FinderFuture<'_, Items> {
    Box::pin(async move { Err(RepoError::Forbidden) })
}

struct OrdersDome;

impl OrdersDome {
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    const USABLE_CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("usable_customer", orders::Column::CustomerId).finder(usable_customers);
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, Links, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
    // Every item but "one", biggest seq first.
    const BIG_ITEMS: HasManyOf<Self, Items> =
        HasManyOf::new("big_items", order_items::Column::OrderId)
            .filter(big_items)
            .sort(&[(order_items::Column::Seq, SortOrder::Desc)]);
    // Active tags, by code descending.
    const ACTIVE_TAGS: ManyToManyOf<Self, Links, Tags> = ManyToManyOf::new(
        "active_tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    )
    .filter(active_tags)
    .sort(&[(master_tags::Column::Code, SortOrder::Desc)]);
    const FINDER_ITEMS: HasManyOf<Self, Items> =
        HasManyOf::new("finder_items", order_items::Column::OrderId).finder(finder_items);
    const HUGE_ITEM: HasOneOf<Self, Items> =
        HasOneOf::new("huge_item", order_items::Column::OrderId).finder(huge_items);
    const BROKEN_ITEMS: HasManyOf<Self, Items> =
        HasManyOf::new("broken_items", order_items::Column::OrderId).finder(broken);
    const NOT_B_TAGS: ManyToManyOf<Self, Links, Tags> = ManyToManyOf::new(
        "not_b_tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    )
    .finder(not_b_tags);
    // Both a filter and a finder: not named "blocked" and not named "big".
    const BOTH_ITEMS: HasManyOf<Self, Items> =
        HasManyOf::new("both_items", order_items::Column::OrderId)
            .filter(not_blocked)
            .finder(small_items);
    // Only sorted, so it can be written like `ITEMS`.
    const SORTED_ITEMS: HasManyOf<Self, Items> =
        HasManyOf::new("sorted_items", order_items::Column::OrderId)
            .sort(&[(order_items::Column::Seq, SortOrder::Desc)]);
}

impl Dome for OrdersDome {
    type Entity = orders::Entity;

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::CUSTOMER)
            .association(Self::USABLE_CUSTOMER)
            .association(Self::ITEMS)
            .association(Self::TAGS)
            .association(Self::BIG_ITEMS)
            .association(Self::ACTIVE_TAGS)
            .association(Self::FINDER_ITEMS)
            .association(Self::HUGE_ITEM)
            .association(Self::BROKEN_ITEMS)
            .association(Self::NOT_B_TAGS)
            .association(Self::BOTH_ITEMS)
            .association(Self::SORTED_ITEMS)
    }
}

fn build_registry() -> Registry {
    let mut r = registry();
    r.add(Tags::new()).conventions();
    r.add(Links::new()).conventions();
    r.add(Items::new()).conventions();
    r.add(Customers::new()).conventions();
    r.add(OrdersDome);
    r.verify();
    r
}

fn ctx_with(db: &DatabaseConnection, patterns: &[&str]) -> Context {
    context(db, identity(patterns), build_registry())
}

fn ctx(db: &DatabaseConnection) -> Context {
    ctx_with(db, ALL)
}

fn ctx_all_items(db: &DatabaseConnection) -> Context {
    let mut patterns = ALL.to_vec();
    patterns.push("finder.all_items");
    ctx_with(db, &patterns)
}

async fn new_order(db: &DatabaseConnection, name: &str) -> orders::Model {
    let c = insert_customer(db, &format!("{name}の顧客"), true).await;
    orders::ActiveModel {
        customer_id: Set(c.id),
        title: Set(name.to_string()),
        is_active: Set(true),
        created: Set(past()),
        modified: Set(past()),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap()
}

async fn item(db: &DatabaseConnection, order_id: i64, name: &str, seq: i32) -> order_items::Model {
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
    .unwrap()
}

async fn link(db: &DatabaseConnection, order_id: i64, tag_id: i64, seq: i32) {
    setting_order_tags::ActiveModel {
        order_id: Set(order_id),
        tag_id: Set(tag_id),
        seq: Set(seq),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
}

/// Items named one / ten / five with seq 1 / 10 / 5.
async fn order_with_items(db: &DatabaseConnection, name: &str) -> orders::Model {
    let o = new_order(db, name).await;
    item(db, o.id, "one", 1).await;
    item(db, o.id, "ten", 10).await;
    item(db, o.id, "five", 5).await;
    o
}

/// Tags a (active), b (inactive) and c (active), linked in that order.
async fn order_with_tags(db: &DatabaseConnection, name: &str) -> orders::Model {
    let o = new_order(db, name).await;
    let a = insert_tag(db, "a", true).await;
    let b = insert_tag(db, "b", false).await;
    let c = insert_tag(db, "c", true).await;
    link(db, o.id, a.id, 1).await;
    link(db, o.id, b.id, 2).await;
    link(db, o.id, c.id, 3).await;
    o
}

fn item_names(items: &[order_items::Model]) -> Vec<&str> {
    items.iter().map(|i| i.name.as_str()).collect()
}

fn loaded_item_names(items: &[Loaded<order_items::Model>]) -> Vec<&str> {
    items.iter().map(|i| i.name.as_str()).collect()
}

fn loaded_tag_codes(tags: &[Loaded<master_tags::Model>]) -> Vec<&str> {
    tags.iter().map(|t| t.code.as_str()).collect()
}

/// Items as (name, active) by id, deleted ones included. A replace renumbers `seq`, so it is left out.
async fn raw_items(db: &DatabaseConnection, order_id: i64) -> Vec<(String, bool)> {
    order_items::Entity::find()
        .filter(order_items::Column::OrderId.eq(order_id))
        .order_by_asc(order_items::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|i| (i.name, i.is_active))
        .collect()
}

fn row(name: &str, active: bool) -> (String, bool) {
    (name.to_string(), active)
}

async fn item_id(db: &DatabaseConnection, order_id: i64, name: &str) -> i64 {
    order_items::Entity::find()
        .filter(order_items::Column::OrderId.eq(order_id))
        .filter(order_items::Column::Name.eq(name))
        .one(db)
        .await
        .unwrap()
        .unwrap()
        .id
}

/// Codes of the linked tags by tag id.
async fn linked_codes(db: &DatabaseConnection, order_id: i64) -> Vec<String> {
    let links = setting_order_tags::Entity::find()
        .filter(setting_order_tags::Column::OrderId.eq(order_id))
        .order_by_asc(setting_order_tags::Column::TagId)
        .all(db)
        .await
        .unwrap();
    let mut codes = Vec::new();
    for l in links {
        let tag = master_tags::Entity::find_by_id(l.tag_id)
            .one(db)
            .await
            .unwrap()
            .unwrap();
        codes.push(tag.code);
    }
    codes
}

fn edit(data: Value) -> Value {
    json!({"data": data})
}

async fn run<D: Dome>(
    ctx: &Context,
    id: Option<Key<D>>,
    body: &Value,
) -> Result<<D::Entity as EntityTrait>::Model, PatchError> {
    let repo = ctx.repo::<D>();
    let patch = repo.patch(id, body).await?;
    repo.save_patch(patch).await
}

fn invalid<T>(res: Result<T, PatchError>) -> Vec<(String, &'static str)> {
    match res {
        Err(PatchError::Invalid(errors)) => {
            let mut out: Vec<(String, &'static str)> = errors
                .0
                .iter()
                .flat_map(|(k, v)| v.iter().map(move |e| (k.clone(), e.code)))
                .collect();
            out.sort();
            out
        }
        other => panic!("expected Invalid: {:?}", other.err()),
    }
}

fn pairs(list: &[(&str, &'static str)]) -> Vec<(String, &'static str)> {
    list.iter().map(|(k, c)| (k.to_string(), *c)).collect()
}

async fn order_ids(ctx: &Context, condition: Condition) -> Vec<i64> {
    ctx.repo::<OrdersDome>()
        .find()
        .filter(condition)
        .order_by_asc(orders::Column::Id)
        .all()
        .await
        .unwrap()
        .into_iter()
        .map(|o| o.id)
        .collect()
}

// ---- filter: reads ----

#[tokio::test]
async fn contain_applies_the_has_many_filter_and_sort() {
    let db = db().await;
    let o = order_with_items(&db, "注文").await;
    let ctx = ctx(&db);

    let rows = ctx
        .repo::<OrdersDome>()
        .find()
        .filter(orders::Column::Id.eq(o.id))
        .contain(OrdersDome::BIG_ITEMS)
        .all()
        .await
        .unwrap();

    assert_eq!(
        loaded_item_names(rows[0].related(OrdersDome::BIG_ITEMS).unwrap()),
        ["ten", "five"]
    );
}

#[tokio::test]
async fn load_applies_the_has_many_filter_and_sort() {
    let db = db().await;
    let o = order_with_items(&db, "注文").await;
    let ctx = ctx(&db);

    let items: HashMap<i64, Vec<order_items::Model>> = ctx
        .repo::<OrdersDome>()
        .load(std::slice::from_ref(&o), OrdersDome::BIG_ITEMS)
        .await
        .unwrap();

    assert_eq!(item_names(&items[&o.id]), ["ten", "five"]);
}

#[tokio::test]
async fn load_where_adds_to_the_has_many_filter_and_sorts_first() {
    let db = db().await;
    let o = order_with_items(&db, "注文").await;
    let ctx = ctx(&db);
    let repo = ctx.repo::<OrdersDome>();

    let narrowed = repo
        .load_where(std::slice::from_ref(&o), OrdersDome::BIG_ITEMS, |q| {
            q.filter(order_items::Column::Seq.lte(7))
        })
        .await
        .unwrap();
    let reordered = repo
        .load_where(std::slice::from_ref(&o), OrdersDome::BIG_ITEMS, |q| {
            q.order_by_asc(order_items::Column::Seq)
        })
        .await
        .unwrap();

    assert_eq!(item_names(&narrowed[&o.id]), ["five"]);
    assert_eq!(item_names(&reordered[&o.id]), ["five", "ten"]);
}

#[tokio::test]
async fn contain_applies_the_many_to_many_filter_and_sort() {
    let db = db().await;
    let o = order_with_tags(&db, "注文").await;
    let ctx = ctx(&db);

    let rows = ctx
        .repo::<OrdersDome>()
        .find()
        .filter(orders::Column::Id.eq(o.id))
        .contain(OrdersDome::ACTIVE_TAGS)
        .all()
        .await
        .unwrap();

    // Not the join table's seq order (a, c).
    assert_eq!(
        loaded_tag_codes(rows[0].related(OrdersDome::ACTIVE_TAGS).unwrap()),
        ["c", "a"]
    );
}

#[tokio::test]
async fn load_applies_the_many_to_many_filter_and_sort() {
    let db = db().await;
    let o = order_with_tags(&db, "注文").await;
    let ctx = ctx(&db);

    let tags = ctx
        .repo::<OrdersDome>()
        .load(std::slice::from_ref(&o), OrdersDome::ACTIVE_TAGS)
        .await
        .unwrap();

    let codes: Vec<&str> = tags[&o.id].iter().map(|t| t.code.as_str()).collect();
    assert_eq!(codes, ["c", "a"]);
}

#[tokio::test]
async fn associations_without_a_filter_are_unchanged() {
    let db = db().await;
    let o = order_with_tags(&db, "注文").await;
    item(&db, o.id, "one", 1).await;
    item(&db, o.id, "ten", 10).await;
    item(&db, o.id, "five", 5).await;
    let ctx = ctx(&db);

    let rows = ctx
        .repo::<OrdersDome>()
        .find()
        .filter(orders::Column::Id.eq(o.id))
        .contain(OrdersDome::TAGS)
        .contain(OrdersDome::ITEMS)
        .all()
        .await
        .unwrap();

    // Inactive tags are read too, in the join table's seq order.
    assert_eq!(
        loaded_tag_codes(rows[0].related(OrdersDome::TAGS).unwrap()),
        ["a", "b", "c"]
    );
    assert_eq!(
        loaded_item_names(rows[0].related(OrdersDome::ITEMS).unwrap()),
        ["one", "five", "ten"]
    );
}

// ---- writes ----

fn is_read_only<T: std::fmt::Debug>(res: &Result<T, RepoError>) -> bool {
    matches!(res, Err(RepoError::Db(e)) if e.to_string().contains("cannot be written"))
}

#[tokio::test]
async fn a_declaration_with_a_filter_or_a_finder_cannot_be_written() {
    let db = db().await;
    let o = order_with_items(&db, "注文").await;
    let t = order_with_tags(&db, "タグの注文").await;
    let ten = item_id(&db, o.id, "ten").await;
    let d = insert_tag(&db, "d", true).await;
    let ctx = ctx(&db);
    let repo = ctx.repo::<OrdersDome>();
    let system = system_context(&db, build_registry());
    let new_item = || order_items::ActiveModel {
        name: Set("new".to_string()),
        ..Default::default()
    };

    let refused = [
        repo.has_many(OrdersDome::BIG_ITEMS, o.id)
            .delete_all()
            .await,
        system
            .repo::<OrdersDome>()
            .has_many(OrdersDome::BIG_ITEMS, o.id)
            .delete_all()
            .await,
        repo.has_many(OrdersDome::BIG_ITEMS, o.id)
            .insert(new_item())
            .await
            .map(|_| ()),
        repo.has_many(OrdersDome::FINDER_ITEMS, o.id)
            .delete(ten)
            .await,
        repo.has_many(OrdersDome::BOTH_ITEMS, o.id)
            .delete(ten)
            .await,
        repo.has_one(OrdersDome::HUGE_ITEM, o.id).delete().await,
        repo.belongs_to_many(OrdersDome::ACTIVE_TAGS, t.id)
            .sync(vec![])
            .await,
        repo.belongs_to_many(OrdersDome::NOT_B_TAGS, t.id)
            .attach(vec![d.id])
            .await,
    ];

    for res in &refused {
        assert!(is_read_only(res), "{refused:?}");
    }
    assert_eq!(
        raw_items(&db, o.id).await,
        [row("one", true), row("ten", true), row("five", true)]
    );
    assert_eq!(linked_codes(&db, t.id).await, ["a", "b", "c"]);

    repo.has_many(OrdersDome::SORTED_ITEMS, o.id)
        .delete(ten)
        .await
        .unwrap();
    assert_eq!(
        raw_items(&db, o.id).await,
        [row("one", true), row("ten", false), row("five", true)]
    );
}

// ---- finder: reads ----

#[tokio::test]
async fn contain_and_load_apply_the_finder_with_the_context() {
    let db = db().await;
    let o = order_with_items(&db, "注文").await;
    let ctx = ctx(&db);

    let rows = ctx
        .repo::<OrdersDome>()
        .find()
        .filter(orders::Column::Id.eq(o.id))
        .contain(OrdersDome::FINDER_ITEMS)
        .all()
        .await
        .unwrap();
    assert_eq!(
        loaded_item_names(rows[0].related(OrdersDome::FINDER_ITEMS).unwrap()),
        ["ten", "five"]
    );
    let items = ctx
        .repo::<OrdersDome>()
        .load(std::slice::from_ref(&o), OrdersDome::FINDER_ITEMS)
        .await
        .unwrap();
    assert_eq!(item_names(&items[&o.id]), ["ten", "five"]);

    // The condition depends on who looks.
    let ctx = ctx_all_items(&db);
    let rows = ctx
        .repo::<OrdersDome>()
        .find()
        .filter(orders::Column::Id.eq(o.id))
        .contain(OrdersDome::FINDER_ITEMS)
        .all()
        .await
        .unwrap();
    assert_eq!(
        loaded_item_names(rows[0].related(OrdersDome::FINDER_ITEMS).unwrap()),
        ["ten", "five", "one"]
    );
}

#[tokio::test]
async fn load_where_sorts_before_the_finder_and_ands_the_condition() {
    let db = db().await;
    let o = order_with_items(&db, "注文").await;
    let ctx = ctx(&db);
    let repo = ctx.repo::<OrdersDome>();

    let reordered = repo
        .load_where(std::slice::from_ref(&o), OrdersDome::FINDER_ITEMS, |q| {
            q.order_by_asc(order_items::Column::Seq)
        })
        .await
        .unwrap();
    let narrowed = repo
        .load_where(std::slice::from_ref(&o), OrdersDome::FINDER_ITEMS, |q| {
            q.filter(order_items::Column::Seq.lte(7))
        })
        .await
        .unwrap();

    assert_eq!(item_names(&reordered[&o.id]), ["five", "ten"]);
    assert_eq!(item_names(&narrowed[&o.id]), ["five"]);
}

#[tokio::test]
async fn the_finder_applies_to_the_system_with_its_identity() {
    let db = db().await;
    let o = order_with_items(&db, "注文").await;
    let system = system_context(&db, build_registry());

    let items = system
        .repo::<OrdersDome>()
        .load(std::slice::from_ref(&o), OrdersDome::FINDER_ITEMS)
        .await
        .unwrap();

    // The system passes `finder.all_items`, and the finder still orders by seq descending.
    assert_eq!(item_names(&items[&o.id]), ["ten", "five", "one"]);
}

#[tokio::test]
async fn has_one_and_many_to_many_apply_the_finder() {
    let db = db().await;
    let o = order_with_items(&db, "注文").await;
    let small = new_order(&db, "小さい注文").await;
    item(&db, small.id, "小", 3).await;
    let tagged = order_with_tags(&db, "タグの注文").await;
    let ctx = ctx(&db);

    let rows = ctx
        .repo::<OrdersDome>()
        .find()
        .filter(orders::Column::Id.is_in([o.id, small.id]))
        .order_by_asc(orders::Column::Id)
        .contain(OrdersDome::HUGE_ITEM)
        .all()
        .await
        .unwrap();
    assert_eq!(
        rows[0]
            .related(OrdersDome::HUGE_ITEM)
            .unwrap()
            .unwrap()
            .name,
        "ten"
    );
    assert!(rows[1].related(OrdersDome::HUGE_ITEM).unwrap().is_none());

    let rows = ctx
        .repo::<OrdersDome>()
        .find()
        .filter(orders::Column::Id.eq(tagged.id))
        .contain(OrdersDome::NOT_B_TAGS)
        .all()
        .await
        .unwrap();
    assert_eq!(
        loaded_tag_codes(rows[0].related(OrdersDome::NOT_B_TAGS).unwrap()),
        ["c", "a"],
        "the tag coded b is outside, and the order is the finder's"
    );
}

#[tokio::test]
async fn belongs_to_contain_applies_the_finder() {
    let db = db().await;
    let ng = insert_customer(&db, "ng", true).await;
    let o = new_order(&db, "注文").await;
    let mut am: orders::ActiveModel = o.clone().into();
    am.customer_id = Set(ng.id);
    am.update(&*db).await.unwrap();
    let ctx = ctx(&db);

    let rows = ctx
        .repo::<OrdersDome>()
        .find()
        .filter(orders::Column::Id.eq(o.id))
        .contain(OrdersDome::USABLE_CUSTOMER)
        .contain(OrdersDome::CUSTOMER)
        .all()
        .await
        .unwrap();

    assert!(
        rows[0]
            .related(OrdersDome::USABLE_CUSTOMER)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        rows[0].related(OrdersDome::CUSTOMER).unwrap().unwrap().name,
        "ng"
    );
}

#[tokio::test]
async fn path_conditions_apply_the_finder() {
    let db = db().await;
    let o = order_with_items(&db, "注文").await;
    let ctx = ctx(&db);
    let by_item = |name: &'static str| {
        let ctx = &ctx;
        async move {
            let condition = OrdersDome::FINDER_ITEMS
                .matching_condition(
                    ctx,
                    Condition::all().add(order_items::Column::Name.eq(name)),
                )
                .await
                .unwrap();
            order_ids(ctx, condition).await
        }
    };

    assert_eq!(by_item("ten").await, [o.id]);
    assert!(
        by_item("one").await.is_empty(),
        "\"one\" is outside the finder"
    );
}

#[tokio::test]
async fn a_failing_finder_fails_the_read() {
    let db = db().await;
    let o = order_with_items(&db, "注文").await;
    let ctx = ctx(&db);

    let res = ctx
        .repo::<OrdersDome>()
        .load(std::slice::from_ref(&o), OrdersDome::BROKEN_ITEMS)
        .await;

    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
}

#[tokio::test]
async fn belongs_to_reference_check_applies_the_finder() {
    let db = db().await;
    let o = new_order(&db, "注文").await;
    let ng = insert_customer(&db, "ng", true).await;
    let ok = insert_customer(&db, "ok", true).await;
    let ctx = ctx(&db);

    let res = run::<OrdersDome>(&ctx, Some(o.id), &edit(json!({"customer_id": ng.id}))).await;
    assert_eq!(invalid(res), pairs(&[("customer_id", "invalid_ref")]));

    // The plain belongsTo on the same column does not reject it, so the other one is the finder's.
    let res = run::<OrdersDome>(&ctx, Some(o.id), &edit(json!({"customer_id": ok.id}))).await;
    assert!(res.is_ok(), "{:?}", res.err());
}

// ---- filter and finder together ----

#[tokio::test]
async fn a_filter_and_a_finder_both_narrow_reads() {
    let db = db().await;
    let o = new_order(&db, "注文").await;
    item(&db, o.id, "a", 1).await;
    item(&db, o.id, "blocked", 2).await;
    item(&db, o.id, "big", 20).await;
    item(&db, o.id, "b", 3).await;
    let ctx = ctx(&db);

    let rows = ctx
        .repo::<OrdersDome>()
        .find()
        .filter(orders::Column::Id.eq(o.id))
        .contain(OrdersDome::BOTH_ITEMS)
        .all()
        .await
        .unwrap();

    assert_eq!(
        loaded_item_names(rows[0].related(OrdersDome::BOTH_ITEMS).unwrap()),
        ["a", "b"]
    );
}

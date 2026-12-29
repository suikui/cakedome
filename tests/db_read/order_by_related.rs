//! Ordering rows by a column of a belongsTo or hasOne target: `Find::order_by_related`, and
//! `Find::order_by_path` for a column given by name, also further away.

use cakedome::Context;
use cakedome::association::{BelongsToOf, FinderFuture, HasOneOf, LoadQuery};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::policy::Action;
use cakedome::registry::Registry;
use cakedome::repo::{FindOptions, FindQuery, Loaded, RepoError};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbBackend,
    Order, Set, Statement,
};

use crate::common::{PlainDome, User};
use crate::support::{Log, TestDb, context, create_table, db, is_usage_error, record_sql, user};

mod companies {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "companies")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        /// Not unique.
        pub group_no: i64,
        #[serde(rename = "headCount")]
        pub size: i32,
        pub seq: i32,
        pub is_active: bool,
        pub owner_id: Option<i64>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod people {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "people")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        pub company_id: Option<i64>,
        pub group_no: Option<i64>,
        pub boss_id: Option<i64>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod desks {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "desks")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub person_id: i64,
        pub number: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

type Desks = PlainDome<desks::Entity>;

/// Leaves out "Hidden" in `row_access` and "Skipped" in `before_find`.
struct Companies;

impl Companies {
    const OWNER: BelongsToOf<Self, People> = BelongsToOf::new("owner", companies::Column::OwnerId);
}

#[async_trait]
impl Dome for Companies {
    type Entity = companies::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, companies::Entity>) -> DomeConfig<'_, companies::Entity> {
        e.soft_deleted_when_false(companies::Column::IsActive)
            .order_column(companies::Column::Seq)
            .association(Self::OWNER)
    }

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all().add(companies::Column::Name.ne("Hidden")))
    }

    async fn before_find(
        &self,
        _ctx: &Context,
        query: &mut FindQuery<companies::Entity>,
        _options: &FindOptions,
        primary: bool,
    ) -> Result<(), RepoError> {
        assert!(!primary);
        query.filter(companies::Column::Name.ne("Skipped"));
        Ok(())
    }
}

fn by_name(_ctx: &Context, query: LoadQuery<Companies>) -> FinderFuture<'_, Companies> {
    Box::pin(async move { Ok(query.order_by_asc(companies::Column::Name)) })
}

fn large(_ctx: &Context, query: LoadQuery<Companies>) -> FinderFuture<'_, Companies> {
    Box::pin(async move { Ok(query.filter(companies::Column::Size.gte(100))) })
}

struct People;

impl People {
    const COMPANY: BelongsToOf<Self, Companies> =
        BelongsToOf::new("company", people::Column::CompanyId);
    const LARGE: BelongsToOf<Self, Companies> =
        BelongsToOf::new("large", people::Column::CompanyId).finder(large);
    const GROUP: BelongsToOf<Self, Companies, i64> =
        BelongsToOf::new("group", people::Column::GroupNo)
            .binding_key::<i64>(companies::Column::GroupNo);
    const FIRST_NAMED: BelongsToOf<Self, Companies, i64> =
        BelongsToOf::new("first_named", people::Column::GroupNo)
            .binding_key::<i64>(companies::Column::GroupNo)
            .finder(by_name);
    const BOSS: BelongsToOf<Self, Self> = BelongsToOf::new("boss", people::Column::BossId);
    const DESK: HasOneOf<Self, Desks> = HasOneOf::new("desk", desks::Column::PersonId);
    const HIGH_DESK: HasOneOf<Self, Desks> =
        HasOneOf::new("high_desk", desks::Column::PersonId).filter(high);
}

fn high() -> Condition {
    Condition::all().add(desks::Column::Number.gte(10))
}

impl Dome for People {
    type Entity = people::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, people::Entity>) -> DomeConfig<'_, people::Entity> {
        e.association(Self::COMPANY)
            .association(Self::LARGE)
            .association(Self::GROUP)
            .association(Self::FIRST_NAMED)
            .association(Self::BOSS)
            .association(Self::DESK)
            .association(Self::HIGH_DESK)
    }
}

async fn setup_as(user: User) -> (TestDb, Context) {
    let db = db().await;
    create_table(&db, companies::Entity).await;
    create_table(&db, people::Entity).await;
    create_table(&db, desks::Entity).await;
    let ctx = context(&db, user, registry());
    (db, ctx)
}

fn registry() -> Registry {
    let mut r = Registry::new();
    r.add(Companies);
    r.add(People);
    r.add(Desks::new());
    r.verify();
    r
}

async fn setup() -> (TestDb, Context) {
    setup_as(user(&["entity.*"])).await
}

fn company(name: &str) -> companies::ActiveModel {
    companies::ActiveModel {
        name: Set(name.to_string()),
        group_no: Set(0),
        size: Set(1),
        seq: Set(0),
        is_active: Set(true),
        ..Default::default()
    }
}

async fn insert_company(db: &DatabaseConnection, am: companies::ActiveModel) -> i64 {
    am.insert(db).await.unwrap().id
}

fn person(name: &str) -> people::ActiveModel {
    people::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    }
}

async fn insert_person(db: &DatabaseConnection, name: &str, company_id: Option<i64>) -> i64 {
    let am = people::ActiveModel {
        company_id: Set(company_id),
        ..person(name)
    };
    am.insert(db).await.unwrap().id
}

fn names(rows: &[Loaded<people::Model>]) -> Vec<&str> {
    rows.iter().map(|row| row.name.as_str()).collect()
}

/// The names in ascending order, with those of NULL where the database puts them.
fn ascending<'a>(db: &DatabaseConnection, nulls: &[&'a str], others: &[&'a str]) -> Vec<&'a str> {
    match db.get_database_backend() {
        DbBackend::Postgres => [others, nulls].concat(),
        _ => [nulls, others].concat(),
    }
}

#[tokio::test]
async fn rows_follow_a_column_of_the_target_in_both_directions_and_in_pages() {
    let (db, ctx) = setup().await;
    let zoo = insert_company(&db, company("Zoo")).await;
    let ant = insert_company(&db, company("Ant")).await;
    let mid = insert_company(&db, company("Mid")).await;
    for (name, company) in [("a", zoo), ("b", ant), ("c", mid), ("d", ant)] {
        insert_person(&db, name, Some(company)).await;
    }
    let by_company = |order| {
        ctx.repo::<People>()
            .find()
            .order_by_related(People::COMPANY, companies::Column::Name, order)
            .order_by_desc(people::Column::Id)
    };

    let rows = by_company(Order::Asc).all().await.unwrap();
    assert_eq!(names(&rows), ["d", "b", "c", "a"]);
    let rows = by_company(Order::Desc).all().await.unwrap();
    assert_eq!(names(&rows), ["a", "c", "d", "b"]);
    let page = by_company(Order::Asc).limit(2).offset(1).all().await;
    assert_eq!(names(&page.unwrap()), ["b", "c"]);
    let first = by_company(Order::Desc).first().await.unwrap().unwrap();
    assert_eq!(first.name, "a");
}

#[tokio::test]
async fn the_orders_apply_in_the_order_they_are_added() {
    let (db, ctx) = setup().await;
    let sized = |name, size| companies::ActiveModel {
        size: Set(size),
        ..company(name)
    };
    let small_b = insert_company(&db, sized("B", 1)).await;
    let small_a = insert_company(&db, sized("A", 1)).await;
    let big = insert_company(&db, sized("C", 9)).await;
    for (name, company) in [("x", small_b), ("y", small_a), ("x", small_a), ("w", big)] {
        insert_person(&db, name, Some(company)).await;
    }
    let find = || ctx.repo::<People>().find();

    let rows = find()
        .order_by_related(People::COMPANY, companies::Column::Size, Order::Desc)
        .order_by_related(People::COMPANY, companies::Column::Name, Order::Asc)
        .order_by_asc(people::Column::Name)
        .all()
        .await
        .unwrap();
    assert_eq!(names(&rows), ["w", "x", "y", "x"]);
    assert_eq!(rows[3].company_id, Some(small_b));

    let rows = find()
        .order_by_asc(people::Column::Name)
        .order_by_related(People::COMPANY, companies::Column::Name, Order::Asc)
        .all()
        .await
        .unwrap();
    assert_eq!(names(&rows), ["w", "x", "x", "y"]);
    assert_eq!(rows[1].company_id, Some(small_a));
}

#[tokio::test]
async fn a_row_whose_target_cannot_be_read_stays_and_counts_as_null() {
    let (db, ctx) = setup().await;
    let deleted = companies::ActiveModel {
        is_active: Set(false),
        ..company("Deleted")
    };
    let targets = [
        ("shown b", Some(insert_company(&db, company("B")).await)),
        ("none", None),
        ("hidden", Some(insert_company(&db, company("Hidden")).await)),
        (
            "skipped",
            Some(insert_company(&db, company("Skipped")).await),
        ),
        ("deleted", Some(insert_company(&db, deleted).await)),
        ("missing", Some(999)),
        ("shown a", Some(insert_company(&db, company("A")).await)),
    ];
    for (name, company) in targets {
        insert_person(&db, name, company).await;
    }

    let rows = ctx
        .repo::<People>()
        .find()
        .order_by_related(People::COMPANY, companies::Column::Name, Order::Asc)
        .order_by_asc(people::Column::Id)
        .all()
        .await
        .unwrap();

    let nulls = ["none", "hidden", "skipped", "deleted", "missing"];
    assert_eq!(
        names(&rows),
        ascending(&db, &nulls, &["shown a", "shown b"])
    );
}

#[tokio::test]
async fn the_finder_of_the_association_applies() {
    let (db, ctx) = setup().await;
    // Without the finder, "in b" is between the others, wherever the database puts NULL.
    for (name, size) in [("a", 1), ("b", 100), ("c", 1)] {
        let sized = companies::ActiveModel {
            size: Set(size),
            ..company(name)
        };
        let company = insert_company(&db, sized).await;
        insert_person(&db, &format!("in {name}"), Some(company)).await;
    }

    let rows = ctx
        .repo::<People>()
        .find()
        .order_by_related(People::LARGE, companies::Column::Name, Order::Asc)
        .order_by_asc(people::Column::Id)
        .all()
        .await
        .unwrap();
    assert_eq!(names(&rows), ascending(&db, &["in a", "in c"], &["in b"]));
}

#[tokio::test]
async fn rows_follow_a_target_in_the_same_table() {
    let (db, ctx) = setup().await;
    let zoe = insert_person(&db, "zoe", None).await;
    let amy = insert_person(&db, "amy", None).await;
    for (name, boss) in [("1 of zoe", zoe), ("2 of amy", amy)] {
        let am = people::ActiveModel {
            boss_id: Set(Some(boss)),
            ..person(name)
        };
        am.insert(&*db).await.unwrap();
    }

    let rows = ctx
        .repo::<People>()
        .find()
        .filter(people::Column::BossId.is_not_null())
        .order_by_related(People::BOSS, people::Column::Name, Order::Asc)
        .all()
        .await
        .unwrap();
    assert_eq!(names(&rows), ["2 of amy", "1 of zoe"]);
}

#[tokio::test]
async fn a_has_one_orders_its_parents() {
    let (db, ctx) = setup().await;
    let mut ids = Vec::new();
    for name in ["a", "b", "c"] {
        ids.push(insert_person(&db, name, None).await);
    }
    for (person_id, number) in [(ids[0], 3), (ids[1], 1)] {
        let desk = desks::ActiveModel {
            person_id: Set(person_id),
            number: Set(number),
            ..Default::default()
        };
        desk.insert(&*db).await.unwrap();
    }

    let rows = ctx
        .repo::<People>()
        .find()
        .order_by_related(People::DESK, desks::Column::Number, Order::Asc)
        .all()
        .await
        .unwrap();
    assert_eq!(names(&rows), ascending(&db, &["c"], &["b", "a"]));
}

#[tokio::test]
async fn of_several_targets_the_one_that_contain_gives_counts() {
    let (db, ctx) = setup().await;
    for (name, group_no, seq) in [("A", 1, 2), ("Z", 1, 1), ("M", 2, 1), ("B", 2, 2)] {
        let am = companies::ActiveModel {
            group_no: Set(group_no),
            seq: Set(seq),
            ..company(name)
        };
        insert_company(&db, am).await;
    }
    for (name, group_no) in [("one", 1), ("two", 2)] {
        let am = people::ActiveModel {
            group_no: Set(Some(group_no)),
            ..person(name)
        };
        am.insert(&*db).await.unwrap();
    }

    // The default order of a company is by `seq`; the finder puts the name first.
    for (group, expected) in [
        (People::GROUP, [("two", "M"), ("one", "Z")]),
        (People::FIRST_NAMED, [("one", "A"), ("two", "B")]),
    ] {
        let rows = ctx
            .repo::<People>()
            .find()
            .contain(group)
            .order_by_related(group, companies::Column::Name, Order::Asc)
            .all()
            .await
            .unwrap();

        let read: Vec<(&str, &str)> = rows
            .iter()
            .map(|row| {
                let company = row.related(group).unwrap().unwrap();
                (row.name.as_str(), company.name.as_str())
            })
            .collect();
        assert_eq!(read, expected, "{}", group.name());
    }
}

#[tokio::test]
async fn of_several_rows_of_a_has_one_the_one_that_contain_gives_counts() {
    let (db, ctx) = setup().await;
    let a = insert_person(&db, "a", None).await;
    let b = insert_person(&db, "b", None).await;
    for (person_id, number) in [(a, 2), (b, 1), (b, 3)] {
        let desk = desks::ActiveModel {
            person_id: Set(person_id),
            number: Set(number),
            ..Default::default()
        };
        desk.insert(&*db).await.unwrap();
    }

    let rows = ctx
        .repo::<People>()
        .find()
        .contain(People::DESK)
        .order_by_related(People::DESK, desks::Column::Number, Order::Desc)
        .all()
        .await
        .unwrap();

    let read: Vec<(&str, i32)> = rows
        .iter()
        .map(|row| {
            let desk = row.related(People::DESK).unwrap().unwrap();
            (row.name.as_str(), desk.number)
        })
        .collect();
    assert_eq!(read, [("a", 2), ("b", 1)]);
}

#[tokio::test]
async fn an_association_the_user_cannot_use_is_forbidden_before_any_row_is_read() {
    let (_db, ctx) = setup_as(user(&["entity.people.*"])).await;
    let find = || {
        ctx.repo::<People>().find().order_by_related(
            People::COMPANY,
            companies::Column::Name,
            Order::Asc,
        )
    };
    let results = [
        find().all().await.map(drop),
        find().count().await.map(drop),
        find().subquery(people::Column::Id).await.map(drop),
        find().contain(People::BOSS).all().await.map(drop),
    ];
    for result in results {
        assert!(matches!(result, Err(RepoError::Forbidden)), "{result:?}");
    }
}

#[tokio::test]
async fn an_association_that_is_not_registered_is_a_usage_error() {
    const OTHER: BelongsToOf<People, Companies> =
        BelongsToOf::new("other", people::Column::CompanyId);
    let (_db, ctx) = setup_as(user(&[])).await;
    let find = ctx.repo::<People>().find();
    let result = find
        .order_by_related(OTHER, companies::Column::Name, Order::Asc)
        .all()
        .await;
    assert!(is_usage_error(&result), "{result:?}");
}

#[tokio::test]
async fn counts_locks_and_pages_by_key_treat_it_like_any_order() {
    let (db, ctx) = setup().await;
    let b = insert_company(&db, company("B")).await;
    let a = insert_company(&db, company("A")).await;
    insert_person(&db, "in b", Some(b)).await;
    insert_person(&db, "in a", Some(a)).await;
    let repo = ctx.repo::<People>();
    let ordered = || {
        repo.find()
            .order_by_related(People::COMPANY, companies::Column::Name, Order::Asc)
    };
    assert_eq!(ordered().count().await.unwrap(), 2);
    let ids = ordered().subquery(people::Column::Id).await.unwrap();
    let matched = repo.find().filter(people::Column::Id.in_subquery(ids));
    assert_eq!(matched.count().await.unwrap(), 2);
    assert!(is_usage_error(&ordered().chunk_by_id(10).map(drop)));

    let tx = ctx.begin().await.unwrap();
    let rows = tx
        .repo::<People>()
        .find()
        .order_by_related(People::COMPANY, companies::Column::Name, Order::Asc)
        .lock_exclusive()
        .all()
        .await
        .unwrap();
    assert_eq!(names(&rows), ["in a", "in b"]);
    tx.commit().await.unwrap();
}

// ---- order_by_path ----

async fn insert_staff(db: &DatabaseConnection, name: &str, boss: i64) -> i64 {
    let am = people::ActiveModel {
        boss_id: Set(Some(boss)),
        ..person(name)
    };
    am.insert(db).await.unwrap().id
}

async fn insert_desk(db: &DatabaseConnection, person_id: i64, number: i32) {
    let desk = desks::ActiveModel {
        person_id: Set(person_id),
        number: Set(number),
        ..Default::default()
    };
    desk.insert(db).await.unwrap();
}

#[tokio::test]
async fn a_path_of_one_name_or_two_is_the_order_of_a_column_or_of_a_target() {
    let (mut db, _) = setup().await;
    let zoo = insert_company(&db, company("Zoo")).await;
    let ant = insert_company(&db, company("Ant")).await;
    for (name, company) in [("a", zoo), ("b", ant), ("c", zoo)] {
        insert_person(&db, name, Some(company)).await;
    }
    let sql = record_sql(&mut db);
    let ctx = context(&db, user(&["entity.*"]), registry());
    let find = || ctx.repo::<People>().find();

    for order in [Order::Asc, Order::Desc] {
        sql.take();
        let typed = find()
            .order_by_related(People::COMPANY, companies::Column::Name, order.clone())
            .order_by(people::Column::Name, order.clone())
            .all()
            .await
            .unwrap();
        let statements = sql.take();
        let named = find()
            .order_by_path("company.name", order.clone())
            .order_by_path("name", order.clone())
            .all()
            .await
            .unwrap();
        assert_eq!(names(&named), names(&typed));
        assert_eq!(sql.take(), statements);
        let expected = match order {
            Order::Desc => ["c", "a", "b"],
            _ => ["b", "a", "c"],
        };
        assert_eq!(names(&named), expected);
    }
}

/// The name of a column is that in the JSON of the row, as in the schema.
#[tokio::test]
async fn a_column_goes_by_its_name_in_the_json() {
    let (db, ctx) = setup().await;
    for (name, size) in [("a", 9), ("b", 1)] {
        let sized = companies::ActiveModel {
            size: Set(size),
            ..company(name)
        };
        let company = insert_company(&db, sized).await;
        insert_person(&db, name, Some(company)).await;
    }
    let find = || ctx.repo::<People>().find();

    let rows = find().order_by_path("company.headCount", Order::Asc);
    assert_eq!(names(&rows.all().await.unwrap()), ["b", "a"]);
    let rows = find().order_by_path("company.size", Order::Asc).all().await;
    assert!(
        matches!(&rows, Err(RepoError::UnknownPath(path)) if path == "company.size"),
        "{rows:?}"
    );
}

/// `boss` is in the same table, twice in the longest path.
#[tokio::test]
async fn rows_follow_a_target_further_away() {
    let (db, ctx) = setup().await;
    let mut staff = Vec::new();
    for (top, company_name, number) in [("t1", "Mid", 3), ("t2", "Zoo", 1), ("t3", "Ant", 2)] {
        let company = insert_company(&db, company(company_name)).await;
        let top = insert_person(&db, top, Some(company)).await;
        insert_desk(&db, top, number).await;
        let boss = insert_staff(&db, &format!("b {company_name}"), top).await;
        insert_desk(&db, boss, 10 - number).await;
        staff.push(insert_staff(&db, &format!("s {company_name}"), boss).await);
    }
    let ordered = async |path: &str, order: Order| {
        let find = ctx.repo::<People>().find();
        let rows = find
            .filter(people::Column::Id.is_in(staff.clone()))
            .order_by_path(path, order)
            .all()
            .await
            .unwrap();
        names(&rows).join(" < ")
    };

    let by_name = "s Ant < s Mid < s Zoo";
    assert_eq!(ordered("boss.name", Order::Asc).await, by_name);
    assert_eq!(ordered("boss.boss.company.name", Order::Asc).await, by_name);
    assert_eq!(
        ordered("boss.boss.company.name", Order::Desc).await,
        "s Zoo < s Mid < s Ant"
    );
    assert_eq!(
        ordered("boss.boss.name", Order::Asc).await,
        "s Mid < s Zoo < s Ant"
    );
    assert_eq!(
        ordered("boss.boss.desk.number", Order::Asc).await,
        "s Zoo < s Ant < s Mid"
    );
    assert_eq!(
        ordered("boss.desk.number", Order::Asc).await,
        "s Mid < s Ant < s Zoo"
    );
}

/// The target beyond it can be read, and must not be told.
#[tokio::test]
async fn a_level_on_the_way_that_cannot_be_read_counts_as_null() {
    let (db, ctx) = setup().await;
    let inactive = companies::ActiveModel {
        is_active: Set(false),
        ..company("Deleted")
    };
    let mut staff = Vec::new();
    for (name, on_the_way, owner) in [
        ("shown b", company("B"), "b"),
        ("hidden", company("Hidden"), "a"),
        ("skipped", company("Skipped"), "c"),
        ("deleted", inactive, "a"),
        ("shown a", company("C"), "a"),
    ] {
        let owned = companies::ActiveModel {
            owner_id: Set(Some(insert_person(&db, owner, None).await)),
            ..on_the_way
        };
        let company = insert_company(&db, owned).await;
        staff.push(insert_person(&db, name, Some(company)).await);
    }

    let rows = ctx
        .repo::<People>()
        .find()
        .filter(people::Column::Id.is_in(staff))
        .order_by_path("company.owner.name", Order::Asc)
        .order_by_asc(people::Column::Id)
        .all()
        .await
        .unwrap();

    let nulls = ["hidden", "skipped", "deleted"];
    assert_eq!(
        names(&rows),
        ascending(&db, &nulls, &["shown a", "shown b"])
    );
}

/// MySQL reads a derived table whole, for all the rows of its table, if it cannot merge it into the
/// query around it, as with a subquery among its columns.
#[tokio::test]
async fn mysql_reads_only_the_targets_of_the_rows() {
    let (mut db, _) = setup().await;
    if db.get_database_backend() != DbBackend::MySql {
        return;
    }
    let statements = Log::default();
    let seen = statements.clone();
    db.set_metric_callback(move |info| seen.push(info.statement.to_string()));
    let ctx = context(&db, user(&["entity.*"]), registry());
    let company = insert_company(&db, company("A")).await;
    let mut last = insert_person(&db, "top", Some(company)).await;
    for _ in 0..20 {
        last = insert_staff(&db, "staff", last).await;
    }

    for path in ["company.name", "boss.company.name", "boss.boss.desk.number"] {
        statements.take();
        let some = people::Column::Id.is_in([last, last - 1]);
        let find = ctx.repo::<People>().find().filter(some);
        find.order_by_path(path, Order::Asc).all().await.unwrap();
        let read = statements.take();
        assert_eq!(read.len(), 1, "{path}: {read:?}");
        let explain = format!("EXPLAIN FORMAT=TREE {}", read[0]);
        let plan = db.query_one_raw(Statement::from_string(DbBackend::MySql, explain));
        let plan: String = plan.await.unwrap().unwrap().try_get_by_index(0).unwrap();
        assert!(!plan.contains("Materialize"), "{path}: {plan}");
    }
}

#[tokio::test]
async fn a_row_with_a_level_that_cannot_be_read_stays_and_counts_as_null() {
    let (db, ctx) = setup().await;
    let deleted = companies::ActiveModel {
        is_active: Set(false),
        ..company("Deleted")
    };
    let mut staff = vec![
        insert_person(&db, "no boss", None).await,
        insert_staff(&db, "missing boss", 999_999).await,
    ];
    for (name, company) in [
        ("shown b", Some(insert_company(&db, company("B")).await)),
        ("no company", None),
        ("hidden", Some(insert_company(&db, company("Hidden")).await)),
        (
            "skipped",
            Some(insert_company(&db, company("Skipped")).await),
        ),
        ("deleted", Some(insert_company(&db, deleted).await)),
        ("shown a", Some(insert_company(&db, company("A")).await)),
    ] {
        let boss = insert_person(&db, "boss", company).await;
        staff.push(insert_staff(&db, name, boss).await);
    }

    let rows = ctx
        .repo::<People>()
        .find()
        .filter(people::Column::Id.is_in(staff))
        .order_by_path("boss.company.name", Order::Asc)
        .order_by_asc(people::Column::Id)
        .all()
        .await
        .unwrap();

    let nulls = [
        "no boss",
        "missing boss",
        "no company",
        "hidden",
        "skipped",
        "deleted",
    ];
    assert_eq!(
        names(&rows),
        ascending(&db, &nulls, &["shown a", "shown b"])
    );
}

/// On each level, the `filter`, `finder` and order of the declaration choose the target.
#[tokio::test]
async fn each_level_is_the_target_that_contain_gives() {
    let (db, ctx) = setup().await;
    let mut staff = Vec::new();
    for (name, group_no, desks) in [("x", 1, [1, 30]), ("y", 2, [2, 20])] {
        let am = people::ActiveModel {
            group_no: Set(Some(group_no)),
            ..person("boss")
        };
        let boss = am.insert(&*db).await.unwrap().id;
        for number in desks {
            insert_desk(&db, boss, number).await;
        }
        staff.push(insert_staff(&db, name, boss).await);
    }
    // By `seq`, the group of x is "Z" and that of y is "M"; by name, "A" and "B".
    for (name, group_no, seq) in [("A", 1, 2), ("Z", 1, 1), ("M", 2, 1), ("B", 2, 2)] {
        let am = companies::ActiveModel {
            group_no: Set(group_no),
            seq: Set(seq),
            ..company(name)
        };
        insert_company(&db, am).await;
    }

    for (path, expected) in [
        ("boss.group.name", ["y", "x"]),
        ("boss.first_named.name", ["x", "y"]),
        ("boss.desk.number", ["x", "y"]),
        ("boss.high_desk.number", ["y", "x"]),
    ] {
        let rows = ctx
            .repo::<People>()
            .find()
            .filter(people::Column::Id.is_in(staff.clone()))
            .order_by_path(path, Order::Asc)
            .all()
            .await
            .unwrap();
        assert_eq!(names(&rows), expected, "{path}");
    }
}

/// Eleven levels are refused, however long the name is.
#[tokio::test]
async fn a_path_has_at_most_ten_associations_before_its_column() {
    let (db, ctx) = setup().await;
    let mut last = insert_person(&db, "p0", None).await;
    for i in 1..=11 {
        last = insert_staff(&db, &format!("p{i:02}"), last).await;
    }
    let by = |levels: usize| format!("{}name", "boss.".repeat(levels));
    let find = || ctx.repo::<People>().find();

    let first = find()
        .order_by_path(&by(10), Order::Desc)
        .filter(people::Column::Name.is_in(["p10", "p11"]))
        .first()
        .await
        .unwrap();
    assert_eq!(first.unwrap().name, "p11", "p01 is ten above it");

    for levels in [11, 100_000] {
        let rows = find().order_by_path(&by(levels), Order::Asc).all().await;
        assert!(matches!(rows, Err(RepoError::UnknownPath(_))), "{levels}");
    }
}

#[tokio::test]
async fn counts_locks_and_pages_by_key_treat_a_path_like_any_order() {
    let (db, ctx) = setup().await;
    for (name, company_name) in [("in b", "B"), ("in a", "A")] {
        let company = insert_company(&db, company(company_name)).await;
        insert_person(&db, name, Some(company)).await;
    }
    let tx = ctx.begin().await.unwrap();
    let repo = tx.repo::<People>();
    let ordered = || repo.find().order_by_path("company.name", Order::Asc);

    assert_eq!(ordered().count().await.unwrap(), 2);
    let ids = ordered().subquery(people::Column::Id).await.unwrap();
    let matched = repo.find().filter(people::Column::Id.in_subquery(ids));
    assert_eq!(matched.count().await.unwrap(), 2);
    assert!(is_usage_error(&ordered().chunk_by_id(10).map(drop)));
    let page = ordered().limit(1).offset(1).lock_exclusive().all().await;
    assert_eq!(names(&page.unwrap()), ["in b"]);
    tx.commit().await.unwrap();
}

/// A test on a table and a foreign key with the names that the subquery gives to its own target and
/// key.
macro_rules! table_with_a_taken_name {
    ($test:ident, $module:ident, $table:literal) => {
        mod $module {
            use sea_orm::entity::prelude::*;
            use serde::{Deserialize, Serialize};

            #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
            #[sea_orm(table_name = $table)]
            pub struct Model {
                #[sea_orm(primary_key)]
                pub id: i64,
                pub cakedome_key: i64,
                pub company_id: i64,
                pub cakedome_value: i64,
            }

            #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
            pub enum Relation {}

            impl ActiveModelBehavior for ActiveModel {}
        }

        #[tokio::test]
        async fn $test() {
            struct Rows;

            impl Rows {
                const BY_KEY: BelongsToOf<Self, Companies> =
                    BelongsToOf::new("by_key", $module::Column::CakedomeKey);
                const COMPANY: BelongsToOf<Self, Companies> =
                    BelongsToOf::new("company", $module::Column::CompanyId);
                // To itself.
                const SAME: BelongsToOf<Self, Self, i64> =
                    BelongsToOf::new("same", $module::Column::CakedomeValue)
                        .binding_key::<i64>($module::Column::CakedomeValue);
            }

            impl Dome for Rows {
                type Entity = $module::Entity;

                crate::common::can_by_user!();

                fn initialize(
                    e: DomeConfig<'_, $module::Entity>,
                ) -> DomeConfig<'_, $module::Entity> {
                    e.association(Self::BY_KEY)
                        .association(Self::COMPANY)
                        .association(Self::SAME)
                }
            }

            let db = db().await;
            create_table(&db, companies::Entity).await;
            create_table(&db, $module::Entity).await;
            let mut r = Registry::new();
            r.add(Companies);
            r.add(People);
            r.add(Desks::new());
            r.add(Rows);
            r.verify();
            let ctx = context(&db, user(&["entity.*"]), r);
            let mut expected = Vec::new();
            for name in ["Zoo", "Ant", "Mid"] {
                let company = insert_company(&db, company(name)).await;
                let am = $module::ActiveModel {
                    cakedome_key: Set(company),
                    company_id: Set(company),
                    cakedome_value: Set(-company),
                    ..Default::default()
                };
                expected.push((name, am.insert(&*db).await.unwrap().id));
            }
            expected.sort_unstable();
            let expected: Vec<i64> = expected.into_iter().map(|(_, id)| id).collect();

            for association in [Rows::BY_KEY, Rows::COMPANY] {
                let rows = ctx
                    .repo::<Rows>()
                    .find()
                    .order_by_related(association, companies::Column::Name, Order::Asc)
                    .all()
                    .await
                    .unwrap();
                let ids: Vec<i64> = rows.iter().map(|row| row.id).collect();
                assert_eq!(ids, expected, "{}", association.name());
            }
            for path in ["by_key.name", "same.company.name", "same.same.by_key.name"] {
                let find = ctx.repo::<Rows>().find();
                let rows = find.order_by_path(path, Order::Asc).all().await.unwrap();
                let ids: Vec<i64> = rows.iter().map(|row| row.id).collect();
                assert_eq!(ids, expected, "{path}");
            }
        }
    };
}

table_with_a_taken_name!(
    a_table_may_have_the_name_that_the_subquery_uses,
    taken_name,
    "cakedome_target"
);

// SQLite takes a table and an alias that differ in case for the same name.
table_with_a_taken_name!(
    a_table_may_have_the_name_that_the_subquery_uses_in_another_case,
    taken_name_in_capitals,
    "CAKEDOME_TARGET"
);

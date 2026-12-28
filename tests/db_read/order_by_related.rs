//! Ordering rows by a column of a belongsTo or hasOne target: `Find::order_by_related`.

use cakedome::Context;
use cakedome::association::{BelongsToOf, FinderFuture, HasOneOf, LoadQuery};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::policy::Action;
use cakedome::registry::Registry;
use cakedome::repo::{FindOptions, FindQuery, Loaded, RepoError};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, DbBackend, Order, Set,
};

use crate::common::{PlainDome, User};
use crate::support::{TestDb, context, create_table, db, is_usage_error, user};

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
        pub size: i32,
        pub seq: i32,
        pub is_active: bool,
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

#[async_trait]
impl Dome for Companies {
    type Entity = companies::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, companies::Entity>) -> DomeConfig<'_, companies::Entity> {
        e.soft_deleted_when_false(companies::Column::IsActive)
            .order_column(companies::Column::Seq)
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
    }
}

async fn setup_as(user: User) -> (TestDb, Context) {
    let db = db().await;
    create_table(&db, companies::Entity).await;
    create_table(&db, people::Entity).await;
    create_table(&db, desks::Entity).await;
    let mut r = Registry::new();
    r.add(Companies);
    r.add(People);
    r.add(Desks::new());
    r.verify();
    let ctx = context(&db, user, r);
    (db, ctx)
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
            }

            impl Dome for Rows {
                type Entity = $module::Entity;

                crate::common::can_by_user!();

                fn initialize(
                    e: DomeConfig<'_, $module::Entity>,
                ) -> DomeConfig<'_, $module::Entity> {
                    e.association(Self::BY_KEY).association(Self::COMPANY)
                }
            }

            let db = db().await;
            create_table(&db, companies::Entity).await;
            create_table(&db, $module::Entity).await;
            let mut r = Registry::new();
            r.add(Companies);
            r.add(Rows);
            r.verify();
            let ctx = context(&db, user(&["entity.*"]), r);
            let mut expected = Vec::new();
            for name in ["Zoo", "Ant", "Mid"] {
                let company = insert_company(&db, company(name)).await;
                let am = $module::ActiveModel {
                    cakedome_key: Set(company),
                    company_id: Set(company),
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

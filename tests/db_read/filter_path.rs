//! Filtering rows by columns and associations given by name: `Find::filter_path` with a `PathFilter`.

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig, VirtualField, VirtualFuture};
use cakedome::policy::{Action, ColumnAccess};
use cakedome::registry::Registry;
use cakedome::repo::{FindOptions, FindQuery, Loaded, PathFilter, RepoError};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveEnum, ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection,
    DbBackend, EntityTrait, ExprTrait, IdenStatic, Iterable, Schema, Set,
};

use crate::common::{PlainDome, User};
use crate::support::{Log, TestDb, context, create_table, db, is_usage_error, user};

mod contracts {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(
        Clone, Copy, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize,
    )]
    #[sea_orm(rs_type = "String", db_type = "Enum", enum_name = "contract_state")]
    #[serde(rename_all = "snake_case")]
    pub enum State {
        #[sea_orm(string_value = "draft")]
        Draft,
        #[sea_orm(string_value = "signed")]
        Signed,
    }

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "contracts")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub title: String,
        #[serde(rename = "totalPrice")]
        pub price: Option<i32>,
        pub state: State,
        pub owner_id: Option<i64>,
        pub parent_id: Option<i64>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// A client in a contract, as the party "a" or "b" of it.
mod parties {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "parties")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub contract_id: Option<i64>,
        pub client_id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub role: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod clients {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "clients")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        #[sea_orm(column_type = "String(StringLen::N(50))", nullable)]
        pub email: Option<String>,
        #[sea_orm(column_type = "String(StringLen::N(50))", nullable)]
        pub password: Option<String>,
        pub is_active: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod stages {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "stages")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub contract_id: Option<i64>,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        pub done: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

type Stages = PlainDome<stages::Entity>;

/// The names of the columns that `column_access` hides.
type Hidden = &'static [&'static str];

fn access<E: EntityTrait>(hidden: Hidden) -> ColumnAccess<E> {
    E::Column::iter()
        .filter(|column| hidden.contains(&column.as_str()))
        .fold(ColumnAccess::all(), |access, column| access.hide(column))
}

/// Leaves out "Hidden" in `row_access`, and logs its calls.
struct Contracts {
    hidden: Hidden,
    log: Log,
}

impl Contracts {
    const PARTIES: HasManyOf<Self, Parties> =
        HasManyOf::new("parties", parties::Column::ContractId);
    const STAGES: HasManyOf<Self, Stages> = HasManyOf::new("stages", stages::Column::ContractId);
    const OPEN_STAGES: HasManyOf<Self, Stages> =
        HasManyOf::new("open_stages", stages::Column::ContractId).filter(open);
    const CLIENTS: ManyToManyOf<Self, Parties, Clients> = ManyToManyOf::new(
        "clients",
        parties::Column::ContractId,
        parties::Column::ClientId,
    );
    const OWNER: BelongsToOf<Self, Clients> = BelongsToOf::new("owner", contracts::Column::OwnerId);
    const PARENT: BelongsToOf<Self, Self> = BelongsToOf::new("parent", contracts::Column::ParentId);
    const CAPTION: VirtualField<contracts::Entity, String> = VirtualField::new("caption");
}

fn open() -> Condition {
    Condition::all().add(stages::Column::Done.eq(false))
}

fn caption<'a>(_ctx: &'a Context, row: &'a contracts::Model) -> VirtualFuture<'a, String> {
    Box::pin(async move { Ok(row.title.clone()) })
}

#[async_trait]
impl Dome for Contracts {
    type Entity = contracts::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, contracts::Entity>) -> DomeConfig<'_, contracts::Entity> {
        e.association(Self::PARTIES)
            .association(Self::STAGES)
            .association(Self::OPEN_STAGES)
            .association(Self::CLIENTS)
            .association(Self::OWNER)
            .association(Self::PARENT)
            .virtual_field(Self::CAPTION, |f| f.value(caption))
    }

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        self.log.push("row_access");
        Ok(Condition::all().add(contracts::Column::Title.ne("Hidden")))
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<contracts::Entity>, RepoError> {
        Ok(access(self.hidden))
    }
}

struct Parties(Hidden);

impl Parties {
    const CLIENT: BelongsToOf<Self, Clients> =
        BelongsToOf::new("client", parties::Column::ClientId);
    const CONTRACT: BelongsToOf<Self, Contracts> =
        BelongsToOf::new("contract", parties::Column::ContractId);
}

#[async_trait]
impl Dome for Parties {
    type Entity = parties::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, parties::Entity>) -> DomeConfig<'_, parties::Entity> {
        e.association(Self::CLIENT).association(Self::CONTRACT)
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<parties::Entity>, RepoError> {
        Ok(access(self.0))
    }
}

/// Leaves out "Hidden" in `row_access` and "Skipped" in `before_find`. `password` is `hidden` for
/// everyone.
struct Clients(Hidden);

impl Clients {
    const PARTIES: HasManyOf<Self, Parties> = HasManyOf::new("parties", parties::Column::ClientId);
}

#[async_trait]
impl Dome for Clients {
    type Entity = clients::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, clients::Entity>) -> DomeConfig<'_, clients::Entity> {
        e.soft_deleted_when_false(clients::Column::IsActive)
            .hidden(clients::Column::Password)
            .association(Self::PARTIES)
    }

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all().add(clients::Column::Name.ne("Hidden")))
    }

    async fn before_find(
        &self,
        _ctx: &Context,
        query: &mut FindQuery<clients::Entity>,
        _options: &FindOptions,
        primary: bool,
    ) -> Result<(), RepoError> {
        assert!(!primary);
        query.filter(clients::Column::Name.ne("Skipped"));
        Ok(())
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<clients::Entity>, RepoError> {
        Ok(access(self.0))
    }
}

fn context_as(db: &DatabaseConnection, user: User, hidden: Hidden) -> (Context, Log) {
    let log = Log::default();
    let mut r = Registry::new();
    r.add(Contracts {
        hidden,
        log: log.clone(),
    });
    r.add(Parties(hidden));
    r.add(Clients(hidden));
    r.add(Stages::new());
    r.verify();
    (context(db, user, r), log)
}

async fn setup() -> (TestDb, Context) {
    let db = db().await;
    let schema = Schema::new(db.get_database_backend());
    if db.get_database_backend() == DbBackend::Postgres {
        for create in schema.create_enum_from_entity(contracts::Entity) {
            db.execute(&create).await.unwrap();
        }
    }
    create_table(&db, contracts::Entity).await;
    create_table(&db, parties::Entity).await;
    create_table(&db, clients::Entity).await;
    create_table(&db, stages::Entity).await;
    let (ctx, _) = context_as(&db, user(&["entity.*"]), &[]);
    (db, ctx)
}

fn contract(title: &str) -> contracts::ActiveModel {
    contracts::ActiveModel {
        title: Set(title.to_string()),
        state: Set(contracts::State::Draft),
        ..Default::default()
    }
}

async fn insert_contract(db: &DatabaseConnection, title: &str) -> i64 {
    contract(title).insert(db).await.unwrap().id
}

async fn insert_client(db: &DatabaseConnection, name: &str) -> i64 {
    let am = clients::ActiveModel {
        name: Set(name.to_string()),
        is_active: Set(name != "Deleted"),
        ..Default::default()
    };
    am.insert(db).await.unwrap().id
}

async fn insert_party(db: &DatabaseConnection, contract: Option<i64>, role: &str, client: i64) {
    let am = parties::ActiveModel {
        contract_id: Set(contract),
        client_id: Set(client),
        role: Set(role.to_string()),
        ..Default::default()
    };
    am.insert(db).await.unwrap();
}

async fn insert_stage(db: &DatabaseConnection, contract: Option<i64>, name: &str, done: bool) {
    let am = stages::ActiveModel {
        contract_id: Set(contract),
        name: Set(name.to_string()),
        done: Set(done),
        ..Default::default()
    };
    am.insert(db).await.unwrap();
}

/// The titles of the contracts that `filter` keeps, in the order they were inserted.
async fn kept(ctx: &Context, filter: PathFilter) -> Vec<String> {
    let find = ctx.repo::<Contracts>().find().filter_path(filter);
    let rows = find.order_by_asc(contracts::Column::Id).all().await;
    rows.unwrap().iter().map(title).collect()
}

fn title(row: &Loaded<contracts::Model>) -> String {
    row.title.clone()
}

fn all() -> PathFilter {
    PathFilter::all()
}

fn any() -> PathFilter {
    PathFilter::any()
}

// ---- which rows are kept ----

/// "Yamada is a" is a condition on one party. Of two conditions side by side, each can be met by a
/// party of its own.
#[tokio::test]
async fn the_conditions_in_one_has_are_met_by_one_row() {
    let (db, ctx) = setup().await;
    let (yamada, tanaka) = (
        insert_client(&db, "Yamada").await,
        insert_client(&db, "Tanaka").await,
    );
    for (title, a, b) in [
        ("yamada is a", yamada, tanaka),
        ("yamada is b", tanaka, yamada),
        ("no yamada", tanaka, tanaka),
    ] {
        let contract = insert_contract(&db, title).await;
        insert_party(&db, Some(contract), "a", a).await;
        insert_party(&db, Some(contract), "b", b).await;
    }

    let one = all().has(
        "parties",
        all()
            .column("role", |c| c.eq("a"))
            .column("client.name", |c| c.like("Yama%")),
    );
    assert_eq!(kept(&ctx, one).await, ["yamada is a"]);

    let two = all()
        .column("parties.role", |c| c.eq("a"))
        .column("parties.client.name", |c| c.like("Yama%"));
    assert_eq!(kept(&ctx, two).await, ["yamada is a", "yamada is b"]);
    let two = all()
        .has("parties", all().column("role", |c| c.eq("a")))
        .has("parties", all().column("client.name", |c| c.like("Yama%")));
    assert_eq!(kept(&ctx, two).await, ["yamada is a", "yamada is b"]);
}

#[tokio::test]
async fn any_keeps_the_rows_that_meet_one_of_its_conditions() {
    let (db, ctx) = setup().await;
    let yamada = insert_client(&db, "Yamada").await;
    let tanaka = insert_client(&db, "Tanaka").await;
    for (title, client, stage) in [
        ("yamada, done", yamada, Some(true)),
        ("yamada, no stage", yamada, None),
        ("tanaka, open", tanaka, Some(false)),
        ("tanaka, no stage", tanaka, None),
    ] {
        let contract = insert_contract(&db, title).await;
        insert_party(&db, Some(contract), "a", client).await;
        if let Some(done) = stage {
            insert_stage(&db, Some(contract), "s", done).await;
        }
    }
    let by_yamada = || all().column("parties.client.name", |c| c.eq("Yamada"));

    let filter = any().nest(by_yamada()).doesnt_have("stages", all());
    assert_eq!(
        kept(&ctx, filter).await,
        ["yamada, done", "yamada, no stage", "tanaka, no stage"]
    );
    let filter = by_yamada().doesnt_have("stages", all());
    assert_eq!(kept(&ctx, filter).await, ["yamada, no stage"]);
    // (Yamada or Tanaka) and (no stage or an open one).
    let filter = all()
        .has(
            "clients",
            any()
                .column("name", |c| c.eq("Yamada"))
                .column("name", |c| c.eq("Tanaka")),
        )
        .nest(
            any()
                .doesnt_have("stages", all())
                .column("stages.done", |c| c.eq(false)),
        );
    assert_eq!(
        kept(&ctx, filter).await,
        ["yamada, no stage", "tanaka, open", "tanaka, no stage"]
    );
}

#[tokio::test]
async fn a_column_goes_by_its_name_in_the_json() {
    let (db, ctx) = setup().await;
    for (title, price) in [("5", Some(5)), ("50", Some(50)), ("none", None)] {
        let am = contracts::ActiveModel {
            price: Set(price),
            ..contract(title)
        };
        am.insert(&*db).await.unwrap();
    }

    let filter = all().column("totalPrice", |c| c.clone().gte(5).and(c.lt(50)));
    assert_eq!(kept(&ctx, filter).await, ["5"]);
    let filter = all().column("totalPrice", |c| c.is_null());
    assert_eq!(kept(&ctx, filter).await, ["none"]);
    let read = ctx.repo::<Contracts>().find();
    let read = read.filter_path(all().column("price", |c| c.eq(5)));
    let read = read.all().await;
    assert!(is_unknown(&read, "price"), "{read:?}");
}

/// The value may be one that was read from the page.
#[tokio::test]
async fn the_function_may_own_its_values() {
    let (db, ctx) = setup().await;
    insert_contract(&db, "one").await;
    insert_contract(&db, "two").await;
    let sent = String::from("two");
    let titles = vec![String::from("one"), String::from("three")];
    let filter = any()
        .column("title", move |c| c.eq(sent.as_str()))
        .column("title", move |c| c.is_in(titles.clone()));
    assert_eq!(kept(&ctx, filter).await, ["one", "two"]);
}

#[tokio::test]
async fn a_column_of_an_enum_takes_its_values() {
    let (db, ctx) = setup().await;
    insert_contract(&db, "draft").await;
    let signed = contracts::ActiveModel {
        state: Set(contracts::State::Signed),
        ..contract("signed")
    };
    let signed = signed.insert(&*db).await.unwrap();
    insert_party(&db, Some(signed.id), "a", insert_client(&db, "A").await).await;

    let is_signed = || {
        all().column("state", |c| {
            c.eq(ActiveEnum::as_enum(&contracts::State::Signed))
        })
    };
    assert_eq!(kept(&ctx, is_signed()).await, ["signed"]);
    let filter = all().has("parties.contract", is_signed());
    assert_eq!(kept(&ctx, filter).await, ["signed"]);
}

/// No target, no value: not even NULL. `doesnt_have` finds the rows without one.
#[tokio::test]
async fn a_row_without_a_target_does_not_meet_a_condition_on_it() {
    let (db, ctx) = setup().await;
    let nameless = insert_client(&db, "no email").await;
    let am = contracts::ActiveModel {
        owner_id: Set(Some(nameless)),
        ..contract("owned")
    };
    am.insert(&*db).await.unwrap();
    insert_contract(&db, "without an owner").await;
    let no_email = || any().column("owner.email", |c| c.is_null());

    assert_eq!(kept(&ctx, no_email()).await, ["owned"]);
    let filter = no_email().doesnt_have("owner", all());
    assert_eq!(kept(&ctx, filter).await, ["owned", "without an owner"]);
}

/// The function gets a plain expression. A column of the Entity turns `eq(None)` into `IS NULL`.
#[tokio::test]
async fn nothing_equals_none_and_is_null_finds_it() {
    let (db, ctx) = setup().await;
    insert_contract(&db, "without a price").await;
    let none = None::<i32>;

    let typed = contracts::Column::Price.eq(none);
    let find = ctx.repo::<Contracts>().find().filter(typed);
    assert_eq!(find.count().await.unwrap(), 1);
    let is_null = all().column("totalPrice", |c| c.is_null());
    assert_eq!(kept(&ctx, is_null).await, ["without a price"]);
    let equal = all().column("totalPrice", move |c| c.eq(none));
    assert_eq!(kept(&ctx, equal).await, [] as [&str; 0]);
    let different = all().column("totalPrice", move |c| c.ne(none));
    assert_eq!(kept(&ctx, different).await, [] as [&str; 0]);
}

#[tokio::test]
async fn doesnt_have_keeps_rows_whatever_keys_are_null() {
    let (db, ctx) = setup().await;
    let client = insert_client(&db, "A").await;
    let with = insert_contract(&db, "with").await;
    insert_contract(&db, "without").await;
    insert_stage(&db, Some(with), "s", true).await;
    insert_party(&db, Some(with), "a", client).await;
    // Rows of no contract.
    insert_stage(&db, None, "s", true).await;
    insert_party(&db, None, "a", client).await;

    for path in ["stages", "parties", "parties.client", "clients"] {
        let filter = all().doesnt_have(path, all());
        assert_eq!(kept(&ctx, filter).await, ["without"], "{path}");
    }
    // Of a condition, it says that no row meets it.
    let filter = all().doesnt_have("stages", all().column("done", |c| c.eq(false)));
    assert_eq!(kept(&ctx, filter).await, ["with", "without"]);
    // No contract has a parent.
    let filter = all().doesnt_have("parent", all());
    assert_eq!(kept(&ctx, filter).await, ["with", "without"]);
}

#[tokio::test]
async fn has_and_doesnt_have_nest_in_each_other() {
    let (db, ctx) = setup().await;
    let (only_a, both) = (
        insert_client(&db, "only a").await,
        insert_client(&db, "a and b").await,
    );
    let first = insert_contract(&db, "of only a").await;
    insert_party(&db, Some(first), "a", only_a).await;
    let second = insert_contract(&db, "of both").await;
    insert_party(&db, Some(second), "a", both).await;
    insert_party(&db, Some(second), "b", both).await;
    insert_contract(&db, "of nobody").await;
    let is_b = || all().column("role", |c| c.eq("b"));

    let never_b = || all().doesnt_have("parties", is_b());
    let filter = all().has("clients", never_b());
    assert_eq!(kept(&ctx, filter).await, ["of only a"]);
    // The same, with the party on the way.
    let filter = all().has("parties", all().has("client", never_b()));
    assert_eq!(kept(&ctx, filter).await, ["of only a"]);
    let filter = all().doesnt_have("clients", never_b());
    assert_eq!(kept(&ctx, filter).await, ["of both", "of nobody"]);
    let filter = all().doesnt_have("parties.client", all().has("parties", is_b()));
    assert_eq!(kept(&ctx, filter).await, ["of only a", "of nobody"]);
}

/// A table that is on both sides.
#[tokio::test]
async fn a_path_may_lead_back_to_its_own_table() {
    let (db, ctx) = setup().await;
    let root = insert_contract(&db, "root").await;
    let mut parent = root;
    for title in ["child", "grandchild"] {
        let am = contracts::ActiveModel {
            parent_id: Set(Some(parent)),
            ..contract(title)
        };
        parent = am.insert(&*db).await.unwrap().id;
    }

    let is_root = || all().column("title", |c| c.eq("root"));
    let filter = all().has("parent", is_root());
    assert_eq!(kept(&ctx, filter).await, ["child"]);
    let filter = all().column("parent.parent.title", |c| c.eq("root"));
    assert_eq!(kept(&ctx, filter).await, ["grandchild"]);
    let filter = all().has("parent", all().doesnt_have("parent", all()));
    assert_eq!(kept(&ctx, filter).await, ["child"]);
    let filter = all().doesnt_have("parent", is_root());
    assert_eq!(kept(&ctx, filter).await, ["root", "grandchild"]);
}

#[tokio::test]
async fn a_filter_without_conditions_keeps_all_rows_or_none() {
    let (db, ctx) = setup().await;
    let staged = insert_contract(&db, "staged").await;
    insert_stage(&db, Some(staged), "s", true).await;
    insert_contract(&db, "bare").await;

    let both = ["staged", "bare"];
    let none: [&str; 0] = [];
    assert_eq!(kept(&ctx, all()).await, both);
    assert_eq!(kept(&ctx, any()).await, none);
    assert_eq!(kept(&ctx, any().nest(all())).await, both);
    assert_eq!(kept(&ctx, all().nest(any())).await, none);
    assert_eq!(kept(&ctx, all().has("stages", all())).await, ["staged"]);
    assert_eq!(kept(&ctx, all().has("stages", any())).await, none);
    assert_eq!(kept(&ctx, all().doesnt_have("stages", any())).await, both);
}

// ---- permissions ----

/// Neither what meets a condition nor what is missing tells of a target that the viewer cannot see.
#[tokio::test]
async fn targets_that_cannot_be_read_are_as_if_they_did_not_exist() {
    let (db, ctx) = setup().await;
    for name in ["Hidden", "Skipped", "Deleted", "Shown"] {
        let client = insert_client(&db, name).await;
        let am = contracts::ActiveModel {
            owner_id: Set(Some(client)),
            ..contract(&format!("of {name}"))
        };
        let contract = am.insert(&*db).await.unwrap().id;
        insert_party(&db, Some(contract), "a", client).await;
    }
    let missing = ["of Hidden", "of Skipped", "of Deleted"];

    for path in ["clients", "parties.client", "owner"] {
        let filter = all().has(path, all());
        assert_eq!(kept(&ctx, filter).await, ["of Shown"], "{path}");
        let filter = any().column(&format!("{path}.name"), |c| c.ne("no such name"));
        assert_eq!(kept(&ctx, filter).await, ["of Shown"], "{path}");
        let filter = any().doesnt_have(path, all());
        assert_eq!(kept(&ctx, filter).await, missing, "{path}");
    }
    let filter = all().has("parties", all().doesnt_have("client", all()));
    assert_eq!(kept(&ctx, filter).await, missing);
}

#[tokio::test]
async fn any_does_not_reach_rows_outside_the_other_conditions() {
    let (db, ctx) = setup().await;
    for title in ["Hidden", "a", "b"] {
        insert_contract(&db, title).await;
    }
    let wide = || any().nest(all()).doesnt_have("stages", all());

    assert_eq!(kept(&ctx, wide()).await, ["a", "b"]);
    let find = ctx.repo::<Contracts>().find();
    let rows = find
        .filter_path(wide())
        .filter(contracts::Column::Title.eq("b"))
        .all()
        .await
        .unwrap();
    assert_eq!(rows.iter().map(title).collect::<Vec<_>>(), ["b"]);
    // Two filters must both be met.
    let rows = ctx.repo::<Contracts>().find().filter_path(wide());
    let rows = rows.filter_path(any().column("title", |c| c.eq("a")));
    let rows = rows.all().await.unwrap();
    assert_eq!(rows.iter().map(title).collect::<Vec<_>>(), ["a"]);
}

/// The `filter` of the declaration applies.
#[tokio::test]
async fn the_condition_of_the_declaration_applies() {
    let (db, ctx) = setup().await;
    for (title, done) in [("done", true), ("open", false)] {
        let contract = insert_contract(&db, title).await;
        insert_stage(&db, Some(contract), "s", done).await;
    }
    let filter = all().column("open_stages.name", |c| c.eq("s"));
    assert_eq!(kept(&ctx, filter).await, ["open"]);
    let filter = all().doesnt_have("open_stages", all());
    assert_eq!(kept(&ctx, filter).await, ["done"]);
}

// ---- names that are refused ----

fn is_unknown<T>(result: &Result<T, RepoError>, path: &str) -> bool {
    matches!(result, Err(RepoError::UnknownPath(unknown)) if unknown == path)
}

/// `path` as the only condition, and in every place where a filter can be.
fn places(leaf: impl Fn() -> PathFilter) -> [(&'static str, PathFilter); 5] {
    [
        ("alone", leaf()),
        // The other condition is met, or is not, without it.
        ("in any", any().nest(all()).nest(leaf())),
        ("in all", all().nest(any()).nest(leaf())),
        ("in has", all().has("parent", leaf())),
        (
            "in doesnt_have",
            all().doesnt_have("parent", any().nest(leaf())),
        ),
    ]
}

#[tokio::test]
async fn a_name_that_does_not_exist_is_refused_without_a_row() {
    let (_db, ctx) = setup().await;
    let find = || ctx.repo::<Contracts>().find();
    let columns = [
        "",
        ".",
        "nope",
        "Title",
        "title.",
        ".title",
        "parties",
        "parties.",
        "parties..role",
        "parties.nope",
        "parties.title",
        "nope.title",
        "title.role",
        "caption",
        "clients.password",
        "parties.client.password",
    ];
    for path in columns {
        for (place, filter) in places(|| all().column(path, |c| c.is_not_null())) {
            let read = find().filter_path(filter.clone()).all().await;
            assert!(is_unknown(&read, path), "{path} {place}: {read:?}");
            let read = find().filter_path(filter.clone()).count().await;
            assert!(is_unknown(&read, path), "{path} {place}: {read:?}");
            let read = find().filter_path(filter);
            let read = read.subquery(contracts::Column::Id).await;
            assert!(is_unknown(&read, path), "{path} {place}: {read:?}");
        }
    }
    let associations = [
        "",
        ".",
        "nope",
        "title",
        "parties.",
        "parties..client",
        "parties.role",
        "nope.client",
    ];
    for path in associations {
        for has in [PathFilter::has, PathFilter::doesnt_have] {
            for (place, filter) in places(|| has(all(), path, all())) {
                let read = find().filter_path(filter).all().await;
                assert!(is_unknown(&read, path), "{path} {place}: {read:?}");
            }
        }
    }
}

#[tokio::test]
async fn what_the_viewer_cannot_see_is_refused_as_if_it_did_not_exist() {
    const NO_CLIENTS: &[&str] = &["entity.contracts.*", "entity.parties.*", "entity.stages.*"];
    const NO_PARTIES: &[&str] = &["entity.contracts.*", "entity.clients.*", "entity.stages.*"];
    const EVERYTHING: &[&str] = &["entity.*"];
    let (db, everyone) = setup().await;
    let columns: [(&[&str], Hidden, &str); 8] = [
        (EVERYTHING, &["title"], "title"),
        (EVERYTHING, &["email"], "owner.email"),
        (EVERYTHING, &["email"], "parties.client.email"),
        (EVERYTHING, &["owner_id"], "owner.name"),
        (EVERYTHING, &["client_id"], "parties.client.name"),
        (NO_CLIENTS, &[], "owner.name"),
        (NO_CLIENTS, &[], "clients.name"),
        (NO_PARTIES, &[], "clients.name"),
    ];
    for (permissions, hidden, path) in columns {
        let (ctx, _) = context_as(&db, user(permissions), hidden);
        let not_null = || all().column(path, |c| c.is_not_null());
        let read = ctx.repo::<Contracts>().find().filter_path(not_null());
        let read = read.all().await;
        assert!(is_unknown(&read, path), "{path}: {read:?}");
        kept(&everyone, not_null()).await;
    }
    let associations: [(&[&str], Hidden, &str); 5] = [
        (EVERYTHING, &["owner_id"], "owner"),
        (EVERYTHING, &["client_id"], "parties.client"),
        (NO_CLIENTS, &[], "clients"),
        (NO_PARTIES, &[], "clients"),
        (NO_PARTIES, &[], "parties"),
    ];
    for (permissions, hidden, path) in associations {
        let (ctx, _) = context_as(&db, user(permissions), hidden);
        for has in [PathFilter::has, PathFilter::doesnt_have] {
            let filter = has(all(), path, all());
            let read = ctx.repo::<Contracts>().find().filter_path(filter.clone());
            let read = read.all().await;
            assert!(is_unknown(&read, path), "{path}: {read:?}");
            kept(&everyone, filter).await;
        }
    }
}

/// Counted from the rows of the query, through each `has`.
#[tokio::test]
async fn a_column_is_at_most_ten_associations_away() {
    let (db, ctx) = setup().await;
    let mut last = insert_contract(&db, "c00").await;
    for i in 1..=11 {
        let am = contracts::ActiveModel {
            parent_id: Set(Some(last)),
            ..contract(&format!("c{i:02}"))
        };
        last = am.insert(&*db).await.unwrap().id;
    }
    let up = |levels: usize| ["parent"].repeat(levels).join(".");
    let is_root = || all().column("title", |c| c.eq("c00"));

    let root = format!("{}.title", up(10));
    let filter = all().column(&root, |c| c.eq("c00"));
    assert_eq!(kept(&ctx, filter).await, ["c10"]);
    assert_eq!(kept(&ctx, all().has(&up(10), is_root())).await, ["c10"]);
    let nested = all().has(&up(4), all().has(&up(6), is_root()));
    assert_eq!(kept(&ctx, nested).await, ["c10"]);

    let find = || ctx.repo::<Contracts>().find();
    for levels in [11, 100_000] {
        let path = format!("{}.title", up(levels));
        let filters = [
            all().column(&path, |c| c.is_not_null()),
            all().has(&up(levels), all()),
            all().doesnt_have(&up(levels), all()),
            all().has(&up(4), all().doesnt_have(&up(levels - 4), all())),
        ];
        for filter in filters {
            let read = find().filter_path(filter).all().await;
            assert!(matches!(read, Err(RepoError::UnknownPath(_))), "{levels}");
        }
    }
}

fn columns(start: PathFilter, n: usize) -> PathFilter {
    (0..n).fold(start, |f, _| f.column("title", |c| c.eq("x")))
}

/// Filters of `n` conditions, and how many of a contract "x" and its parent "x" each keeps.
fn filters_of(n: usize) -> [(&'static str, PathFilter, usize); 7] {
    let last = columns(all(), 1);
    let nested = (1..n).fold(last, |f, i| if i % 2 == 0 { all() } else { any() }.nest(f));
    let lacks = (0..n).fold(any(), |f, _| f.doesnt_have("parent", all()));
    [
        ("columns in all", columns(all(), n), 2),
        ("columns in any", columns(any(), n), 2),
        ("doesnt_have in any", lacks, 1),
        ("nest in nest", nested, 2),
        (
            "beside a nest",
            columns(all().nest(all().nest(all())), n - 2),
            2,
        ),
        ("in has", all().has("parent", columns(all(), n - 1)), 1),
        (
            "in doesnt_have",
            all().doesnt_have("parent", columns(any(), n - 1)),
            1,
        ),
    ]
}

fn is_too_many<T>(result: &Result<T, RepoError>) -> bool {
    matches!(result, Err(RepoError::TooManyConditions))
}

/// More would overflow the stack and end the process, wherever they are in the filter.
#[tokio::test]
async fn a_filter_has_at_most_a_hundred_conditions() {
    let (db, ctx) = setup().await;
    let child = contracts::ActiveModel {
        parent_id: Set(Some(insert_contract(&db, "x").await)),
        ..contract("x")
    };
    child.insert(&*db).await.unwrap();
    let find = || ctx.repo::<Contracts>().find();

    for (place, filter, rows) in filters_of(100) {
        assert_eq!(kept(&ctx, filter).await.len(), rows, "{place}");
    }
    for n in [101, 100_000] {
        for (place, filter, _) in filters_of(n) {
            let read = find().filter_path(filter.clone()).all().await;
            assert!(is_too_many(&read), "{n} {place}: {read:?}");
            let read = find().filter_path(filter.clone()).count().await;
            assert!(is_too_many(&read), "{n} {place}: {read:?}");
            let read = find().filter_path(filter.clone());
            let read = read.subquery(contracts::Column::Id).await;
            assert!(is_too_many(&read), "{n} {place}: {read:?}");
            let mut chunks = find().filter_path(filter).chunk_by_id(2).unwrap();
            let read = chunks.next_page().await;
            assert!(is_too_many(&read), "{n} {place}: {read:?}");
        }
    }
}

#[tokio::test]
async fn the_conditions_of_all_filters_of_a_query_count_together() {
    let (db, ctx) = setup().await;
    insert_contract(&db, "x").await;
    let find = |second: usize| {
        let find = ctx.repo::<Contracts>().find();
        find.filter_path(columns(all(), 60))
            .filter_path(columns(any(), second))
    };
    assert_eq!(find(40).count().await.unwrap(), 1);
    let read = find(41).count().await;
    assert!(is_too_many(&read), "{read:?}");

    // One without a condition is in the SQL too.
    for (start, rows) in [(any as fn() -> PathFilter, 0), (all, 1)] {
        let empty = |n: usize| {
            let find = ctx.repo::<Contracts>().find();
            (0..n).fold(find, |find, _| find.filter_path(start()))
        };
        assert_eq!(empty(100).count().await.unwrap(), rows);
        let read = empty(3_000).count().await;
        assert!(is_too_many(&read), "{read:?}");
    }
}

#[tokio::test]
async fn too_many_conditions_are_refused_after_the_permission_to_read_and_before_the_names() {
    const OTHER: HasManyOf<Contracts, Stages> = HasManyOf::new("other", stages::Column::ContractId);
    let (db, _) = setup().await;
    let (ctx, log) = context_as(&db, user(&["entity.*"]), &[]);
    let (stranger, _) = context_as(&db, user(&["entity.clients.*"]), &[]);
    let filter = || columns(all(), 100).column("nope", |c| c.is_not_null());

    let read = ctx.repo::<Contracts>().find().has(OTHER);
    let read = read.filter_path(filter()).all().await;
    assert!(is_usage_error(&read), "{read:?}");
    let read = stranger.repo::<Contracts>().find().filter_path(filter());
    let read = read.all().await;
    assert!(matches!(read, Err(RepoError::Forbidden)), "{read:?}");
    let named = all().column("nope", |c| c.is_not_null());
    let read = ctx.repo::<Contracts>().find().filter_path(named);
    let read = read.filter_path(filter()).all().await;
    assert!(is_too_many(&read), "{read:?}");
    assert!(log.take().is_empty(), "row_access is not asked");
}

#[tokio::test]
async fn a_name_is_refused_after_the_permission_to_read_and_before_the_rows() {
    let (db, _) = setup().await;
    let (ctx, log) = context_as(&db, user(&["entity.*"]), &[]);
    let (stranger, _) = context_as(&db, user(&["entity.clients.*"]), &[]);
    for path in ["title", "owner.name", "nope"] {
        let filter = all().column(path, |c| c.is_not_null());
        let read = stranger.repo::<Contracts>().find().filter_path(filter);
        let read = read.all().await;
        assert!(
            matches!(read, Err(RepoError::Forbidden)),
            "{path}: {read:?}"
        );
    }
    let filter = all().column("nope", |c| c.is_not_null());
    let read = ctx.repo::<Contracts>().find().filter_path(filter).all();
    let read = read.await;
    assert!(is_unknown(&read, "nope"), "{read:?}");
    assert!(log.take().is_empty(), "row_access is not asked");
}

// ---- with the rest of a query ----

#[tokio::test]
async fn every_read_applies_the_filter() {
    let (db, ctx) = setup().await;
    for i in 0..5 {
        let contract = insert_contract(&db, &format!("staged {i}")).await;
        insert_stage(&db, Some(contract), "s", i % 2 == 0).await;
        insert_contract(&db, "bare").await;
    }
    let tx = ctx.begin().await.unwrap();
    let repo = tx.repo::<Contracts>();
    let find = || {
        repo.find()
            .filter_path(all().column("stages.done", |c| c.eq(true)))
    };

    assert_eq!(find().count().await.unwrap(), 3);
    let first = find().order_by_desc(contracts::Column::Id).first().await;
    assert_eq!(first.unwrap().unwrap().title, "staged 4");
    let page = find().order_by_path("title", sea_orm::Order::Asc);
    let page = page.limit(2).offset(1).lock_exclusive().all().await;
    let page: Vec<_> = page.unwrap().iter().map(title).collect();
    assert_eq!(page, ["staged 2", "staged 4"]);
    let ids = find().subquery(contracts::Column::Id).await.unwrap();
    let matched = repo.find().filter(contracts::Column::Id.in_subquery(ids));
    assert_eq!(matched.count().await.unwrap(), 3);
    let with_stages = find().has(Contracts::STAGES).contain(Contracts::STAGES);
    let with_stages = with_stages.all().await.unwrap();
    assert_eq!(with_stages[0].related(Contracts::STAGES).unwrap().len(), 1);
    let bare = find().doesnt_have(Contracts::STAGES);
    assert_eq!(bare.count().await.unwrap(), 0);

    let mut chunks = find().chunk_by_id(2).unwrap();
    let mut read = Vec::new();
    while let Some(page) = chunks.next_page().await.unwrap() {
        read.push(page.iter().map(title).collect::<Vec<_>>());
    }
    assert_eq!(read, [vec!["staged 0", "staged 2"], vec!["staged 4"]]);
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_mistake_in_the_code_comes_before_an_unknown_name() {
    const OTHER: HasManyOf<Contracts, Stages> = HasManyOf::new("other", stages::Column::ContractId);
    let (_db, ctx) = setup().await;
    let find = ctx.repo::<Contracts>().find().has(OTHER);
    let read = find.filter_path(all().has("nope", all())).all().await;
    assert!(is_usage_error(&read), "{read:?}");
}

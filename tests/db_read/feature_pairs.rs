//! Two settings of a Dome used together. Each test names the pair; what a setting does alone is
//! tested elsewhere.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use cakedome::Context;
use cakedome::association::{BelongsToOf, FinderFuture, HasManyOf, HasOneOf, LoadQuery};
use cakedome::dome::{Dome, DomeConfig, DomeEntity, VirtualField, VirtualFuture};
use cakedome::key::Key;
use cakedome::marshal::WriteMode;
use cakedome::policy::{Action, ColumnAccess};
use cakedome::registry::Registry;
use cakedome::repo::{FindOptions, FindQuery, RepoError};
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbBackend,
    EntityTrait,
};
use serde_json::{Value, json};

use crate::common::{Conventions, columns, registry};
use crate::support::{TestDb, create_table, db, past};

/// Rows of a tree. A node points at the `number` of its parent.
mod nodes {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "nodes")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub number: Option<i64>,
        pub parent_number: Option<i64>,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        pub is_active: bool,
        pub created: DateTimeUtc,
        pub modified: DateTimeUtc,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// The primary key is also the foreign key to a node.
mod profiles {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "profiles")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub node_id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        pub is_active: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod labels {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "labels")]
    pub struct Model {
        #[sea_orm(
            primary_key,
            auto_increment = false,
            column_type = "String(StringLen::N(10))"
        )]
        pub id: String,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        pub is_active: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// The string primary key is also the foreign key to a label.
mod details {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "details")]
    pub struct Model {
        #[sea_orm(
            primary_key,
            auto_increment = false,
            column_type = "String(StringLen::N(10))"
        )]
        pub label_id: String,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

/// A Dome whose methods answer what a test puts in it.
struct Table<E: DomeEntity> {
    columns: ColumnAccess<E>,
    found: Condition,
    key: Option<Key<Self>>,
    fill: fn(&mut E::ActiveModel),
    contained: Vec<&'static str>,
}

impl<E: DomeEntity> Table<E> {
    fn new() -> Self {
        Self {
            columns: ColumnAccess::all(),
            found: Condition::all(),
            key: None,
            fill: |_| {},
            contained: Vec::new(),
        }
    }

    fn with_columns(columns: ColumnAccess<E>) -> Self {
        Self {
            columns,
            ..Self::new()
        }
    }
}

#[async_trait]
impl<E: DomeEntity> Dome for Table<E> {
    type Entity = E;

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        self.contained.clone()
    }

    async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(true)
    }

    async fn column_access(&self, _ctx: &Context) -> Result<ColumnAccess<E>, RepoError> {
        Ok(self.columns.clone())
    }

    async fn before_find(
        &self,
        _ctx: &Context,
        query: &mut FindQuery<E>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        query.filter(self.found.clone());
        Ok(())
    }

    fn new_key(&self) -> Option<Key<Self>> {
        self.key.clone()
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut E::ActiveModel,
        _mode: WriteMode,
        _before: Option<&E::Model>,
    ) -> Result<(), RepoError> {
        (self.fill)(am);
        Ok(())
    }
}

type Nodes = Table<nodes::Entity>;
type Profiles = Table<profiles::Entity>;
type Labels = Table<labels::Entity>;
type Details = Table<details::Entity>;

const PARENT: BelongsToOf<Nodes, Nodes, i64> =
    BelongsToOf::new("parent", nodes::Column::ParentNumber).binding_key(nodes::Column::Number);
const CHILDREN: HasManyOf<Nodes, Nodes, i64> =
    HasManyOf::new("children", nodes::Column::ParentNumber).binding_key(nodes::Column::Number);
const FILTERED: HasManyOf<Nodes, Nodes, i64> =
    HasManyOf::new("filtered", nodes::Column::ParentNumber)
        .binding_key(nodes::Column::Number)
        .filter(not_c);
const FOUND: HasManyOf<Nodes, Nodes, i64> = HasManyOf::new("found", nodes::Column::ParentNumber)
    .binding_key(nodes::Column::Number)
    .finder(find_not_c);
const PROFILE: HasOneOf<Nodes, Profiles> = HasOneOf::new("profile", profiles::Column::NodeId);
const NODE: BelongsToOf<Profiles, Nodes> = BelongsToOf::new("node", profiles::Column::NodeId);
const NUMBERED_PROFILE: HasOneOf<Nodes, Profiles, i64> =
    HasOneOf::new("profile", profiles::Column::NodeId).binding_key(nodes::Column::Number);
const NUMBERED_NODE: BelongsToOf<Profiles, Nodes, i64> =
    BelongsToOf::new("node", profiles::Column::NodeId).binding_key(nodes::Column::Number);
const DETAIL: HasOneOf<Labels, Details, String> = HasOneOf::new("detail", details::Column::LabelId);
const LABEL: BelongsToOf<Details, Labels, String> =
    BelongsToOf::new("label", details::Column::LabelId);
const CAPTION: VirtualField<nodes::Entity, String> = VirtualField::new("caption");

/// Also true for deleted rows.
fn not_c() -> Condition {
    let any_flag = Condition::any()
        .add(nodes::Column::IsActive.eq(true))
        .add(nodes::Column::IsActive.eq(false));
    Condition::all()
        .add(nodes::Column::Name.ne("c"))
        .add(any_flag)
}

fn find_not_c(_ctx: &Context, q: LoadQuery<Nodes>) -> FinderFuture<'_, Nodes> {
    Box::pin(async move { Ok(q.filter(not_c()).order_by_desc(nodes::Column::Name)) })
}

fn caption<'a>(_ctx: &'a Context, row: &'a nodes::Model) -> VirtualFuture<'a, String> {
    Box::pin(async move { Ok(format!("<{}>", row.name)) })
}

async fn tables() -> TestDb {
    let db = db().await;
    create_table(&db, nodes::Entity).await;
    create_table(&db, profiles::Entity).await;
    create_table(&db, labels::Entity).await;
    create_table(&db, details::Entity).await;
    // The ids given to rows here do not move the sequence of PostgreSQL.
    if db.get_database_backend() == DbBackend::Postgres {
        let next = "SELECT setval(pg_get_serial_sequence('nodes', 'id'), 1000)";
        db.execute_unprepared(next).await.unwrap();
    }
    db
}

/// The settings are those of `conventions` and what `add` registers.
fn context(db: &DatabaseConnection, add: impl FnOnce(&mut Registry)) -> Context {
    let mut r = registry();
    add(&mut r);
    r.verify();
    Context::new(db.clone(), Arc::new(r))
}

fn tree<'r>(r: &'r mut Registry, nodes: Nodes) -> DomeConfig<'r, nodes::Entity> {
    r.add(nodes)
        .conventions()
        .association(PARENT)
        .association(CHILDREN)
        .association(FILTERED)
        .association(FOUND)
}

fn with_profiles(r: &mut Registry, profiles: Profiles) {
    r.add(Nodes::new()).conventions().association(PROFILE);
    r.add(profiles).conventions().association(NODE);
}

fn old_node(id: i64, name: &str) -> nodes::Model {
    nodes::Model {
        id,
        number: None,
        parent_number: None,
        name: name.to_string(),
        is_active: true,
        created: past(),
        modified: past(),
    }
}

/// A parent with the number 5, and its children "a", "b" (deleted) and "c".
fn family() -> [nodes::Model; 4] {
    let child = |id, name| nodes::Model {
        parent_number: Some(5),
        ..old_node(id, name)
    };
    [
        nodes::Model {
            number: Some(5),
            ..old_node(1, "parent")
        },
        child(2, "a"),
        nodes::Model {
            is_active: false,
            ..child(3, "b")
        },
        child(4, "c"),
    ]
}

async fn insert_nodes(db: &DatabaseConnection, rows: impl IntoIterator<Item = nodes::Model>) {
    let rows = rows
        .into_iter()
        .map(|row| nodes::ActiveModel::from(row).reset_all());
    nodes::Entity::insert_many(rows)
        .exec_without_returning(db)
        .await
        .unwrap();
}

async fn raw_node(db: &DatabaseConnection, id: i64) -> nodes::Model {
    nodes::Entity::find_by_id(id)
        .one(db)
        .await
        .unwrap()
        .unwrap()
}

async fn insert_label(db: &DatabaseConnection, id: &str) {
    labels::ActiveModel {
        id: Set(id.to_string()),
        name: Set(id.to_string()),
        is_active: Set(true),
    }
    .insert(db)
    .await
    .unwrap();
}

fn new_node(name: &str) -> nodes::ActiveModel {
    nodes::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    }
}

fn new_profile() -> profiles::ActiveModel {
    profiles::ActiveModel {
        name: Set("profile".to_string()),
        ..Default::default()
    }
}

fn new_label() -> labels::ActiveModel {
    labels::ActiveModel {
        name: Set("label".to_string()),
        ..Default::default()
    }
}

fn codes<T: std::fmt::Debug>(res: Result<T, RepoError>) -> Vec<String> {
    match res {
        Err(RepoError::Validation(errors)) => errors
            .0
            .iter()
            .flat_map(|(field, list)| list.iter().map(move |e| format!("{field}: {}", e.code)))
            .collect(),
        other => panic!("expected Validation: {other:?}"),
    }
}

fn names<'a>(
    rows: impl IntoIterator<Item = &'a cakedome::repo::Loaded<nodes::Model>>,
) -> Vec<&'a str> {
    let mut names: Vec<_> = rows.into_iter().map(|row| row.name.as_str()).collect();
    names.sort_unstable();
    names
}

#[tokio::test]
async fn soft_delete_and_times_a_delete_and_a_restore_move_the_update_time_only() {
    let db = tables().await;
    insert_nodes(&db, [old_node(1, "a")]).await;
    let ctx = context(&db, |r| {
        tree(r, Nodes::new());
    });
    let repo = ctx.repo::<Nodes>();

    repo.delete(1).await.unwrap();
    let deleted = raw_node(&db, 1).await;
    assert!(!deleted.is_active);
    assert_eq!(deleted.created, past());
    assert!(deleted.modified > past());

    repo.restore(1).await.unwrap();
    let restored = raw_node(&db, 1).await;
    assert!(restored.is_active);
    assert_eq!(restored.created, past());
    assert!(restored.modified >= deleted.modified);
}

#[tokio::test]
async fn soft_delete_and_times_with_columns_the_caller_cannot_write_are_still_set() {
    use nodes::Column::{Created, IsActive, Modified};
    let all = ColumnAccess::<nodes::Entity>::all;
    let hidden = all().hide(IsActive).hide(Created).hide(Modified);
    let read_only = all()
        .read_only(IsActive)
        .read_only(Created)
        .read_only(Modified);
    for (columns, never_shown) in [(hidden, false), (read_only, false), (all(), true)] {
        let db = tables().await;
        insert_nodes(&db, [old_node(1, "a")]).await;
        let ctx = context(&db, |r| {
            let t = tree(r, Nodes::with_columns(columns));
            if never_shown {
                t.hidden(IsActive).hidden(Created).hidden(Modified);
            }
        });
        let repo = ctx.repo::<Nodes>();

        let added = repo.insert(new_node("new")).await.unwrap();
        assert!(added.is_active);
        assert!(added.created > past());
        let changed = repo.update(1, new_node("changed")).await.unwrap();
        assert_eq!(changed.created, past());
        assert!(changed.modified > past());

        repo.delete(1).await.unwrap();
        assert!(matches!(repo.get(1).await, Err(RepoError::NotFound)));
        assert_eq!(repo.find().count().await.unwrap(), 1);
        assert_eq!(repo.find().with_deleted().count().await.unwrap(), 2);
        assert!(repo.restore(1).await.unwrap().is_active);
    }
}

#[tokio::test]
async fn soft_delete_and_a_string_key() {
    let db = tables().await;
    insert_label(&db, "a").await;
    insert_label(&db, "b").await;
    let ctx = context(&db, |r| {
        r.add(Labels::new()).conventions();
    });
    let repo = ctx.repo::<Labels>();
    let ids = async |deleted: bool| {
        let find = repo.find().order_by_asc(labels::Column::Id);
        let find = if deleted { find.only_deleted() } else { find };
        let rows = find.all().await.unwrap();
        rows.into_iter()
            .map(|row| row.into_model().id)
            .collect::<Vec<_>>()
    };

    repo.delete("a".to_string()).await.unwrap();
    assert_eq!(ids(false).await, ["b"]);
    assert_eq!(ids(true).await, ["a"]);

    repo.restore("a".to_string()).await.unwrap();
    assert_eq!(ids(false).await, ["a", "b"]);
}

#[tokio::test]
async fn soft_delete_and_unique_with_a_key_shared_with_the_parent() {
    let db = tables().await;
    insert_nodes(&db, [old_node(1, "a")]).await;
    let ctx = context(&db, |r| with_profiles(r, Profiles::new()));
    let of_node = ctx.repo::<Nodes>().has_one(PROFILE, 1);
    let profiles = ctx.repo::<Profiles>();
    let direct = || profiles::ActiveModel {
        node_id: Set(1),
        ..new_profile()
    };
    of_node.insert(new_profile()).await.unwrap();
    let second = of_node.insert(new_profile()).await;
    assert_eq!(codes(second), ["profile: duplicate"]);
    let res = profiles.insert(direct()).await;
    assert!(matches!(res, Err(RepoError::Duplicate)), "{res:?}");

    // The deleted row keeps the key, so only a restore gives the parent a row again.
    of_node.delete().await.unwrap();
    for res in [
        of_node.insert(new_profile()).await,
        profiles.insert(direct()).await,
    ] {
        assert!(matches!(res, Err(RepoError::Duplicate)), "{res:?}");
    }
    profiles.restore(1).await.unwrap();
    of_node.update(new_profile()).await.unwrap();
}

/// Of two targets with one binding value, the one that is deleted or left out by `before_find` does
/// not count, although it comes first.
#[tokio::test]
async fn binding_key_and_a_target_out_of_reach() {
    for deleted in [true, false] {
        let db = tables().await;
        let numbered = |id, name| nodes::Model {
            number: Some(5),
            ..old_node(id, name)
        };
        insert_nodes(
            &db,
            [
                nodes::Model {
                    is_active: !deleted,
                    ..numbered(1, "out")
                },
                numbered(2, "in"),
                nodes::Model {
                    parent_number: Some(5),
                    ..old_node(3, "child")
                },
                old_node(4, "orphan"),
            ],
        )
        .await;
        let found = if deleted {
            Condition::all()
        } else {
            Condition::all().add(nodes::Column::Name.ne("out"))
        };
        let ctx = context(&db, |r| {
            let nodes = Nodes {
                found,
                ..Nodes::new()
            };
            tree(r, nodes);
        });
        let repo = ctx.repo::<Nodes>();

        let child = repo
            .find()
            .filter(nodes::Column::Id.eq(3_i64))
            .contain(PARENT);
        let child = child.first().await.unwrap().unwrap();
        assert_eq!(child.related(PARENT).unwrap().as_ref().unwrap().id, 2);
        let orphan = repo.belongs_to(PARENT, 4);
        assert_eq!(codes(orphan.select(1).await), ["parent: invalid_ref"]);
        assert_eq!(orphan.select(2).await.unwrap().parent_number, Some(5));
        repo.insert(nodes::ActiveModel {
            parent_number: Set(Some(5)),
            ..new_node("another child")
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn filter_and_finder_with_soft_delete_and_before_find() {
    let db = tables().await;
    insert_nodes(&db, family()).await;
    let read = async |found: Condition| {
        let ctx = context(&db, |r| {
            let nodes = Nodes {
                found,
                contained: vec!["filtered", "found", "children"],
                ..Nodes::new()
            };
            tree(r, nodes);
        });
        let parent = ctx.repo::<Nodes>().get_detail(1).await.unwrap();
        [CHILDREN, FILTERED, FOUND].map(|children| {
            names(parent.related(children).unwrap())
                .into_iter()
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
    };

    // "b" is deleted, and the condition of the association is true for deleted rows.
    let [children, filtered, found] = read(Condition::all()).await;
    assert_eq!(children, ["a", "c"]);
    assert_eq!(filtered, ["a"]);
    assert_eq!(found, ["a"]);
    let not_a = Condition::all().add(nodes::Column::Name.ne("a"));
    let [children, filtered, found] = read(not_a).await;
    assert_eq!(children, ["c"]);
    assert!(filtered.is_empty());
    assert!(found.is_empty());
}

#[tokio::test]
async fn default_contain_of_a_deleted_row_and_with_a_virtual_field() {
    let db = tables().await;
    insert_nodes(&db, family()).await;
    let ctx = context(&db, |r| {
        let nodes = Nodes {
            contained: vec!["children"],
            ..Nodes::new()
        };
        tree(r, nodes).virtual_field(CAPTION, |f| f.value(caption));
    });
    let repo = ctx.repo::<Nodes>();
    repo.delete(1).await.unwrap();

    let parents = repo.find().only_deleted().contain_default();
    let parents = parents
        .filter(nodes::Column::Id.eq(1_i64))
        .all()
        .await
        .unwrap();
    assert_eq!(names(parents[0].related(CHILDREN).unwrap()), ["a", "c"]);
    let json = repo.to_json(&parents).await.unwrap();
    assert_eq!(json[0]["caption"], "<parent>");
    assert_eq!(json[0]["children"][0]["caption"], "<a>");
}

#[tokio::test]
async fn unique_with_values_the_caller_did_not_give() {
    use nodes::Column::Number;
    let db = tables().await;
    insert_nodes(&db, family()).await;
    insert_label(&db, "taken").await;

    let ctx = context(&db, |r| {
        tree(r, Nodes::new())
            .unique([Number])
            .default(Number, json!(5));
        r.add(Labels {
            key: Some("taken".to_string()),
            ..Labels::new()
        })
        .conventions();
    });
    let by_default = ctx.repo::<Nodes>().insert(new_node("new")).await;
    assert_eq!(codes(by_default), ["number: unique"]);
    let by_new_key = ctx.repo::<Labels>().insert(new_label()).await;
    assert_eq!(codes(by_new_key), ["id: unique"]);

    let ctx = context(&db, |r| {
        let nodes = Nodes {
            fill: |am| am.number = Set(Some(5)),
            ..Nodes::with_columns(ColumnAccess::all().read_only(Number))
        };
        tree(r, nodes).unique([Number]);
    });
    let by_hook = ctx.repo::<Nodes>().insert(new_node("new")).await;
    assert_eq!(codes(by_hook), ["number: unique"]);
}

#[tokio::test]
async fn unique_with_a_hidden_column_names_it() {
    use nodes::Column::Number;
    let db = tables().await;
    insert_nodes(&db, family()).await;
    let ctx = context(&db, |r| {
        let nodes = Nodes {
            fill: |am| am.number = Set(Some(5)),
            ..Nodes::with_columns(ColumnAccess::all().hide(Number))
        };
        tree(r, nodes).unique([Number]);
    });

    let res = ctx.repo::<Nodes>().insert(new_node("new")).await;
    assert_eq!(codes(res), ["number: unique"]);
}

/// The panic of `verify` for a default of `column`.
fn refused_default<E: DomeEntity>(column: E::Column, default: Value) -> String {
    let mut r = registry();
    r.add(Table::<E>::new())
        .conventions()
        .default(column, default);
    let panic = catch_unwind(AssertUnwindSafe(|| r.verify())).unwrap_err();
    *panic.downcast::<String>().unwrap()
}

/// No save would use it.
#[test]
fn default_of_a_primary_key_a_time_or_a_soft_delete_flag_is_refused() {
    use nodes::Column::{Created, Id, IsActive, Modified};
    let time = || json!("2020-01-01T00:00:00Z");
    for (message, expected) in [
        (
            refused_default::<nodes::Entity>(IsActive, json!(false)),
            "nodes: column is_active is set by cakedome",
        ),
        (
            refused_default::<nodes::Entity>(Created, time()),
            "nodes: column created is set by cakedome",
        ),
        (
            refused_default::<nodes::Entity>(Modified, time()),
            "nodes: column modified is set by cakedome",
        ),
        (
            refused_default::<nodes::Entity>(Id, json!(1)),
            "nodes: column id is the primary key",
        ),
        (
            refused_default::<labels::Entity>(labels::Column::Id, json!("a")),
            "labels: column id is the primary key",
        ),
        (
            refused_default::<profiles::Entity>(profiles::Column::NodeId, json!(1)),
            "profiles: column node_id is the primary key",
        ),
    ] {
        assert_eq!(message, format!("{expected} and takes no default"));
    }

    // Without soft delete the flag is a column like any other.
    let mut r = registry();
    r.add(Nodes::new())
        .conventions()
        .default(IsActive, json!(true))
        .hard_delete();
    r.verify();
}

/// The Dome of the children keeps them from being moved, not from being added to a parent.
#[tokio::test]
async fn unwritable_foreign_key_of_a_child() {
    use nodes::Column::ParentNumber;
    for access in [
        ColumnAccess::all().read_only(ParentNumber),
        ColumnAccess::all().hide(ParentNumber),
    ] {
        let db = tables().await;
        insert_nodes(&db, family()).await;
        let ctx = context(&db, |r| {
            tree(r, Nodes::with_columns(access));
        });
        let repo = ctx.repo::<Nodes>();
        let children = repo.has_many(CHILDREN, 1);

        let added = children.insert(new_node("added")).await.unwrap();
        assert_eq!(added.parent_number, Some(5));
        children.update(2, new_node("renamed")).await.unwrap();
        let numbered = |number| nodes::ActiveModel {
            parent_number: Set(number),
            ..new_node("numbered")
        };
        let added = children.insert(numbered(Some(5))).await.unwrap();
        assert_eq!(added.parent_number, Some(5));
        let updated = children.update(2, numbered(Some(5))).await.unwrap();
        assert_eq!(updated.name, "numbered");
        for number in [Some(1), None] {
            for res in [
                children.insert(numbered(number)).await,
                children.update(2, numbered(number)).await,
            ] {
                assert!(
                    matches!(&res, Err(RepoError::ManagedColumn(c)) if c == "parent_number"),
                    "{res:?}"
                );
            }
        }
        children.delete(4).await.unwrap();

        let forbidden = |res: Result<(), RepoError>| {
            assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
        };
        forbidden(children.nullify(2).await);
        forbidden(repo.belongs_to(PARENT, 2).clear().await.map(drop));
        let given = || nodes::ActiveModel {
            parent_number: Set(Some(5)),
            ..new_node("given")
        };
        forbidden(repo.insert(given()).await.map(drop));
        forbidden(repo.update(2, given()).await.map(drop));
        assert_eq!(raw_node(&db, 2).await.parent_number, Some(5));
    }
}

#[tokio::test]
async fn default_of_a_foreign_key_with_a_binding_key() {
    let db = tables().await;
    let ctx = context(&db, |r| {
        tree(r, Nodes::new()).default(nodes::Column::ParentNumber, json!(5));
    });
    let repo = ctx.repo::<Nodes>();

    // The id 5 is not the number 5.
    insert_nodes(&db, [old_node(5, "a")]).await;
    let res = repo.insert(new_node("child")).await;
    assert_eq!(codes(res), ["parent_number: invalid_ref"]);
    insert_nodes(&db, family()).await;
    let child = repo.insert(new_node("child")).await.unwrap();
    assert_eq!(child.parent_number, Some(5));
}

#[tokio::test]
async fn hidden_and_read_only_together_and_with_a_key_the_dome_makes() {
    let db = tables().await;
    let all = ColumnAccess::<labels::Entity>::all;
    let id = labels::Column::Id;
    let cases = [
        (all().hide(id), "made1", "id: unknown"),
        (all().read_only(id), "made2", "id: read_only"),
        (all().hide(id).read_only(id), "made3", "id: unknown"),
        (all().read_only(id).hide(id), "made4", "id: unknown"),
    ];
    for (access, key, refused) in cases {
        let ctx = context(&db, |r| {
            let labels = Labels {
                key: Some(key.to_string()),
                ..Labels::with_columns(access)
            };
            r.add(labels).conventions();
        });
        let repo = ctx.repo::<Labels>();
        let given = columns(json!({"id": "given", "name": "label"}));
        assert_eq!(codes(repo.patch(None, &given).await), [refused]);
        let given = columns(json!({"name": "label"}));
        let am = repo.patch(None, &given).await.unwrap();
        assert_eq!(repo.insert(am).await.unwrap().id, key);
    }
}

#[tokio::test]
async fn hidden_key_shared_with_the_parent() {
    let db = tables().await;
    insert_nodes(&db, [old_node(1, "a")]).await;
    let ctx = context(&db, |r| {
        let columns = ColumnAccess::all().hide(profiles::Column::NodeId);
        with_profiles(r, Profiles::with_columns(columns));
    });
    let nodes = ctx.repo::<Nodes>();
    nodes
        .has_one(PROFILE, 1)
        .insert(new_profile())
        .await
        .unwrap();

    let profiles = ctx.repo::<Profiles>();
    let res = profiles.find().contain(NODE).all().await;
    assert!(matches!(res, Err(RepoError::Forbidden)), "{res:?}");
    let rows = nodes.find().contain(PROFILE).all().await.unwrap();
    assert!(rows[0].related(PROFILE).unwrap().is_some());
    let json = nodes.to_json(&rows).await.unwrap();
    assert_eq!(
        json[0]["profile"],
        json!({"name": "profile", "is_active": true})
    );
}

#[tokio::test]
async fn read_only_key_shared_with_the_parent() {
    let db = tables().await;
    insert_nodes(&db, [old_node(1, "a")]).await;
    let ctx = context(&db, |r| {
        let columns = ColumnAccess::all().read_only(profiles::Column::NodeId);
        with_profiles(r, Profiles::with_columns(columns));
    });
    let of_node = ctx.repo::<Nodes>().has_one(PROFILE, 1);
    of_node.insert(new_profile()).await.unwrap();

    // The primary key takes no column permission, and naming the same row writes nothing.
    let node = ctx.repo::<Profiles>().belongs_to(NODE, 1);
    assert_eq!(node.select(1).await.unwrap().node_id, 1);
}

#[tokio::test]
async fn hidden_columns_still_join_and_filter() {
    use nodes::Column::{Name, Number};
    let db = tables().await;
    insert_nodes(&db, family()).await;
    let ctx = context(&db, |r| {
        let nodes = Nodes {
            found: Condition::all().add(Name.ne("a")),
            ..Nodes::with_columns(ColumnAccess::all().hide(Number).hide(Name))
        };
        tree(r, nodes);
    });
    let repo = ctx.repo::<Nodes>();

    let find = repo.find().filter(nodes::Column::Id.eq(1_i64));
    let parents = find
        .contain(CHILDREN)
        .contain(FILTERED)
        .all()
        .await
        .unwrap();
    assert_eq!(names(parents[0].related(CHILDREN).unwrap()), ["c"]);
    assert!(parents[0].related(FILTERED).unwrap().is_empty());
    let json = repo.to_json(&parents).await.unwrap();
    assert!(json[0].get("number").is_none());
    assert_eq!(json[0]["children"][0]["id"], 4);
    let child = repo
        .find()
        .filter(nodes::Column::Id.eq(4_i64))
        .contain(PARENT);
    let child = child.first().await.unwrap().unwrap();
    assert_eq!(child.related(PARENT).unwrap().as_ref().unwrap().id, 1);
    insert_nodes(&db, [old_node(6, "orphan")]).await;
    let orphan = repo.belongs_to(PARENT, 6).select(1).await.unwrap();
    assert_eq!(orphan.parent_number, Some(5));
}

#[tokio::test]
async fn new_key_gives_way_to_the_key_of_the_parent() {
    let db = tables().await;
    insert_nodes(&db, [old_node(1, "a")]).await;
    let ctx = context(&db, |r| {
        let profiles = Profiles {
            key: Some(999),
            ..Profiles::new()
        };
        with_profiles(r, profiles);
    });

    let of_node = ctx.repo::<Nodes>().has_one(PROFILE, 1);
    assert_eq!(of_node.insert(new_profile()).await.unwrap().node_id, 1);
    let direct = ctx.repo::<Profiles>().insert(new_profile()).await;
    assert_eq!(codes(direct), ["node_id: invalid_ref"]);
}

#[tokio::test]
async fn string_key_shared_with_the_parent() {
    let db = tables().await;
    insert_label(&db, "a").await;
    insert_label(&db, "b").await;
    let ctx = context(&db, |r| {
        r.add(Labels::new()).conventions().association(DETAIL);
        r.add(Details::new()).conventions().association(LABEL);
    });
    let labels = ctx.repo::<Labels>();
    let details = ctx.repo::<Details>();
    let detail = || details::ActiveModel {
        name: Set("detail".to_string()),
        ..Default::default()
    };

    let a = "a".to_string();
    let added = labels.has_one(DETAIL, a.clone()).insert(detail()).await;
    assert_eq!(added.unwrap().label_id, "a");
    let rows = labels.find().order_by_asc(labels::Column::Id);
    let rows = rows.contain(DETAIL).all().await.unwrap();
    let found = rows
        .iter()
        .map(|row| row.related(DETAIL).unwrap().is_some());
    assert_eq!(found.collect::<Vec<_>>(), [true, false]);
    let rows = details.find().contain(LABEL).all().await.unwrap();
    assert_eq!(rows[0].related(LABEL).unwrap().as_ref().unwrap().id, "a");

    let label = details.belongs_to(LABEL, a.clone());
    assert_eq!(label.select(a).await.unwrap().label_id, "a");
    let res = label.select("b".to_string()).await;
    assert!(
        matches!(&res, Err(RepoError::ManagedColumn(c)) if c == "label_id"),
        "{res:?}"
    );
}

#[tokio::test]
async fn binding_key_and_a_key_shared_with_the_parent() {
    let db = tables().await;
    insert_nodes(&db, family()).await;
    let ctx = context(&db, |r| {
        r.add(Nodes::new())
            .conventions()
            .association(NUMBERED_PROFILE);
        r.add(Profiles::new())
            .conventions()
            .association(NUMBERED_NODE);
    });
    let nodes = ctx.repo::<Nodes>();
    let profiles = ctx.repo::<Profiles>();

    let direct = profiles::ActiveModel {
        node_id: Set(1),
        ..new_profile()
    };
    assert_eq!(
        codes(profiles.insert(direct).await),
        ["node_id: invalid_ref"]
    );
    let of_parent = nodes.has_one(NUMBERED_PROFILE, 1);
    let added = of_parent.insert(new_profile()).await.unwrap();
    assert_eq!(added.node_id, 5);
    let parent = nodes.find().has(NUMBERED_PROFILE).contain(NUMBERED_PROFILE);
    let parent = parent.first().await.unwrap().unwrap();
    assert_eq!(parent.id, 1);
    assert!(parent.related(NUMBERED_PROFILE).unwrap().is_some());
    let rows = profiles.find().contain(NUMBERED_NODE).all().await.unwrap();
    assert_eq!(
        rows[0].related(NUMBERED_NODE).unwrap().as_ref().unwrap().id,
        1
    );
}

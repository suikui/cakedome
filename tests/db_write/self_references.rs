//! A foreign key to its own table: a row that refers to itself, whoever gives the value.

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::policy::Action;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, EntityTrait, QueryOrder,
    QuerySelect,
};

use crate::common::registry;
use crate::database_values::refusal;
use crate::entity_macro::entity;
use crate::support::{db, in_transaction, system_context};

entity!(nodes, "nodes", {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    pub active: bool,
});

/// `row_access` hides the name "hidden".
struct Nodes;

impl Nodes {
    const PARENT: BelongsToOf<Self, Self> = BelongsToOf::new("parent", nodes::Column::ParentId);
    const CHILDREN: HasManyOf<Self, Self> = HasManyOf::new("children", nodes::Column::ParentId);
}

#[async_trait]
impl Dome for Nodes {
    type Entity = nodes::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, nodes::Entity>) -> DomeConfig<'_, nodes::Entity> {
        e.soft_deleted_when_false(nodes::Column::Active)
            .association(Self::PARENT)
            .association(Self::CHILDREN)
    }

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all().add(nodes::Column::Name.ne("hidden")))
    }
}

/// `parent_id` is what follows its type in the declaration of the column.
async fn create_nodes(db: &DatabaseConnection, parent_id: &str) {
    for sql in [
        "DROP TABLE IF EXISTS nodes",
        &format!(
            "CREATE TABLE nodes (id BIGINT PRIMARY KEY, parent_id BIGINT {parent_id}, \
             name VARCHAR(20) NOT NULL, active BOOLEAN NOT NULL)"
        ),
    ] {
        db.execute_unprepared(sql).await.unwrap();
    }
}

fn context(db: &DatabaseConnection) -> Context {
    let mut r = registry();
    r.add(Nodes);
    r.verify();
    system_context(db, r)
}

fn node(id: i64, name: &str) -> nodes::ActiveModel {
    nodes::ActiveModel {
        id: Set(id),
        parent_id: NotSet,
        name: Set(name.to_string()),
        active: NotSet,
    }
}

fn invalid(field: &str) -> (String, &'static str) {
    (field.to_string(), "invalid_ref")
}

async fn ids(db: &DatabaseConnection) -> Vec<i64> {
    let nodes = nodes::Entity::find().order_by_asc(nodes::Column::Id);
    let ids = nodes.select_only().column(nodes::Column::Id);
    ids.into_tuple().all(db).await.unwrap()
}

/// A given one is checked before the row is there, and one that the database gives after it.
#[tokio::test]
async fn a_new_row_can_refer_to_itself_only_by_a_value_of_the_database() {
    let db = db().await;
    let given = nodes::ActiveModel {
        parent_id: Set(Some(10)),
        ..node(10, "node")
    };
    let default = "DEFAULT 10";
    let own_id = "GENERATED ALWAYS AS (id) STORED";
    let next_id = "GENERATED ALWAYS AS (id + 1) STORED";
    // The rows left without a transaction.
    for (parent_id, new, is_ok, left) in [
        ("", given, false, vec![]),
        (default, node(10, "node"), true, vec![10]),
        (default, node(11, "node"), false, vec![11]),
        (default, node(10, "hidden"), false, vec![10]),
        (own_id, node(10, "node"), true, vec![10]),
        (own_id, node(10, "hidden"), false, vec![10]),
        (next_id, node(10, "node"), false, vec![10]),
    ] {
        let case = format!("{new:?} with {parent_id:?}");
        for has_transaction in [false, true] {
            create_nodes(&db, parent_id).await;
            let ctx = context(&db);
            let result = if has_transaction {
                in_transaction(&ctx, async |tx| {
                    tx.repo::<Nodes>().insert(new.clone()).await
                })
                .await
            } else {
                ctx.repo::<Nodes>().insert(new.clone()).await
            };
            if is_ok {
                assert_eq!(result.unwrap().parent_id, Some(10), "{case}");
            } else {
                assert_eq!(refusal(result.unwrap_err()), invalid("parent_id"), "{case}");
            }
            let rolled_back = has_transaction && !is_ok;
            let expected = if rolled_back { vec![] } else { left.clone() };
            assert_eq!(
                ids(&db).await,
                expected,
                "{case}, in a transaction: {has_transaction}"
            );
        }
    }
}

/// 10 refers to itself, and 11 to 10. 12 refers to none.
async fn insert_nodes(db: &DatabaseConnection) {
    create_nodes(db, "").await;
    let sql = "INSERT INTO nodes (id, parent_id, name, active) VALUES \
               (10, 10, 'node', TRUE), (11, 10, 'node', TRUE), (12, NULL, 'node', TRUE), \
               (13, NULL, 'hidden', TRUE), (14, NULL, 'node', FALSE)";
    db.execute_unprepared(sql).await.unwrap();
}

async fn node_of(db: &DatabaseConnection, id: i64) -> nodes::Model {
    let node = nodes::Entity::find_by_id(id).one(db).await;
    node.unwrap().unwrap()
}

fn to(parent: i64) -> nodes::ActiveModel {
    nodes::ActiveModel {
        parent_id: Set(Some(parent)),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_row_can_be_changed_to_refer_to_itself_or_to_its_child() {
    let db = db().await;
    let ctx = context(&db);
    let repo = ctx.repo::<Nodes>();

    insert_nodes(&db).await;
    repo.update(12, to(12)).await.unwrap();
    assert_eq!(node_of(&db, 12).await.parent_id, Some(12));
    repo.belongs_to(Nodes::PARENT, 11).select(11).await.unwrap();
    assert_eq!(node_of(&db, 11).await.parent_id, Some(11));
    insert_nodes(&db).await;
    repo.update(10, to(11)).await.unwrap();
    assert_eq!(node_of(&db, 10).await.parent_id, Some(11));

    for (parent, what) in [(13, "hidden"), (14, "deleted"), (99, "missing")] {
        insert_nodes(&db).await;
        let result = repo.update(12, to(parent)).await;
        assert_eq!(refusal(result.unwrap_err()), invalid("parent_id"), "{what}");
        let result = repo.belongs_to(Nodes::PARENT, 12).select(parent).await;
        assert_eq!(refusal(result.unwrap_err()), invalid("parent"), "{what}");
        assert_eq!(node_of(&db, 12).await.parent_id, None, "{what}");
    }
}

#[tokio::test]
async fn a_row_that_refers_to_itself_is_written_like_any_other() {
    let db = db().await;
    let ctx = context(&db);
    let repo = ctx.repo::<Nodes>();
    let children = repo.has_many(Nodes::CHILDREN, 10);
    let renamed = || nodes::ActiveModel {
        name: Set("renamed".to_string()),
        ..Default::default()
    };

    insert_nodes(&db).await;
    repo.update(10, renamed()).await.unwrap();
    assert_eq!(node_of(&db, 10).await.name, "renamed");
    repo.delete(10).await.unwrap();
    assert!(!node_of(&db, 10).await.active);
    // Its own reference, to a deleted row until now, is not checked again.
    repo.restore(10).await.unwrap();
    assert!(node_of(&db, 10).await.active);
    repo.belongs_to(Nodes::PARENT, 10).clear().await.unwrap();
    assert_eq!(node_of(&db, 10).await.parent_id, None);

    // It is one of its own children.
    insert_nodes(&db).await;
    children.update(10, renamed()).await.unwrap();
    assert_eq!(node_of(&db, 10).await.name, "renamed");
    children.nullify(10).await.unwrap();
    assert_eq!(node_of(&db, 10).await.parent_id, None);
    insert_nodes(&db).await;
    children.delete_all().await.unwrap();
    for (id, active) in [(10, false), (11, false), (12, true)] {
        assert_eq!(node_of(&db, id).await.active, active, "{id}");
    }
    repo.purge(10).await.unwrap();
    assert_eq!(ids(&db).await, [11, 12, 13, 14]);
}

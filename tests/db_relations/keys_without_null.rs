//! A foreign key whose column takes NULL and whose Rust type does not: the operations that clear it
//! refuse to, as for a column that is NOT NULL.

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, HasOneOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::Set;
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait};

use crate::common::registry;
use crate::entity_macro::entity;
use crate::relation_edit::codes;
use crate::support::{context, create_table, db, user};

entity!(tasks, "tasks", {
    #[sea_orm(primary_key)]
    pub id: i64,
    #[sea_orm(nullable)]
    pub parent_id: i64,
    pub next_id: Option<i64>,
});

struct Tasks;

impl Tasks {
    const PARENT: BelongsToOf<Self, Self> = BelongsToOf::new("parent", tasks::Column::ParentId);
    const CHILDREN: HasManyOf<Self, Self> = HasManyOf::new("children", tasks::Column::ParentId);
    const CHILD: HasOneOf<Self, Self> = HasOneOf::new("child", tasks::Column::ParentId);
    const NEXT: BelongsToOf<Self, Self> = BelongsToOf::new("next", tasks::Column::NextId);
    const EARLIER: HasManyOf<Self, Self> = HasManyOf::new("earlier", tasks::Column::NextId);
    const PREVIOUS: HasOneOf<Self, Self> = HasOneOf::new("previous", tasks::Column::NextId);
}

impl Dome for Tasks {
    type Entity = tasks::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, tasks::Entity>) -> DomeConfig<'_, tasks::Entity> {
        e.association(Self::PARENT)
            .association(Self::CHILDREN)
            .association(Self::CHILD)
            .association(Self::NEXT)
            .association(Self::EARLIER)
            .association(Self::PREVIOUS)
    }
}

fn context_of(db: &DatabaseConnection, permissions: &[&str]) -> Context {
    let mut r = registry();
    r.add(Tasks);
    r.verify();
    context(db, user(permissions), r)
}

async fn insert(db: &DatabaseConnection, parent_id: i64, next_id: Option<i64>) -> tasks::Model {
    let am = tasks::ActiveModel {
        parent_id: Set(parent_id),
        next_id: Set(next_id),
        ..Default::default()
    };
    am.insert(db).await.unwrap()
}

async fn task(db: &DatabaseConnection, id: i64) -> tasks::Model {
    let found = tasks::Entity::find_by_id(id).one(db).await.unwrap();
    found.unwrap()
}

/// Runs each operation that clears `parent_id` of `child`, a child of `parent`.
async fn clear_parent(
    ctx: &Context,
    parent: i64,
    child: i64,
) -> [(&'static str, Result<(), RepoError>); 3] {
    let repo = ctx.repo::<Tasks>();
    let cleared = repo.belongs_to(Tasks::PARENT, child).clear().await;
    [
        ("parent", cleared.map(drop)),
        (
            "children",
            repo.has_many(Tasks::CHILDREN, parent).nullify(child).await,
        ),
        ("child", repo.has_one(Tasks::CHILD, parent).nullify().await),
    ]
}

#[tokio::test]
async fn a_foreign_key_whose_rust_type_takes_no_null_is_required() {
    let db = db().await;
    create_table(&db, tasks::Entity).await;
    let parent = insert(&db, 0, None).await;
    let child = insert(&db, parent.id, Some(parent.id)).await;
    let ctx = context_of(&db, &["entity.*"]);

    for (name, res) in clear_parent(&ctx, parent.id, child.id).await {
        assert_eq!(codes(res), [(name.to_string(), "required")]);
        assert_eq!(task(&db, child.id).await, child, "{name}");
    }
}

#[tokio::test]
async fn the_permission_and_the_row_come_before_required() {
    let db = db().await;
    create_table(&db, tasks::Entity).await;
    let parent = insert(&db, 0, None).await;
    let child = insert(&db, parent.id, None).await;

    let stranger = context_of(&db, &[]);
    for (name, res) in clear_parent(&stranger, parent.id, child.id).await {
        assert!(matches!(res, Err(RepoError::Forbidden)), "{name}: {res:?}");
    }
    let ctx = context_of(&db, &["entity.*"]);
    let no_row = child.id + 1;
    for (name, res) in clear_parent(&ctx, no_row, no_row).await {
        assert!(matches!(res, Err(RepoError::NotFound)), "{name}: {res:?}");
    }
    assert_eq!(task(&db, child.id).await, child);
}

#[tokio::test]
async fn an_optional_foreign_key_of_the_same_table_is_cleared() {
    let db = db().await;
    create_table(&db, tasks::Entity).await;
    let next = insert(&db, 0, None).await;
    let ctx = context_of(&db, &["entity.*"]);
    let repo = ctx.repo::<Tasks>();

    let row = insert(&db, 0, Some(next.id)).await;
    let cleared = repo.belongs_to(Tasks::NEXT, row.id).clear().await.unwrap();
    assert_eq!(cleared.next_id, None);
    assert_eq!(task(&db, row.id).await, cleared);

    let row = insert(&db, 0, Some(next.id)).await;
    let earlier = repo.has_many(Tasks::EARLIER, next.id);
    earlier.nullify(row.id).await.unwrap();
    assert_eq!(task(&db, row.id).await.next_id, None);

    let row = insert(&db, 0, Some(next.id)).await;
    let previous = repo.has_one(Tasks::PREVIOUS, next.id);
    previous.nullify().await.unwrap();
    assert_eq!(task(&db, row.id).await.next_id, None);
}

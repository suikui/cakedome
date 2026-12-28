//! `i32` keys through the DB: rows, the four associations and reads that join on them.

use std::sync::{Arc, Mutex};

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, HasOneOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::key::RowId;
use cakedome::observer::{Change, ChangeObserver};
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use serde_json::json;

use crate::common::PlainDome;
use crate::support::{TestDb, create_table, db, system_context};

mod teams {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "teams")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub number: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod members {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "members")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub team_id: Option<i32>,
        pub team_number: Option<i32>,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod badges {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "badges")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: i32,
        pub member_id: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod member_teams {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "member_teams")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub member_id: i32,
        pub team_id: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

type Badges = PlainDome<badges::Entity>;
type MemberTeams = PlainDome<member_teams::Entity>;

struct Teams;

impl Teams {
    const MEMBERS: HasManyOf<Self, Members> = HasManyOf::new("members", members::Column::TeamId);
}

impl Dome for Teams {
    type Entity = teams::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, teams::Entity>) -> DomeConfig<'_, teams::Entity> {
        e.association(Self::MEMBERS)
    }
}

struct Members;

impl Members {
    const TEAM: BelongsToOf<Self, Teams> = BelongsToOf::new("team", members::Column::TeamId);
    const NUMBERED: BelongsToOf<Self, Teams, i32> =
        BelongsToOf::new("numbered", members::Column::TeamNumber)
            .binding_key::<i32>(teams::Column::Number);
    const BADGE: HasOneOf<Self, Badges> = HasOneOf::new("badge", badges::Column::MemberId);
    const TEAMS: ManyToManyOf<Self, MemberTeams, Teams> = ManyToManyOf::new(
        "teams",
        member_teams::Column::MemberId,
        member_teams::Column::TeamId,
    );
}

impl Dome for Members {
    type Entity = members::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, members::Entity>) -> DomeConfig<'_, members::Entity> {
        e.association(Self::TEAM)
            .association(Self::NUMBERED)
            .association(Self::BADGE)
            .association(Self::TEAMS)
    }
}

#[derive(Clone, Default)]
struct Ids(Arc<Mutex<Vec<RowId>>>);

#[async_trait]
impl ChangeObserver for Ids {
    fn name(&self) -> &'static str {
        "ids"
    }

    async fn on_change(&self, _ctx: &Context, change: &Change<'_>) -> Result<(), RepoError> {
        self.0.lock().unwrap().push(change.id.clone());
        Ok(())
    }
}

async fn setup() -> (TestDb, Context, Ids) {
    let db = db().await;
    create_table(&db, teams::Entity).await;
    create_table(&db, members::Entity).await;
    create_table(&db, badges::Entity).await;
    create_table(&db, member_teams::Entity).await;
    let ids = Ids::default();
    let mut r = Registry::new();
    r.add(Teams);
    r.add(Members);
    r.add(Badges::new()).unique([badges::Column::Id]);
    r.add(MemberTeams::new());
    r.observe(ids.clone());
    r.verify();
    let ctx = system_context(&db, r);
    (db, ctx, ids)
}

async fn team(ctx: &Context, number: i32) -> i32 {
    let am = teams::ActiveModel {
        number: Set(number),
        ..Default::default()
    };
    ctx.repo::<Teams>().insert(am).await.unwrap().id
}

fn member(name: &str) -> members::ActiveModel {
    members::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_row_is_inserted_read_updated_and_deleted_by_its_key() {
    let (_db, ctx, ids) = setup().await;
    let repo = ctx.repo::<Members>();
    let saved = repo.insert(member("a")).await.unwrap();
    assert_eq!(repo.get(saved.id).await.unwrap(), saved);

    let updated = repo.update(saved.id, member("b")).await.unwrap();
    assert_eq!((updated.id, updated.name.as_str()), (saved.id, "b"));
    let json = repo.to_json_one(&updated.into()).await.unwrap();
    assert_eq!(json["id"], json!(saved.id));

    repo.delete(saved.id).await.unwrap();
    let read = repo.get(saved.id).await;
    assert!(matches!(read, Err(RepoError::NotFound)), "{read:?}");
    assert_eq!(*ids.0.lock().unwrap(), vec![RowId::Int32(saved.id); 3]);
}

#[tokio::test]
async fn an_assigned_key_is_required_and_unique() {
    let (_db, ctx, _ids) = setup().await;
    let repo = ctx.repo::<Badges>();
    let badge = |id| badges::ActiveModel {
        id,
        member_id: Set(1),
    };
    let saved = repo.insert(badge(Set(7))).await.unwrap();
    assert_eq!(repo.get(7).await.unwrap(), saved);
    for (id, code) in [(NotSet, "required"), (Set(7), "unique")] {
        match repo.insert(badge(id)).await {
            Err(RepoError::Validation(errors)) => assert_eq!(errors.0["id"][0].code, code),
            other => panic!("expected {code}: {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_belongs_to_is_checked_read_and_changed() {
    let (_db, ctx, _ids) = setup().await;
    let repo = ctx.repo::<Members>();
    let (first, second) = (team(&ctx, 10).await, team(&ctx, 20).await);

    for (am, field) in [
        (
            members::ActiveModel {
                team_id: Set(Some(second + 100)),
                ..member("a")
            },
            "team_id",
        ),
        (
            members::ActiveModel {
                team_number: Set(Some(30)),
                ..member("a")
            },
            "team_number",
        ),
    ] {
        match repo.insert(am).await {
            Err(RepoError::Validation(errors)) => {
                assert_eq!(errors.0[field][0].code, "invalid_ref");
            }
            other => panic!("expected invalid_ref of {field}: {other:?}"),
        }
    }

    let am = members::ActiveModel {
        team_id: Set(Some(first)),
        team_number: Set(Some(10)),
        ..member("a")
    };
    let id = repo.insert(am).await.unwrap().id;
    repo.belongs_to(Members::TEAM, id)
        .select(second)
        .await
        .unwrap();
    let row = repo
        .find()
        .contain(Members::TEAM)
        .contain(Members::NUMBERED)
        .has(Members::TEAM)
        .first()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.related(Members::TEAM).unwrap().unwrap().id, second);
    assert_eq!(row.related(Members::NUMBERED).unwrap().unwrap().id, first);
}

#[tokio::test]
async fn children_are_saved_counted_and_contained() {
    let (_db, ctx, _ids) = setup().await;
    let (full, empty) = (team(&ctx, 1).await, team(&ctx, 2).await);
    let repo = ctx.repo::<Teams>();
    let members_of = repo.has_many(Teams::MEMBERS, full);
    let a = members_of.insert(member("a")).await.unwrap().id;
    let b = members_of.insert(member("b")).await.unwrap().id;
    members_of.update(a, member("a2")).await.unwrap();

    let rows = repo
        .find()
        .contain(Teams::MEMBERS)
        .with_count(Teams::MEMBERS)
        .with_exists(Teams::MEMBERS)
        .all()
        .await
        .unwrap();
    let read: Vec<(i32, Vec<i32>, u64, bool)> = rows
        .iter()
        .map(|row| {
            let members = row.related(Teams::MEMBERS).unwrap();
            (
                row.id,
                members.iter().map(|member| member.id).collect(),
                row.count(Teams::MEMBERS).unwrap(),
                row.exists(Teams::MEMBERS).unwrap(),
            )
        })
        .collect();
    assert_eq!(
        read,
        [(full, vec![a, b], 2, true), (empty, vec![], 0, false)]
    );

    members_of.nullify(a).await.unwrap();
    members_of.delete_all().await.unwrap();
    let left = ctx.repo::<Members>().find().all().await.unwrap();
    assert_eq!(left.iter().map(|m| m.id).collect::<Vec<_>>(), [a]);
}

#[tokio::test]
async fn a_has_one_is_saved_and_contained() {
    let (_db, ctx, _ids) = setup().await;
    let repo = ctx.repo::<Members>();
    let id = repo.insert(member("a")).await.unwrap().id;
    let badge = badges::ActiveModel {
        id: Set(5),
        ..Default::default()
    };
    repo.has_one(Members::BADGE, id)
        .insert(badge)
        .await
        .unwrap();
    let row = repo.find().contain(Members::BADGE).first().await.unwrap();
    let row = row.unwrap();
    let badge = row.related(Members::BADGE).unwrap().unwrap();
    assert_eq!((badge.id, badge.member_id), (5, id));
}

#[tokio::test]
async fn a_many_to_many_is_attached_synced_and_contained() {
    let (_db, ctx, _ids) = setup().await;
    let repo = ctx.repo::<Members>();
    let id = repo.insert(member("a")).await.unwrap().id;
    let mut teams = Vec::new();
    for number in 1..=3 {
        teams.push(team(&ctx, number).await);
    }
    let handle = repo.belongs_to_many(Members::TEAMS, id);
    handle.attach(vec![teams[0], teams[1]]).await.unwrap();
    handle.sync(vec![teams[1], teams[2]]).await.unwrap();

    let refused = handle.attach(vec![teams[2] + 100]).await;
    assert!(
        matches!(refused, Err(RepoError::IndexedValidation { .. })),
        "{refused:?}"
    );
    let row = repo
        .find()
        .contain(Members::TEAMS)
        .has(Members::TEAMS)
        .first()
        .await
        .unwrap()
        .unwrap();
    let linked = row.related(Members::TEAMS).unwrap();
    let linked: Vec<i32> = linked.iter().map(|team| team.id).collect();
    assert_eq!(linked, teams[1..]);
}

#[tokio::test]
async fn pages_follow_the_key() {
    let (_db, ctx, _ids) = setup().await;
    let mut inserted = Vec::new();
    for number in 0..5 {
        inserted.push(team(&ctx, number).await);
    }
    let mut chunks = ctx.repo::<Teams>().find().chunk_by_id(2).unwrap();
    let mut read = Vec::new();
    while let Some(page) = chunks.next_page().await.unwrap() {
        read.extend(page.iter().map(|team| team.id));
    }
    assert_eq!(read, inserted);
}

//! `u32` and `u64` keys through the DB, as in the tables of Laravel, whose `id()` is a
//! `BIGINT UNSIGNED`: rows, associations and reads that join on them.

macro_rules! unsigned_keys {
    ($module:ident, $key:ident, $row_id:ident, $databases:expr) => {
        mod $module {
            use cakedome::Context;
            use cakedome::association::{BelongsToOf, HasManyOf, HasOneOf, ManyToManyOf};
            use cakedome::dome::{Dome, DomeConfig};
            use cakedome::key::RowId;
            use cakedome::registry::Registry;
            use cakedome::repo::RepoError;
            use sea_orm::DbBackend;
            use sea_orm::Set;
            use serde_json::json;

            use crate::backend::runs_on;
            use crate::common::{PlainDome, columns};
            use crate::support::{TestDb, create_table, db, system_context};

            mod teams {
                use sea_orm::entity::prelude::*;
                use serde::{Deserialize, Serialize};

                #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
                #[sea_orm(table_name = "teams")]
                pub struct Model {
                    #[sea_orm(primary_key)]
                    pub id: $key,
                    pub number: $key,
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
                    pub id: $key,
                    pub team_id: Option<$key>,
                    pub team_number: Option<$key>,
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
                    pub id: $key,
                    pub member_id: $key,
                    pub team_id: $key,
                }

                #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
                pub enum Relation {}

                impl ActiveModelBehavior for ActiveModel {}
            }

            type MemberTeams = PlainDome<member_teams::Entity>;

            struct Teams;

            impl Teams {
                const MEMBERS: HasManyOf<Self, Members> =
                    HasManyOf::new("members", members::Column::TeamId);
                const CAPTAIN: HasOneOf<Self, Members, $key> =
                    HasOneOf::new("captain", members::Column::TeamNumber)
                        .binding_key::<$key>(teams::Column::Number);
            }

            impl Dome for Teams {
                type Entity = teams::Entity;

                crate::common::can_by_user!();

                fn initialize(e: DomeConfig<'_, teams::Entity>) -> DomeConfig<'_, teams::Entity> {
                    e.association(Self::MEMBERS).association(Self::CAPTAIN)
                }
            }

            struct Members;

            impl Members {
                const TEAM: BelongsToOf<Self, Teams> =
                    BelongsToOf::new("team", members::Column::TeamId);
                const TEAMS: ManyToManyOf<Self, MemberTeams, Teams> = ManyToManyOf::new(
                    "teams",
                    member_teams::Column::MemberId,
                    member_teams::Column::TeamId,
                );
            }

            impl Dome for Members {
                type Entity = members::Entity;

                crate::common::can_by_user!();

                fn initialize(
                    e: DomeConfig<'_, members::Entity>,
                ) -> DomeConfig<'_, members::Entity> {
                    e.association(Self::TEAM).association(Self::TEAMS)
                }
            }

            async fn setup() -> Option<(TestDb, Context)> {
                if !runs_on($databases) {
                    return None;
                }
                let db = db().await;
                create_table(&db, teams::Entity).await;
                create_table(&db, members::Entity).await;
                create_table(&db, member_teams::Entity).await;
                let mut r = Registry::new();
                r.add(Teams);
                r.add(Members);
                r.add(MemberTeams::new());
                r.verify();
                let ctx = system_context(&db, r);
                Some((db, ctx))
            }

            async fn team(ctx: &Context, number: $key) -> $key {
                let am = teams::ActiveModel {
                    number: Set(number),
                    ..Default::default()
                };
                ctx.repo::<Teams>().insert(am).await.unwrap().id
            }

            #[tokio::test]
            async fn a_row_is_inserted_read_updated_and_deleted_by_its_key() {
                let Some((_db, ctx)) = setup().await else {
                    return;
                };
                let repo = ctx.repo::<Teams>();
                let id = team(&ctx, $key::MAX).await;
                let row = repo.get(id).await.unwrap();
                assert_eq!(row.number, $key::MAX);
                assert_eq!(RowId::from(row.id), RowId::$row_id(id));

                let changes = columns(json!({"number": 1}));
                let am = repo.patch(Some(id), &changes).await.unwrap();
                let row = repo.update(id, am).await.unwrap();
                let json = repo.to_json_one(&row.into()).await.unwrap();
                assert_eq!(json, json!({"id": id, "number": 1}));

                repo.delete(id).await.unwrap();
                let read = repo.get(id).await;
                assert!(matches!(read, Err(RepoError::NotFound)), "{read:?}");
            }

            #[tokio::test]
            async fn the_associations_join_on_the_keys() {
                let Some((_db, ctx)) = setup().await else {
                    return;
                };
                let (full, empty) = (team(&ctx, 10).await, team(&ctx, 20).await);
                let repo = ctx.repo::<Teams>();
                let captain = members::ActiveModel {
                    team_number: Set(Some(10)),
                    ..Default::default()
                };
                let members_of = repo.has_many(Teams::MEMBERS, full);
                let a = members_of.insert(captain).await.unwrap().id;
                let b = members_of.insert(Default::default()).await.unwrap().id;

                let rows = repo
                    .find()
                    .contain(Teams::MEMBERS)
                    .contain(Teams::CAPTAIN)
                    .with_count(Teams::MEMBERS)
                    .all()
                    .await
                    .unwrap();
                let read: Vec<($key, Vec<$key>, Option<$key>, u64)> = rows
                    .iter()
                    .map(|row| {
                        let members = row.related(Teams::MEMBERS).unwrap();
                        (
                            row.id,
                            members.iter().map(|member| member.id).collect(),
                            row.related(Teams::CAPTAIN).unwrap().map(|one| one.id),
                            row.count(Teams::MEMBERS).unwrap(),
                        )
                    })
                    .collect();
                assert_eq!(
                    read,
                    [(full, vec![a, b], Some(a), 2), (empty, vec![], None, 0)]
                );

                let missing = members::ActiveModel {
                    team_id: Set(Some(empty + 100)),
                    ..Default::default()
                };
                match ctx.repo::<Members>().insert(missing).await {
                    Err(RepoError::Validation(errors)) => {
                        assert_eq!(errors.0["team_id"][0].code, "invalid_ref");
                    }
                    other => panic!("expected invalid_ref: {other:?}"),
                }
            }

            #[tokio::test]
            async fn a_many_to_many_is_synced_and_contained() {
                let Some((_db, ctx)) = setup().await else {
                    return;
                };
                let repo = ctx.repo::<Members>();
                let id = repo.insert(Default::default()).await.unwrap().id;
                let mut teams = Vec::new();
                for number in 1..=3 {
                    teams.push(team(&ctx, number).await);
                }
                let handle = repo.belongs_to_many(Members::TEAMS, id);
                handle.attach(vec![teams[0], teams[1]]).await.unwrap();
                handle.sync(vec![teams[1], teams[2]]).await.unwrap();

                let found = repo.find().contain(Members::TEAMS).contain(Members::TEAM);
                let row = found.has(Members::TEAMS).first().await.unwrap().unwrap();
                assert!(row.related(Members::TEAM).unwrap().is_none());
                let linked = row.related(Members::TEAMS).unwrap();
                let linked: Vec<$key> = linked.iter().map(|team| team.id).collect();
                assert_eq!(linked, teams[1..]);
            }

            #[tokio::test]
            async fn pages_follow_the_key() {
                let Some((_db, ctx)) = setup().await else {
                    return;
                };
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
        }
    };
}

// SeaORM reads a `u64` only on MySQL, and PostgreSQL has no unsigned integers.
unsigned_keys!(
    u32_keys,
    u32,
    Uint32,
    &[DbBackend::Sqlite, DbBackend::MySql]
);
unsigned_keys!(u64_keys, u64, Uint, &[DbBackend::MySql]);

use cakedome::Context;
use cakedome::association::ManyToManyOf;
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::policy::{Action, ColumnAccess};
use cakedome::registry::Registry;
use cakedome::repo::RepoError;
use cakedome::validate::ValidationInput;
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ColumnTrait, Condition, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder};

use super::members;
use crate::relation_edit::writes;
use crate::support::{
    Log, TestDb, create_table, db, in_transaction, indexed, record_sql, system_context,
};

mod projects {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "jv_projects")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: i64,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

mod users {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "jv_users")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: i64,
        pub is_active: bool,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

struct Projects;

impl Projects {
    const MEMBERS: ManyToManyOf<Self, Members, Users> = ManyToManyOf::new(
        "members",
        members::Column::ProjectId,
        members::Column::UserId,
    );
}

impl Dome for Projects {
    type Entity = projects::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, projects::Entity>) -> DomeConfig<'_, projects::Entity> {
        e.association(Self::MEMBERS)
    }
}

struct Users;

impl Dome for Users {
    type Entity = users::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, users::Entity>) -> DomeConfig<'_, users::Entity> {
        e.soft_deleted_when_false(users::Column::IsActive)
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Limits {
    /// The caller may add members and not change them.
    pub(super) add_only: bool,
    /// The caller may not write `role`.
    pub(super) read_only_role: bool,
}

/// The members, of which no one changes an "owner". There is no role "unknown". Adding a "mover"
/// moves TANAKA to `OTHER_PROJECT`, and adding a "swapper" puts ITO in the place of TANAKA.
struct Members {
    limits: Limits,
    /// The calls of the hooks.
    log: Log,
}

#[async_trait]
impl Dome for Members {
    type Entity = members::Entity;

    async fn can(&self, _ctx: &Context, action: Action) -> Result<bool, RepoError> {
        Ok(!(self.limits.add_only && action == Action::Edit))
    }

    async fn row_access(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::Edit => Condition::all().add(members::Column::Role.ne("owner")),
            _ => Condition::all(),
        })
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<members::Entity>, RepoError> {
        let all = ColumnAccess::all();
        Ok(if self.limits.read_only_role {
            all.read_only(members::Column::Role)
        } else {
            all
        })
    }

    async fn before_save(
        &self,
        ctx: &Context,
        am: &mut members::ActiveModel,
        mode: WriteMode,
        before: Option<&members::Model>,
    ) -> Result<(), RepoError> {
        let user = before.map_or_else(|| am.user_id.clone().unwrap(), |row| row.user_id);
        self.log.push(match mode {
            WriteMode::Add => format!("add {user}"),
            WriteMode::Edit => format!("edit {user}"),
        });
        let moved = match am.role.try_as_ref().map(String::as_str) {
            Some("mover") => Some((members::Column::ProjectId, OTHER_PROJECT)),
            Some("swapper") => Some((members::Column::UserId, ITO)),
            _ => None,
        };
        if let Some((column, value)) = moved {
            members::Entity::update_many()
                .col_expr(column, value.into())
                .filter(members::Column::UserId.eq(TANAKA))
                .exec(&ctx.conn())
                .await?;
        }
        Ok(())
    }

    async fn validate(
        &self,
        input: &ValidationInput<'_, members::Entity>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        if input.after.role == Set("unknown".to_string()) {
            errors.add("role", "unknown_role", "There is no such role");
        }
        Ok(())
    }

    async fn before_delete(&self, _ctx: &Context, row: &members::Model) -> Result<(), RepoError> {
        self.log.push(format!("delete {}", row.user_id));
        Ok(())
    }
}

pub(super) const PROJECT: i64 = 1;
const OTHER_PROJECT: i64 = 2;
pub(super) const SATO: i64 = 11;
pub(super) const SUZUKI: i64 = 12;
pub(super) const TANAKA: i64 = 13;
const ITO: i64 = 14;
/// Soft-deleted.
const RETIRED: i64 = 15;
const NO_USER: i64 = 99;

pub(super) type Row = (i64, String, Option<String>);

fn row(user: i64, role: &str, note: Option<&str>) -> Row {
    (user, role.to_string(), note.map(str::to_string))
}

/// The members that `setup` gives `PROJECT`.
pub(super) fn first_rows() -> [Row; 2] {
    [row(SATO, "staff", Some("memo")), row(TANAKA, "staff", None)]
}

pub(super) fn member(role: &str) -> members::ActiveModel {
    members::ActiveModel {
        role: Set(role.to_string()),
        ..Default::default()
    }
}

fn unchanged() -> members::ActiveModel {
    Default::default()
}

pub(super) async fn insert_member(
    db: &DatabaseConnection,
    project: i64,
    user: i64,
    role: &str,
    note: Option<&str>,
) {
    let row = members::ActiveModel {
        project_id: Set(project),
        user_id: Set(user),
        note: Set(note.map(str::to_string)),
        ..member(role)
    };
    let insert = members::Entity::insert(row);
    insert.exec_without_returning(db).await.unwrap();
}

/// `PROJECT` with two members, one of whom is in `OTHER_PROJECT` as well.
pub(super) async fn setup(limits: Limits) -> (TestDb, Context, Log) {
    let db = db().await;
    create_table(&db, projects::Entity).await;
    create_table(&db, users::Entity).await;
    create_table(&db, members::Entity).await;
    for id in [PROJECT, OTHER_PROJECT] {
        let project = projects::ActiveModel { id: Set(id) };
        projects::Entity::insert(project).exec(&*db).await.unwrap();
    }
    for id in [SATO, SUZUKI, TANAKA, ITO, RETIRED] {
        let user = users::ActiveModel {
            id: Set(id),
            is_active: Set(id != RETIRED),
        };
        users::Entity::insert(user).exec(&*db).await.unwrap();
    }
    for (user, role, note) in first_rows() {
        insert_member(&db, PROJECT, user, &role, note.as_deref()).await;
    }
    insert_member(&db, OTHER_PROJECT, SATO, "staff", None).await;
    let (ctx, log) = context_with(&db, limits);
    (db, ctx, log)
}

fn context_with(db: &DatabaseConnection, limits: Limits) -> (Context, Log) {
    let log = Log::default();
    let mut r = Registry::new();
    r.add(Projects);
    r.add(Users);
    r.add(Members {
        limits,
        log: log.clone(),
    });
    r.verify();
    (system_context(db, r), log)
}

/// `sync_with`, or else `attach_with`, on `PROJECT`.
pub(super) async fn give(
    ctx: &Context,
    sync: bool,
    pairs: Vec<(i64, members::ActiveModel)>,
) -> Result<(), RepoError> {
    let members = ctx
        .repo::<Projects>()
        .belongs_to_many(Projects::MEMBERS, PROJECT);
    if sync {
        members.sync_with(pairs).await
    } else {
        members.attach_with(pairs).await
    }
}

/// By user, and for one user in the order they were added.
pub(super) async fn rows_of(db: &DatabaseConnection, project: i64) -> Vec<Row> {
    let mut find = members::Entity::find()
        .filter(members::Column::ProjectId.eq(project))
        .order_by_asc(members::Column::UserId);
    for key in <members::PrimaryKey as sea_orm::Iterable>::iter() {
        find = find.order_by_asc(sea_orm::PrimaryKeyToColumn::into_column(key));
    }
    let rows = find.all(db).await.unwrap();
    rows.into_iter()
        .map(|row| (row.user_id, row.role, row.note))
        .collect()
}

#[allow(dead_code)]
pub(super) async fn raw_member(db: &DatabaseConnection, user: i64) -> members::Model {
    let row = members::Entity::find()
        .filter(members::Column::ProjectId.eq(PROJECT))
        .filter(members::Column::UserId.eq(user));
    row.one(db).await.unwrap().unwrap()
}

fn at(
    errors: &[(usize, Option<&str>, &'static str)],
) -> (&'static str, crate::support::InputErrors) {
    let errors = errors
        .iter()
        .map(|(index, field, code)| (*index, field.map(str::to_string), *code));
    ("members", errors.collect())
}

#[tokio::test]
async fn new_pairs_take_their_values_and_others_change_only_in_the_columns_given() {
    for sync in [false, true] {
        let (db, ctx, log) = setup(Limits::default()).await;
        let part_time = members::ActiveModel {
            note: Set(Some("part time".to_string())),
            ..member("staff")
        };
        let given = vec![
            (SUZUKI, member("leader")),
            (SATO, member("leader")),
            (ITO, part_time),
        ];

        give(&ctx, sync, given).await.unwrap();

        let mut expected = vec![
            row(SATO, "leader", Some("memo")),
            row(SUZUKI, "leader", None),
            row(TANAKA, "staff", None),
            row(ITO, "staff", Some("part time")),
        ];
        let mut calls = vec!["add 12", "edit 11", "add 14"];
        if sync {
            expected.remove(2);
            calls.insert(0, "delete 13");
        }
        assert_eq!(rows_of(&db, PROJECT).await, expected);
        assert_eq!(log.take(), calls);
        let others = rows_of(&db, OTHER_PROJECT).await;
        assert_eq!(others, [row(SATO, "staff", None)]);
    }
}

#[tokio::test]
async fn a_pair_without_a_value_that_differs_is_not_written() {
    let (mut db, _, _) = setup(Limits::default()).await;
    let sql = record_sql(&mut db);
    let (ctx, log) = context_with(&db, Limits::default());
    let (adder, adder_log) = context_with(
        &db,
        Limits {
            add_only: true,
            ..Default::default()
        },
    );
    let keys_only = || members::ActiveModel {
        project_id: Set(PROJECT),
        user_id: Set(SATO),
        ..Default::default()
    };
    for sync in [false, true] {
        let same = vec![(SATO, member("staff")), (TANAKA, unchanged())];
        give(&ctx, sync, same).await.unwrap();
        // There is nothing to change, so it needs no permission to change.
        let none = vec![(SATO, keys_only()), (TANAKA, unchanged())];
        give(&adder, sync, none).await.unwrap();
        // As in `update_join`, the value given needs it even if it is equal.
        let same = vec![(SATO, member("staff")), (TANAKA, unchanged())];
        let refused = give(&adder, sync, same).await;
        assert!(matches!(refused, Err(RepoError::Forbidden)), "{refused:?}");
    }
    assert!(writes(&sql.take()).is_empty());
    assert!(log.take().is_empty() && adder_log.take().is_empty());
    assert_eq!(rows_of(&db, PROJECT).await, first_rows());
}

#[tokio::test]
async fn a_target_given_twice_is_refused_before_a_row_is_written() {
    let (db, ctx, log) = setup(Limits::default()).await;
    for sync in [false, true] {
        let given = vec![
            (SATO, member("leader")),
            (NO_USER, member("staff")),
            (SUZUKI, member("staff")),
            (SATO, member("leader")),
            (NO_USER, member("staff")),
            (SUZUKI, member("leader")),
        ];
        let refused = indexed(give(&ctx, sync, given).await);
        let expected = at(&[
            (1, None, "invalid_ref"),
            (3, None, "duplicate"),
            (4, None, "duplicate"),
            (5, None, "duplicate"),
        ]);
        assert_eq!(refused, expected);

        let without_values = vec![(SATO, unchanged()), (SATO, unchanged())];
        let refused = indexed(give(&ctx, sync, without_values).await);
        assert_eq!(refused, at(&[(1, None, "duplicate")]));
    }
    assert!(log.take().is_empty());
    assert_eq!(rows_of(&db, PROJECT).await, first_rows());
}

#[tokio::test]
async fn an_error_of_a_row_has_its_position_and_column() {
    for (sync, undoes) in [(false, false), (false, true), (true, false), (true, true)] {
        let (db, ctx, _) = setup(Limits::default()).await;
        let given = vec![
            (SUZUKI, member("staff")),
            (SATO, member("unknown")),
            (ITO, member("unknown")),
        ];
        let refused = if undoes {
            in_transaction(&ctx, async |tx| give(tx, sync, given).await).await
        } else {
            give(&ctx, sync, given).await
        };
        let refused = indexed(refused);
        let expected = at(&[
            (1, Some("role"), "unknown_role"),
            (2, Some("role"), "unknown_role"),
        ]);
        assert_eq!(refused, expected);
        // Only the rows without an error are written, and `sync` has removed the pair left out.
        let [sato, tanaka] = first_rows();
        let suzuki = row(SUZUKI, "staff", None);
        let kept = match (undoes, sync) {
            (true, _) => vec![sato, tanaka],
            (false, false) => vec![sato, suzuki, tanaka],
            (false, true) => vec![sato, suzuki],
        };
        assert_eq!(rows_of(&db, PROJECT).await, kept, "sync: {sync}");
    }
}

#[tokio::test]
async fn the_two_keys_can_only_be_those_of_the_pair() {
    let (db, ctx, _) = setup(Limits::default()).await;
    let pair = |project, user| members::ActiveModel {
        project_id: Set(project),
        user_id: Set(user),
        ..member("leader")
    };
    let wrong = [
        (SATO, pair(OTHER_PROJECT, SATO), "project_id"),
        (SATO, pair(PROJECT, ITO), "user_id"),
        (SUZUKI, pair(OTHER_PROJECT, SUZUKI), "project_id"),
        (SUZUKI, pair(PROJECT, ITO), "user_id"),
    ];
    for (user, am, column) in wrong {
        for sync in [false, true] {
            let tx = ctx.begin().await.unwrap();
            let given = vec![(TANAKA, unchanged()), (user, am.clone())];
            let refused = give(&tx, sync, given).await;
            assert!(
                matches!(&refused, Err(RepoError::ManagedColumn(name)) if name == column),
                "{refused:?}"
            );
            tx.commit().await.unwrap();
        }
    }
    assert_eq!(rows_of(&db, PROJECT).await, first_rows());

    let given = vec![(SATO, pair(PROJECT, SATO)), (SUZUKI, pair(PROJECT, SUZUKI))];
    give(&ctx, true, given).await.unwrap();
    let expected = [
        row(SATO, "leader", Some("memo")),
        row(SUZUKI, "leader", None),
    ];
    assert_eq!(rows_of(&db, PROJECT).await, expected);
}

#[tokio::test]
async fn the_rows_are_written_with_the_permissions_of_the_join_dome() {
    let (db, ctx, _) = setup(Limits::default()).await;
    let (adder, _) = context_with(
        &db,
        Limits {
            add_only: true,
            ..Default::default()
        },
    );
    let (reader, _) = context_with(
        &db,
        Limits {
            read_only_role: true,
            ..Default::default()
        },
    );
    let noted = || members::ActiveModel {
        note: Set(Some("noted".to_string())),
        ..Default::default()
    };

    let mixed = vec![(ITO, member("staff")), (SATO, member("leader"))];
    let refused = in_transaction(&adder, async |tx| give(tx, false, mixed).await).await;
    assert!(matches!(refused, Err(RepoError::Forbidden)), "{refused:?}");
    for user in [SATO, ITO] {
        let refused = give(&reader, false, vec![(user, member("leader"))]).await;
        assert!(matches!(refused, Err(RepoError::Forbidden)), "{refused:?}");
    }
    assert_eq!(rows_of(&db, PROJECT).await, first_rows());

    let added = give(&adder, false, vec![(ITO, member("owner"))]).await;
    added.unwrap();
    give(&reader, false, vec![(SATO, noted())]).await.unwrap();
    let refused = give(&ctx, false, vec![(ITO, member("staff"))]).await;
    assert!(matches!(refused, Err(RepoError::NotFound)), "{refused:?}");
    let kept = give(&ctx, false, vec![(ITO, unchanged())]).await;
    kept.unwrap();
    let expected = [
        row(SATO, "staff", Some("noted")),
        row(TANAKA, "staff", None),
        row(ITO, "owner", None),
    ];
    assert_eq!(rows_of(&db, PROJECT).await, expected);
}

#[tokio::test]
async fn the_pair_of_a_deleted_target_takes_no_values() {
    let (db, ctx, _) = setup(Limits::default()).await;
    insert_member(&db, PROJECT, RETIRED, "staff", None).await;
    let retired = row(RETIRED, "staff", None);

    give(&ctx, false, vec![(RETIRED, unchanged())])
        .await
        .unwrap();
    for sync in [false, true] {
        let refused = give(&ctx, sync, vec![(RETIRED, member("leader"))]).await;
        assert_eq!(indexed(refused), at(&[(0, None, "invalid_ref")]));
    }
    // Like `sync`, which takes only the pairs of the association.
    let refused = give(&ctx, true, vec![(RETIRED, unchanged())]).await;
    assert_eq!(indexed(refused), at(&[(0, None, "invalid_ref")]));
    let [sato, tanaka] = first_rows();
    let all = [sato, tanaka, retired.clone()];
    assert_eq!(rows_of(&db, PROJECT).await, all);

    give(&ctx, true, vec![]).await.unwrap();
    assert_eq!(rows_of(&db, PROJECT).await, [retired]);
}

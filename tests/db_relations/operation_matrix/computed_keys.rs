//! The saves in which the database chooses a foreign key: computed from another column of the row, or
//! by its default when a hook takes back the value of the association. The caller never gives such a
//! key, so it is known only after the write.

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, HasOneOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::policy::Action;
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait,
    PaginatorTrait,
};

use super::error;
use crate::common::{PlainDome, registry};
use crate::entity_macro::entity;
use crate::support::{Log, create_table, db, in_transaction, system_context};

entity!(owners, "owners", {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
    pub active: bool,
    pub secret: bool,
});
entity!(tasks, "tasks", {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
    pub title: String,
    pub owner_source: Option<i64>,
    /// Computed from `owner_source`, or with a default.
    pub owner_id: Option<i64>,
});
entity!(shares, "shares", {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
    pub title: String,
    pub owner_source: Option<i64>,
    pub guest_source: Option<i64>,
    /// Computed from `owner_source`, or with a default.
    pub owner_id: Option<i64>,
    /// Computed from `guest_source`, or with a default.
    pub guest_id: Option<i64>,
});
entity!(audits, "audits", {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub text: String,
});
entity!(activities, "activities", {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
    pub title: String,
    pub active: bool,
    pub modified: DateTime,
    /// Whether the status depends on `active`, or on `modified`.
    pub by_flag: bool,
    /// The value of `active` before the operation.
    pub was_active: bool,
    pub first_id: i64,
    pub next_id: i64,
    /// Computed: `first_id` before the operation, and `next_id` after it.
    pub status_id: i64,
});

/// `row_access(View)` hides the secret ones.
struct Owners;

#[async_trait]
impl Dome for Owners {
    type Entity = owners::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, owners::Entity>) -> DomeConfig<'_, owners::Entity> {
        e.soft_deleted_when_false(owners::Column::Active)
    }

    async fn row_access(&self, _ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        Ok(match action {
            Action::View => Condition::all().add(owners::Column::Secret.eq(false)),
            _ => Condition::all(),
        })
    }
}

type Audits = PlainDome<audits::Entity>;

const TASKS: HasManyOf<Owners, Tasks> = HasManyOf::new("tasks", tasks::Column::OwnerId);
const ONLY_TASK: HasOneOf<Owners, Tasks> = HasOneOf::new("only_task", tasks::Column::OwnerId);
const GUESTS: ManyToManyOf<Owners, Shares, Owners> =
    ManyToManyOf::new("guests", shares::Column::OwnerId, shares::Column::GuestId);

/// Logs the calls of `after_save`. `before_save` adds an audit, and does the part of the hook in the
/// cell.
#[derive(Clone)]
struct Hooks {
    called: Log,
    cell: Cell,
}

impl Hooks {
    async fn before_save(&self, ctx: &Context, table: &str) -> Result<(), RepoError> {
        let audit = audits::ActiveModel {
            text: Set("saving".to_string()),
            ..Default::default()
        };
        ctx.repo::<Audits>().insert(audit).await?;
        if self.cell.by == By::AnotherWriter {
            let source = match self.cell.key {
                Key::Parent => "owner_source",
                Key::Target => "guest_source",
            };
            let to = sql_value(self.cell.chosen());
            let sql = format!("UPDATE {table} SET {source} = {to}");
            ctx.conn().execute_unprepared(&sql).await?;
        }
        Ok(())
    }
}

struct Tasks(Hooks);

#[async_trait]
impl Dome for Tasks {
    type Entity = tasks::Entity;

    crate::common::can_by_user!();

    async fn before_save(
        &self,
        ctx: &Context,
        am: &mut tasks::ActiveModel,
        mode: WriteMode,
        _before: Option<&tasks::Model>,
    ) -> Result<(), RepoError> {
        self.0.before_save(ctx, "tasks").await?;
        if mode == WriteMode::Add {
            am.id = Set(ROW);
            am.title = Set(CHANGED.to_string());
            am.owner_id = NotSet;
        }
        if self.0.cell.by == By::BeforeSave {
            am.owner_source = Set(self.0.cell.chosen());
        }
        Ok(())
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        _model: &tasks::Model,
        _mode: WriteMode,
        _before: Option<&tasks::Model>,
    ) -> Result<(), RepoError> {
        self.0.called.push("after_save");
        Ok(())
    }
}

struct Shares(Hooks);

#[async_trait]
impl Dome for Shares {
    type Entity = shares::Entity;

    crate::common::can_by_user!();

    async fn before_save(
        &self,
        ctx: &Context,
        am: &mut shares::ActiveModel,
        mode: WriteMode,
        _before: Option<&shares::Model>,
    ) -> Result<(), RepoError> {
        self.0.before_save(ctx, "shares").await?;
        let cell = self.0.cell;
        if mode == WriteMode::Add {
            am.id = Set(ROW);
            am.title = Set(CHANGED.to_string());
            // The other key is computed too, or is left as the association set it.
            match cell.key {
                Key::Parent => am.guest_source = Set(Some(TARGET)),
                Key::Target => am.owner_source = Set(Some(PARENT)),
            }
            if cell.made == Made::Computed || cell.key == Key::Parent {
                am.owner_id = NotSet;
            }
            if cell.made == Made::Computed || cell.key == Key::Target {
                am.guest_id = NotSet;
            }
        }
        if cell.by == By::BeforeSave {
            match cell.key {
                Key::Parent => am.owner_source = Set(cell.chosen()),
                Key::Target => am.guest_source = Set(cell.chosen()),
            }
        }
        Ok(())
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        _model: &shares::Model,
        _mode: WriteMode,
        _before: Option<&shares::Model>,
    ) -> Result<(), RepoError> {
        self.0.called.push("after_save");
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Entrance {
    /// The Repo of the row itself, which is bound to no parent.
    OwnRepo,
    HasMany,
    HasOne,
    UpdateJoin,
    Attach,
    Sync,
    AttachWith,
    SyncWith,
}

/// The foreign key that the database chooses: of a task or a share to its parent, or of a share to
/// its target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Parent,
    Target,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Made {
    Computed,
    /// By a default, only in an insert.
    Default,
}

/// Who changes the source of a computed key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum By {
    /// Only the title changes.
    Nobody,
    Caller,
    BeforeSave,
    /// Another write, after the row was read and before it is written.
    AnotherWriter,
}

/// The row that the key refers to after the save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum To {
    /// The parent or the target of the operation.
    Given,
    Other,
    Hidden,
    Deleted,
    Missing,
    Null,
}

const ALL_TO: [To; 6] = [
    To::Given,
    To::Other,
    To::Hidden,
    To::Deleted,
    To::Missing,
    To::Null,
];

#[derive(Clone, Copy, Debug)]
struct Cell {
    mode: WriteMode,
    entrance: Entrance,
    key: Key,
    made: Made,
    by: By,
    to: To,
    /// Whether the column of the key has a belongsTo.
    declared: bool,
    in_transaction: bool,
}

const PARENT: i64 = 1;
const TARGET: i64 = 2;
const OTHER: i64 = 3;
const DELETED: i64 = 4;
const HIDDEN: i64 = 5;
const MISSING: i64 = 9;

const ROW: i64 = 1;
const CHANGED: &str = "changed";

impl Cell {
    fn is_share(self) -> bool {
        !matches!(
            self.entrance,
            Entrance::OwnRepo | Entrance::HasMany | Entrance::HasOne
        )
    }

    fn given(self) -> i64 {
        match self.key {
            Key::Parent => PARENT,
            Key::Target => TARGET,
        }
    }

    fn chosen(self) -> Option<i64> {
        match self.to {
            To::Given => Some(self.given()),
            To::Other => Some(OTHER),
            To::Hidden => Some(HIDDEN),
            To::Deleted => Some(DELETED),
            To::Missing => Some(MISSING),
            To::Null => None,
        }
    }

    /// The two keys of the row after the save. A task has only the first.
    fn keys(self) -> (Option<i64>, Option<i64>) {
        let target = self.is_share().then_some(TARGET);
        match self.key {
            Key::Parent => (self.chosen(), target),
            Key::Target => (Some(PARENT), self.chosen()),
        }
    }

    /// The error, if the key refers to a row that the caller may not choose and a belongsTo tells so.
    fn refusal(self) -> Option<String> {
        if !self.declared || !matches!(self.to, To::Hidden | To::Deleted | To::Missing) {
            return None;
        }
        let field = match self.key {
            Key::Parent => "owner_id",
            Key::Target => "guest_id",
        };
        Some(match self.entrance {
            Entrance::Attach | Entrance::Sync | Entrance::AttachWith | Entrance::SyncWith => {
                format!("guests 0 {field}: invalid_ref")
            }
            _ => format!("{field}: invalid_ref"),
        })
    }
}

fn sql_value(id: Option<i64>) -> String {
    id.map_or("NULL".to_string(), |id| id.to_string())
}

async fn create_owners(db: &DatabaseConnection) {
    create_table(db, owners::Entity).await;
    let rows = [PARENT, TARGET, OTHER, DELETED, HIDDEN].map(|id| owners::ActiveModel {
        id: Set(id),
        active: Set(id != DELETED),
        secret: Set(id == HIDDEN),
    });
    owners::Entity::insert_many(rows).exec(db).await.unwrap();
}

/// The tables of the rows, whose `key` is made as `made` says. A default is `chosen`.
async fn create_rows(db: &DatabaseConnection, made: Made, key: Key, chosen: Option<i64>) {
    let column = |of, source| match made {
        Made::Computed => format!("BIGINT GENERATED ALWAYS AS ({source}) STORED"),
        Made::Default if of == key => format!("BIGINT DEFAULT {}", sql_value(chosen)),
        Made::Default => "BIGINT".to_string(),
    };
    let owner_id = column(Key::Parent, "owner_source");
    let guest_id = column(Key::Target, "guest_source");
    for sql in [
        "DROP TABLE IF EXISTS tasks".to_string(),
        "DROP TABLE IF EXISTS shares".to_string(),
        format!(
            "CREATE TABLE tasks (id BIGINT PRIMARY KEY, title VARCHAR(20) NOT NULL, \
             owner_source BIGINT, owner_id {owner_id})"
        ),
        format!(
            "CREATE TABLE shares (id BIGINT PRIMARY KEY, title VARCHAR(20) NOT NULL, \
             owner_source BIGINT, guest_source BIGINT, owner_id {owner_id}, guest_id {guest_id})"
        ),
    ] {
        db.execute_unprepared(&sql).await.unwrap();
    }
}

/// Empties the tables, and adds the row to change, of `owner` and the target.
async fn seed(db: &DatabaseConnection, owner: Option<i64>) {
    for table in ["tasks", "shares", "audits"] {
        let sql = format!("DELETE FROM {table}");
        db.execute_unprepared(&sql).await.unwrap();
    }
    let Some(owner) = owner else {
        return;
    };
    for sql in [
        format!("INSERT INTO tasks (id, title, owner_source) VALUES ({ROW}, 'title', {owner})"),
        format!(
            "INSERT INTO shares (id, title, owner_source, guest_source) \
             VALUES ({ROW}, 'title', {owner}, {TARGET})"
        ),
    ] {
        db.execute_unprepared(&sql).await.unwrap();
    }
}

type Row = (String, Option<i64>, Option<i64>);

/// The titles and the keys of the rows of the operation.
async fn rows(db: &DatabaseConnection, cell: Cell) -> Vec<Row> {
    if cell.is_share() {
        let rows = shares::Entity::find().all(db).await.unwrap().into_iter();
        rows.map(|row| (row.title, row.owner_id, row.guest_id))
            .collect()
    } else {
        let rows = tasks::Entity::find().all(db).await.unwrap().into_iter();
        rows.map(|row| (row.title, row.owner_id, None)).collect()
    }
}

fn context_of(db: &DatabaseConnection, hooks: &Hooks) -> Context {
    let mut r = registry();
    r.add(Audits::new());
    r.add(Owners)
        .association(TASKS)
        .association(ONLY_TASK)
        .association(GUESTS);
    let tasks = r.add(Tasks(hooks.clone()));
    if hooks.cell.declared {
        tasks.association(BelongsToOf::<Tasks, Owners>::new(
            "owner",
            tasks::Column::OwnerId,
        ));
    }
    let shares = r.add(Shares(hooks.clone()));
    if hooks.cell.declared {
        let (name, column) = match hooks.cell.key {
            Key::Parent => ("owner", shares::Column::OwnerId),
            Key::Target => ("guest", shares::Column::GuestId),
        };
        shares.association(BelongsToOf::<Shares, Owners>::new(name, column));
    }
    r.verify();
    system_context(db, r)
}

async fn save(ctx: &Context, cell: Cell) -> Result<(), RepoError> {
    let owners = ctx.repo::<Owners>();
    let mut task = tasks::ActiveModel::default();
    let mut share = shares::ActiveModel::default();
    if cell.mode == WriteMode::Edit {
        task.title = Set(CHANGED.to_string());
        share.title = Set(CHANGED.to_string());
    }
    if cell.by == By::Caller {
        task.owner_source = Set(cell.chosen());
        match cell.key {
            Key::Parent => share.owner_source = Set(cell.chosen()),
            Key::Target => share.guest_source = Set(cell.chosen()),
        }
    }
    let own = ctx.repo::<Tasks>();
    let tasks = owners.has_many(TASKS, PARENT);
    let only_task = owners.has_one(ONLY_TASK, PARENT);
    let guests = owners.belongs_to_many(GUESTS, PARENT);
    let adds = cell.mode == WriteMode::Add;
    match cell.entrance {
        Entrance::OwnRepo if adds => own.insert(task).await.map(drop),
        Entrance::OwnRepo => own.update(ROW, task).await.map(drop),
        Entrance::HasMany if adds => tasks.insert(task).await.map(drop),
        Entrance::HasMany => tasks.update(ROW, task).await.map(drop),
        Entrance::HasOne if adds => only_task.insert(task).await.map(drop),
        Entrance::HasOne => only_task.update(task).await.map(drop),
        Entrance::UpdateJoin => guests.update_join(TARGET, share).await.map(drop),
        Entrance::Attach => guests.attach(vec![TARGET]).await,
        Entrance::Sync => guests.sync(vec![TARGET]).await,
        Entrance::AttachWith => guests.attach_with(vec![(TARGET, share)]).await,
        Entrance::SyncWith => guests.sync_with(vec![(TARGET, share)]).await,
    }
}

/// What is wrong in the cell, if anything.
async fn check(db: &DatabaseConnection, cell: Cell) -> Option<String> {
    seed(db, (cell.mode == WriteMode::Edit).then_some(PARENT)).await;
    let before = rows(db, cell).await;
    let hooks = Hooks {
        called: Log::default(),
        cell,
    };
    let ctx = context_of(db, &hooks);
    let result = if cell.in_transaction {
        in_transaction(&ctx, async |tx| save(tx, cell).await).await
    } else {
        save(&ctx, cell).await
    };

    let refusal = cell.refusal();
    let called = usize::from(refusal.is_none());
    // The check comes after the write, so only a rollback takes the row back.
    let is_undone = refusal.is_some() && cell.in_transaction;
    let (owner, guest) = cell.keys();
    let expected = (
        refusal.map_or(Ok(()), Err),
        match is_undone {
            true => before,
            false => vec![(CHANGED.to_string(), owner, guest)],
        },
        u64::from(!is_undone),
        called,
    );
    let actual = (
        result.map_err(error),
        rows(db, cell).await,
        audits::Entity::find().count(db).await.unwrap(),
        hooks.called.take().len(),
    );
    (actual != expected).then(|| format!("{cell:?}: {actual:?}, not {expected:?}"))
}

/// The cells of one entrance and key, with and without a belongsTo, and for one row outside a
/// transaction too.
fn cells(cell: Cell) -> Vec<Cell> {
    let mut cells = Vec::new();
    for declared in [false, true] {
        cells.push(Cell { declared, ..cell });
        if cell.to == To::Hidden {
            cells.push(Cell {
                declared,
                in_transaction: false,
                ..cell
            });
        }
    }
    cells
}

/// The database may give a row to another parent or target than the one it is changed through. Like
/// any foreign key it is checked only where it has a belongsTo.
#[tokio::test]
async fn an_update_can_move_a_row_whose_key_the_database_computes() {
    use Entrance::*;

    let db = db().await;
    create_owners(&db).await;
    create_table(&db, audits::Entity).await;
    create_rows(&db, Made::Computed, Key::Parent, None).await;
    let mut wrong = Vec::new();
    for entrance in [OwnRepo, HasMany, HasOne, UpdateJoin, AttachWith, SyncWith] {
        for key in [Key::Parent, Key::Target] {
            for by in [By::Nobody, By::Caller, By::BeforeSave, By::AnotherWriter] {
                for to in ALL_TO {
                    let cell = Cell {
                        mode: WriteMode::Edit,
                        entrance,
                        key,
                        made: Made::Computed,
                        by,
                        to,
                        declared: false,
                        in_transaction: true,
                    };
                    let has_no_target = key == Key::Target && !cell.is_share();
                    if has_no_target || (by == By::Nobody && to != To::Given) {
                        continue;
                    }
                    for cell in cells(cell) {
                        wrong.extend(check(&db, cell).await);
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// A hook takes back the key of a new row, so that the database chooses it.
#[tokio::test]
async fn an_insert_can_leave_the_key_of_the_association_to_the_database() {
    use Entrance::*;

    let db = db().await;
    create_owners(&db).await;
    create_table(&db, audits::Entity).await;
    let mut wrong = Vec::new();
    for made in [Made::Computed, Made::Default] {
        for key in [Key::Parent, Key::Target] {
            for to in ALL_TO {
                let mut is_created = false;
                for entrance in [OwnRepo, HasMany, HasOne, Attach, Sync, AttachWith, SyncWith] {
                    for by in [By::Caller, By::BeforeSave] {
                        let cell = Cell {
                            mode: WriteMode::Add,
                            entrance,
                            key,
                            made,
                            by,
                            to,
                            declared: false,
                            in_transaction: true,
                        };
                        let has_no_target = key == Key::Target && !cell.is_share();
                        // These take only the targets, and a default has no source.
                        let has_no_source =
                            matches!(entrance, Attach | Sync) || made == Made::Default;
                        if has_no_target || (by == By::Caller && has_no_source) {
                            continue;
                        }
                        if !is_created {
                            create_rows(&db, made, key, cell.chosen()).await;
                            is_created = true;
                        }
                        for cell in cells(cell) {
                            wrong.extend(check(&db, cell).await);
                        }
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// The row must be of the parent when the operation finds it, with or without a belongsTo, and the
/// caller must see the parent.
#[tokio::test]
async fn an_update_through_a_parent_starts_with_a_row_of_it() {
    use Entrance::*;

    let db = db().await;
    create_owners(&db).await;
    create_table(&db, audits::Entity).await;
    create_rows(&db, Made::Computed, Key::Parent, None).await;
    let mut wrong = Vec::new();
    for hides_parent in [false, true] {
        let sql = format!("UPDATE owners SET secret = {hides_parent} WHERE id = {PARENT}");
        db.execute_unprepared(&sql).await.unwrap();
        for entrance in [HasMany, HasOne, UpdateJoin] {
            for declared in [false, true] {
                let cell = Cell {
                    mode: WriteMode::Edit,
                    entrance,
                    key: Key::Parent,
                    made: Made::Computed,
                    by: By::Caller,
                    to: To::Given,
                    declared,
                    in_transaction: false,
                };
                seed(&db, Some(if hides_parent { PARENT } else { OTHER })).await;
                let before = rows(&db, cell).await;
                let hooks = Hooks {
                    called: Log::default(),
                    cell,
                };
                let result = save(&context_of(&db, &hooks), cell).await.map_err(error);
                let audits = audits::Entity::find().count(&*db).await.unwrap();
                let is_right = result == Err("not found".to_string())
                    && rows(&db, cell).await == before
                    && audits == 0;
                if !is_right {
                    wrong.push(format!("{cell:?}, hidden {hides_parent}: {result:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// Logs the calls of the hooks after a write.
struct Activities(Log);

#[async_trait]
impl Dome for Activities {
    type Entity = activities::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, activities::Entity>) -> DomeConfig<'_, activities::Entity> {
        e.soft_deleted_when_false(activities::Column::Active)
            .modified_column(activities::Column::Modified)
            .association(BelongsToOf::<Self, Owners>::new(
                "status",
                activities::Column::StatusId,
            ))
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        _model: &activities::Model,
        _mode: WriteMode,
        _before: Option<&activities::Model>,
    ) -> Result<(), RepoError> {
        self.0.push("after_save");
        Ok(())
    }

    async fn after_delete(
        &self,
        _ctx: &Context,
        _model: &activities::Model,
    ) -> Result<(), RepoError> {
        self.0.push("after_delete");
        Ok(())
    }

    async fn after_restore(
        &self,
        _ctx: &Context,
        _model: &activities::Model,
    ) -> Result<(), RepoError> {
        self.0.push("after_restore");
        Ok(())
    }
}

/// The operations that change a row, and the columns that cakedome fills in them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Update,
    Touch,
    Delete,
    Restore,
}

/// A reference that changes is checked like one that was given, and one that stays is not.
#[tokio::test]
async fn a_computed_reference_is_checked_by_every_operation_that_changes_it() {
    let db = db().await;
    create_owners(&db).await;
    let datetime = match db.get_database_backend() {
        DbBackend::Postgres => "TIMESTAMP",
        DbBackend::MySql => "DATETIME(6)",
        _ => "DATETIME",
    };
    db.execute_unprepared(&format!(
        "CREATE TABLE activities (id BIGINT PRIMARY KEY, title VARCHAR(20) NOT NULL, \
         active BOOLEAN NOT NULL, modified {datetime} NOT NULL, by_flag BOOLEAN NOT NULL, \
         was_active BOOLEAN NOT NULL, first_id BIGINT NOT NULL, next_id BIGINT NOT NULL, \
         status_id BIGINT GENERATED ALWAYS AS (CASE \
         WHEN by_flag AND active = was_active THEN first_id \
         WHEN NOT by_flag AND modified < '2010-01-01 00:00:00' THEN first_id \
         ELSE next_id END) STORED)"
    ))
    .await
    .unwrap();
    let mut wrong = Vec::new();
    let mut id = 0;
    for op in [Op::Update, Op::Touch, Op::Delete, Op::Restore] {
        for by_flag in [false, true] {
            let changes_flag = matches!(op, Op::Delete | Op::Restore);
            for (first, next) in [
                (PARENT, PARENT),
                (PARENT, OTHER),
                (PARENT, DELETED),
                (DELETED, DELETED),
            ] {
                id += 1;
                let active = op != Op::Restore;
                db.execute_unprepared(&format!(
                    "INSERT INTO activities \
                     (id, title, active, modified, by_flag, was_active, first_id, next_id) VALUES \
                     ({id}, 'title', {active}, '2000-01-01 00:00:00', {by_flag}, {active}, \
                     {first}, {next})"
                ))
                .await
                .unwrap();
                let log = Log::default();
                let mut r = registry();
                r.add(Owners);
                r.add(Activities(log.clone()));
                r.verify();
                let ctx = system_context(&db, r);
                let row = || async {
                    let row = activities::Entity::find_by_id(id).one(&*db).await.unwrap();
                    row.unwrap()
                };
                let before = row().await;
                assert_eq!(before.status_id, first);

                let result = in_transaction(&ctx, async |tx| {
                    let repo = tx.repo::<Activities>();
                    match op {
                        Op::Update => {
                            let changes = activities::ActiveModel {
                                title: Set("changed".to_string()),
                                ..Default::default()
                            };
                            repo.update(id, changes).await.map(|row| row.status_id)
                        }
                        Op::Touch => repo.touch(id).await.map(|row| row.status_id),
                        Op::Delete => repo.delete(id).await.map(|()| next),
                        Op::Restore => repo.restore(id).await.map(|row| row.status_id),
                    }
                })
                .await;

                let after = row().await;
                let called = log.take();
                // The flag stays in the other operations, and the reference with it.
                let next = if by_flag && !changes_flag {
                    first
                } else {
                    next
                };
                let hook = match op {
                    Op::Update => vec!["after_save"],
                    Op::Touch => vec![],
                    Op::Delete => vec!["after_delete"],
                    Op::Restore => vec!["after_restore"],
                };
                let is_right = if first != next && next == DELETED {
                    let refused = result.as_ref().is_err() && after == before && called.is_empty();
                    refused && error(result.err().unwrap()) == "status_id: invalid_ref"
                } else {
                    result.is_ok_and(|status| status == next || op == Op::Delete)
                        && after.status_id == next
                        && after.modified != before.modified
                        && after.active == (op != Op::Delete)
                        && called == hook
                };
                if !is_right {
                    wrong.push(format!(
                        "{op:?}, by the flag {by_flag}, from {first} to {next}: {after:?}, {called:?}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

entity!(files, "files", {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
    pub active: bool,
    pub trash_id: Option<i64>,
    /// The first owner, or `trash_id` when the file is deleted.
    pub owner_id: Option<i64>,
});

type Files = PlainDome<files::Entity>;

/// A row that the parent deletes may go to another one, as into its trash. It is checked like any other
/// reference that changes.
#[tokio::test]
async fn a_soft_delete_through_the_parent_can_move_the_row() {
    const FILES: HasManyOf<Owners, Files> = HasManyOf::new("files", files::Column::OwnerId);
    let db = db().await;
    create_owners(&db).await;
    db.execute_unprepared(&format!(
        "CREATE TABLE files (id BIGINT PRIMARY KEY, active BOOLEAN NOT NULL, trash_id BIGINT, \
         owner_id BIGINT GENERATED ALWAYS AS (CASE WHEN active THEN {PARENT} ELSE trash_id END) STORED)"
    ))
    .await
    .unwrap();
    let mut r = registry();
    r.add(Owners).association(FILES);
    r.add(Files::new())
        .soft_deleted_when_false(files::Column::Active)
        .association(BelongsToOf::<Files, Owners>::new(
            "owner",
            files::Column::OwnerId,
        ));
    r.verify();
    let ctx = system_context(&db, r);

    for (id, trash) in [
        (1, None),
        (2, Some(PARENT)),
        (3, Some(OTHER)),
        (4, Some(DELETED)),
    ] {
        let trash_id = trash.map_or("NULL".to_string(), |id: i64| id.to_string());
        db.execute_unprepared(&format!(
            "INSERT INTO files (id, active, trash_id) VALUES ({id}, TRUE, {trash_id})"
        ))
        .await
        .unwrap();

        let result = in_transaction(&ctx, async |tx| {
            let owners = tx.repo::<Owners>();
            owners.has_many(FILES, PARENT).delete(id).await
        })
        .await;

        let file = files::Entity::find_by_id(id).one(&*db).await.unwrap();
        let file = file.unwrap();
        let actual = (result.map_err(error), file.active, file.owner_id);
        let expected = if trash == Some(DELETED) {
            let refused = "owner_id: invalid_ref".to_string();
            (Err(refused), true, Some(PARENT))
        } else {
            (Ok(()), false, trash)
        };
        assert_eq!(actual, expected, "to {trash:?}");
    }
}

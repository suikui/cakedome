//! Every operation, with something that happens in each hook that it calls: the hook fails, ignores
//! a failed statement, writes a row of its own, changes the row before it is written, or sets a
//! foreign key.

use std::collections::BTreeSet;
use std::marker::PhantomData;
use std::sync::{Arc, Mutex};

use cakedome::Context;
use cakedome::association::{
    BelongsToOf, FinderFuture, HasManyOf, HasOneOf, LoadQuery, ManyToManyOf,
};
use cakedome::dome::{Dome, DomeEntity, VirtualField, VirtualFuture};
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::observer::{Change, ChangeObserver};
use cakedome::policy::{Action, ColumnAccess};
use cakedome::repo::{FindOptions, FindQuery, PathFilter, RepoError};
use cakedome::validate::ValidationInput;
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbBackend,
    EntityTrait, ExprTrait, IdenStatic, IntoActiveModel, Iterable, Order, PaginatorTrait,
    QueryFilter,
};
use serde_json::{Value, json};

use super::error;
use crate::common::{PlainDome, columns, registry};
use crate::entity_macro::entity;
use crate::support::{create_table, db, fail_a_statement, past, system_context};

entity!(owners, "owners", {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub name: String,
    pub mark: String,
    pub active: bool,
});
entity!(parents, "parents", {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub owner_id: Option<i64>,
    pub name: String,
    pub secret: Option<String>,
    pub mark: String,
    pub active: bool,
    pub modified: DateTimeUtc,
    pub trap: String,
    pub trapped: String,
});
entity!(kids, "kids", {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub parent_id: Option<i64>,
    pub owner_id: Option<i64>,
    pub name: String,
    pub secret: Option<String>,
    pub mark: String,
    pub active: bool,
    pub modified: DateTimeUtc,
    pub trap: String,
    pub trapped: String,
});
entity!(tags, "tags", {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub name: String,
    pub mark: String,
    pub active: bool,
});
entity!(links, "links", {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub parent_id: i64,
    pub tag_id: i64,
    pub owner_id: Option<i64>,
    pub name: Option<String>,
    pub secret: Option<String>,
    pub mark: String,
    pub trap: String,
    pub trapped: String,
});
entity!(records, "records", {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub text: String,
});

type Owners = Hooked<owners::Entity>;
type Parents = Hooked<parents::Entity>;
type Kids = Hooked<kids::Entity>;
type Tags = Hooked<tags::Entity>;
type Links = Hooked<links::Entity>;
type Records = PlainDome<records::Entity>;

const OWNER: BelongsToOf<Parents, Owners> = BelongsToOf::new("owner", parents::Column::OwnerId);
const KIDS: HasManyOf<Parents, Kids> = HasManyOf::new("kids", kids::Column::ParentId);
const FOUND: HasManyOf<Parents, Kids> =
    HasManyOf::new("found", kids::Column::ParentId).finder(find_kids);
const ONLY_KID: HasOneOf<Parents, Kids> = HasOneOf::new("only_kid", kids::Column::ParentId);
const TAGS: ManyToManyOf<Parents, Links, Tags> =
    ManyToManyOf::new("tags", links::Column::ParentId, links::Column::TagId);
const LABEL: VirtualField<parents::Entity, String> = VirtualField::new("label");
const OWNER_OF_KID: BelongsToOf<Kids, Owners> = BelongsToOf::new("owner", kids::Column::OwnerId);
const PARENT_OF_LINK: BelongsToOf<Links, Parents> =
    BelongsToOf::new("parent", links::Column::ParentId);
const TAG_OF_LINK: BelongsToOf<Links, Tags> = BelongsToOf::new("tag", links::Column::TagId);
const OWNER_OF_LINK: BelongsToOf<Links, Owners> = BelongsToOf::new("owner", links::Column::OwnerId);

fn find_kids(ctx: &Context, query: LoadQuery<Kids>) -> FinderFuture<'_, Kids> {
    Box::pin(async move {
        script(ctx).call(ctx, "kids.finder").await?;
        Ok(query)
    })
}

fn label<'a>(ctx: &'a Context, row: &'a parents::Model) -> VirtualFuture<'a, String> {
    Box::pin(async move {
        script(ctx).call(ctx, "parents.label").await?;
        Ok(row.name.clone())
    })
}

/// What a hook does in its turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Act {
    #[default]
    Nothing,
    Fail,
    /// Fails with the error of an input, after which `attach` and the like go on.
    Refuse,
    IgnoreFailedStatement,
    Run(&'static str),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Turn {
    #[default]
    Never,
    /// The call with this number.
    Call(usize),
    /// Every call of the hook with this name.
    Hook(&'static str),
}

/// Extension: what the hooks do, and what they saw.
#[derive(Default)]
struct Script {
    act: Act,
    turn: Turn,
    /// The hooks around a write and the observer save a record first, and only they count.
    saves_records: bool,
    /// `can(View)` of the owners is false.
    denies_owners: bool,
    /// The `owner_id` that `before_save` sets.
    owner: Option<i64>,
    calls: Mutex<Vec<String>>,
    /// The rows that the observer got, by table and kind, and whether they have the hidden column.
    observed: Mutex<BTreeSet<(String, bool)>>,
}

fn script(ctx: &Context) -> Arc<Script> {
    Arc::clone(ctx.extension::<Arc<Script>>().unwrap())
}

fn is_around_a_write(hook: &str) -> bool {
    let (_, hook) = hook.split_once('.').unwrap();
    hook.starts_with("after_")
        || matches!(
            hook,
            "before_save" | "before_delete" | "before_restore" | "observer"
        )
}

impl Script {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    async fn call(&self, ctx: &Context, hook: &str) -> Result<(), RepoError> {
        if self.saves_records && !is_around_a_write(hook) {
            return Ok(());
        }
        let number = {
            let mut calls = self.calls.lock().unwrap();
            calls.push(hook.to_string());
            calls.len() - 1
        };
        if self.saves_records {
            let record = records::ActiveModel {
                text: Set(hook.to_string()),
                ..Default::default()
            };
            ctx.repo::<Records>().insert(record).await?;
        }
        let is_turn = match self.turn {
            Turn::Never => false,
            Turn::Call(turn) => turn == number,
            Turn::Hook(turn) => turn == hook,
        };
        if !is_turn {
            return Ok(());
        }
        match self.act {
            Act::Nothing => {}
            Act::Fail => return Err(RepoError::app("hook")),
            Act::Refuse => {
                let mut errors = FieldErrors::default();
                errors.add("name", "ng", "ng");
                return Err(RepoError::Validation(errors));
            }
            Act::IgnoreFailedStatement => fail_a_statement(ctx).await,
            Act::Run(sql) => {
                ctx.conn().execute_unprepared(sql).await?;
            }
        }
        Ok(())
    }
}

/// Calls the script in every hook. The rows with the mark "outside" are outside its `row_access`, and
/// those with "left out" outside its `before_find`. The database computes `trapped`.
struct Hooked<E>(PhantomData<fn() -> E>);

fn column<E: EntityTrait>(name: &str) -> Option<E::Column> {
    E::Column::iter().find(|column| column.as_str() == name)
}

impl<E: DomeEntity> Hooked<E> {
    const fn new() -> Self {
        Self(PhantomData)
    }

    fn lacks_mark(mark: &str) -> Expr {
        column::<E>("mark").unwrap().ne(mark)
    }

    async fn call(ctx: &Context, hook: &str) -> Result<(), RepoError> {
        let hook = format!("{}.{hook}", E::default().table_name());
        script(ctx).call(ctx, &hook).await
    }
}

#[async_trait]
impl<E: DomeEntity> Dome for Hooked<E> {
    type Entity = E;

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        match E::default().table_name() {
            "parents" => vec!["kids", "owner"],
            _ => Vec::new(),
        }
    }

    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        Self::call(ctx, "can").await?;
        let is_denied = E::default().table_name() == "owners" && action == Action::View;
        Ok(!(is_denied && script(ctx).denies_owners))
    }

    async fn row_access(&self, ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Self::call(ctx, "row_access").await?;
        Ok(Condition::all().add(Self::lacks_mark("outside")))
    }

    async fn column_access(&self, ctx: &Context) -> Result<ColumnAccess<E>, RepoError> {
        Self::call(ctx, "column_access").await?;
        let all = ColumnAccess::all();
        Ok(match column::<E>("trapped") {
            Some(computed) => all.read_only(computed),
            None => all,
        })
    }

    async fn before_find(
        &self,
        ctx: &Context,
        query: &mut FindQuery<E>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        Self::call(ctx, "before_find").await?;
        query.filter(Self::lacks_mark("left out"));
        Ok(())
    }

    async fn validate(
        &self,
        input: &ValidationInput<'_, E>,
        _errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        Self::call(input.ctx, "validate").await
    }

    async fn before_save(
        &self,
        ctx: &Context,
        am: &mut E::ActiveModel,
        _mode: WriteMode,
        _before: Option<&E::Model>,
    ) -> Result<(), RepoError> {
        if let (Some(owner), Some(owner_id)) = (script(ctx).owner, column::<E>("owner_id")) {
            am.set(owner_id, Some(owner).into());
        }
        Self::call(ctx, "before_save").await
    }

    async fn after_save(
        &self,
        ctx: &Context,
        _model: &E::Model,
        _mode: WriteMode,
        _before: Option<&E::Model>,
    ) -> Result<(), RepoError> {
        Self::call(ctx, "after_save").await
    }

    async fn before_delete(&self, ctx: &Context, _model: &E::Model) -> Result<(), RepoError> {
        Self::call(ctx, "before_delete").await
    }

    async fn after_delete(&self, ctx: &Context, _model: &E::Model) -> Result<(), RepoError> {
        Self::call(ctx, "after_delete").await
    }

    async fn before_restore(&self, ctx: &Context, _model: &E::Model) -> Result<(), RepoError> {
        Self::call(ctx, "before_restore").await
    }

    async fn after_restore(&self, ctx: &Context, _model: &E::Model) -> Result<(), RepoError> {
        Self::call(ctx, "after_restore").await
    }
}

struct Observer;

#[async_trait]
impl ChangeObserver for Observer {
    fn name(&self) -> &'static str {
        "observer"
    }

    async fn on_change(&self, ctx: &Context, change: &Change<'_>) -> Result<(), RepoError> {
        if change.dome == "records" {
            return Ok(());
        }
        let script = script(ctx);
        for (side, row) in [("before", change.before), ("after", change.after)] {
            let Some(row) = row else { continue };
            assert!(row.contains_key("name"), "{row:?}");
            let kind = format!("{side} {} of {}", change.kind.as_str(), change.dome);
            let mut observed = script.observed.lock().unwrap();
            observed.insert((kind, row.contains_key("secret")));
        }
        let hook = format!("{}.observer", change.dome);
        script.call(ctx, &hook).await
    }
}

/// `trap` is that of the rows it adds.
fn context_with(db: &DatabaseConnection, trap: &str, script: Script) -> (Context, Arc<Script>) {
    let script = Arc::new(script);
    let mut r = registry();
    r.add(Owners::new())
        .soft_deleted_when_false(owners::Column::Active)
        .default(owners::Column::Mark, json!(""));
    r.add(Parents::new())
        .soft_deleted_when_false(parents::Column::Active)
        .modified_column(parents::Column::Modified)
        .hidden(parents::Column::Secret)
        .default(parents::Column::Secret, json!("secret"))
        .default(parents::Column::Mark, json!(""))
        .default(parents::Column::Trap, json!(trap))
        .virtual_field(LABEL, |field| field.value(label))
        .association(OWNER)
        .association(KIDS)
        .association(FOUND)
        .association(ONLY_KID)
        .association(TAGS);
    r.add(Kids::new())
        .soft_deleted_when_false(kids::Column::Active)
        .modified_column(kids::Column::Modified)
        .hidden(kids::Column::Secret)
        .default(kids::Column::Secret, json!("secret"))
        .default(kids::Column::Mark, json!(""))
        .default(kids::Column::Trap, json!(trap))
        .association(OWNER_OF_KID);
    r.add(Tags::new())
        .soft_deleted_when_false(tags::Column::Active)
        .default(tags::Column::Mark, json!(""));
    r.add(Links::new())
        .hidden(links::Column::Secret)
        .default(links::Column::Secret, json!("secret"))
        .default(links::Column::Mark, json!(""))
        .default(links::Column::Trap, json!(trap))
        .association(PARENT_OF_LINK)
        .association(TAG_OF_LINK)
        .association(OWNER_OF_LINK);
    r.add(Records::new());
    r.observe(Observer);
    r.verify();
    let ctx = system_context(db, r).with_extension(Arc::clone(&script));
    (ctx, script)
}

const TABLES: [&str; 6] = ["owners", "parents", "kids", "tags", "links", "records"];

/// From the ids of one table to those of the next. The keys that the database gives to added rows do
/// not reach them on PostgreSQL, and are over the last one of a table on the others.
const FIRST: i64 = 1_000_000;

const FIRST_OWNER: i64 = FIRST;
const NEW_OWNER: i64 = FIRST + 1;
const OUTSIDE_OWNER: i64 = FIRST + 2;
const LEFT_OUT_OWNER: i64 = FIRST + 3;
const DELETED_OWNER: i64 = FIRST + 4;
const NO_OWNER: i64 = FIRST + 9;
/// With three kids and two tags.
const PARENT: i64 = 2 * FIRST;
const PARENT_OF_ONE: i64 = 2 * FIRST + 1;
const PARENT_OF_NONE: i64 = 2 * FIRST + 2;
const DELETED_PARENT: i64 = 2 * FIRST + 3;
const KID: i64 = 3 * FIRST;
const TAG: i64 = 4 * FIRST;
const LINK: i64 = 5 * FIRST;

/// The rows of `reset`, by table.
const SEEDED: [std::ops::Range<i64>; 5] = [
    FIRST_OWNER..FIRST_OWNER + 5,
    PARENT..PARENT + 4,
    KID..KID + 4,
    TAG..TAG + 4,
    LINK..LINK + 2,
];

async fn sql(db: &DatabaseConnection, statement: &str) {
    db.execute_unprepared(statement).await.unwrap();
}

/// `trapped` is NULL, which its type does not read, once the change that `trap` names is written.
async fn create_tables(db: &DatabaseConnection) {
    create_table(db, owners::Entity).await;
    create_table(db, parents::Entity).await;
    create_table(db, kids::Entity).await;
    create_table(db, tags::Entity).await;
    create_table(db, links::Entity).await;
    create_table(db, records::Entity).await;
    let kept = match db.get_database_backend() {
        DbBackend::Postgres => "STORED",
        _ => "VIRTUAL",
    };
    let named = "WHEN trap = 'named' AND name = 'changed' THEN NULL";
    let of_a_row = "WHEN trap = 'deleted' AND NOT active THEN NULL \
                    WHEN trap = 'touched' AND modified > '2021-01-01 00:00:00' THEN NULL";
    let restored = "WHEN trap = 'restored' AND active THEN NULL";
    let owned = format!("WHEN trap = 'owned' AND COALESCE(owner_id, 0) <> {FIRST_OWNER} THEN NULL");
    let released = "WHEN trap = 'released' AND parent_id IS NULL THEN NULL";
    let linked = "WHEN trap = 'linked' THEN NULL";
    for (table, cases) in [
        ("parents", format!("{named} {of_a_row} {restored} {owned}")),
        ("kids", format!("{named} {of_a_row} {released}")),
        ("links", format!("{named} {linked}")),
    ] {
        sql(db, &format!("ALTER TABLE {table} DROP COLUMN trapped")).await;
        let computed = format!("GENERATED ALWAYS AS (CASE {cases} ELSE '' END) {kept}");
        let add = format!("ALTER TABLE {table} ADD COLUMN trapped VARCHAR(10) {computed}");
        sql(db, &add).await;
    }
}

async fn insert_all<A: ActiveModelTrait>(db: &DatabaseConnection, rows: Vec<A>)
where
    <A::Entity as EntityTrait>::Model: IntoActiveModel<A>,
{
    let insert = A::Entity::insert_many(rows);
    insert.exec_without_returning(db).await.unwrap();
}

/// Replaces all rows by the seeded ones.
async fn reset(db: &DatabaseConnection) {
    for table in TABLES {
        sql(db, &format!("DELETE FROM {table}")).await;
    }
    let owner = |(id, mark): (i64, &str)| owners::ActiveModel {
        id: Set(id),
        name: Set("owner".to_string()),
        mark: Set(mark.to_string()),
        active: Set(id != DELETED_OWNER),
    };
    let marks = [
        (FIRST_OWNER, ""),
        (NEW_OWNER, ""),
        (OUTSIDE_OWNER, "outside"),
        (LEFT_OUT_OWNER, "left out"),
        (DELETED_OWNER, ""),
    ];
    insert_all(db, marks.map(owner).into()).await;
    let parent = |id: i64| parents::ActiveModel {
        id: Set(id),
        owner_id: Set(Some(FIRST_OWNER)),
        name: Set("parent".to_string()),
        secret: Set(Some("secret".to_string())),
        mark: Set(String::new()),
        active: Set(id != DELETED_PARENT),
        modified: Set(past()),
        trap: Set(String::new()),
        ..Default::default()
    };
    insert_all(db, SEEDED[1].clone().map(parent).collect()).await;
    let kid = |id: i64| kids::ActiveModel {
        id: Set(id),
        parent_id: Set(Some(if id == KID + 3 { PARENT_OF_ONE } else { PARENT })),
        owner_id: Set(Some(FIRST_OWNER)),
        name: Set("kid".to_string()),
        secret: Set(Some("secret".to_string())),
        mark: Set(String::new()),
        active: Set(true),
        modified: Set(past()),
        trap: Set(String::new()),
        ..Default::default()
    };
    insert_all(db, SEEDED[2].clone().map(kid).collect()).await;
    let tag = |id: i64| tags::ActiveModel {
        id: Set(id),
        name: Set("tag".to_string()),
        mark: Set(String::new()),
        active: Set(true),
    };
    insert_all(db, SEEDED[3].clone().map(tag).collect()).await;
    let link = |id: i64| links::ActiveModel {
        id: Set(id),
        parent_id: Set(PARENT),
        tag_id: Set(id - LINK + TAG),
        owner_id: Set(Some(FIRST_OWNER)),
        name: Set(Some("link".to_string())),
        secret: Set(Some("secret".to_string())),
        mark: Set(String::new()),
        trap: Set(String::new()),
        ..Default::default()
    };
    insert_all(db, SEEDED[4].clone().map(link).collect()).await;
}

/// The rows of a table as the database has them. The keys that it gave and the time of a write differ
/// between two runs, and are replaced.
async fn rows_of<E: DomeEntity>(db: &DatabaseConnection) -> Vec<String> {
    let rows: Vec<Value> = E::find().into_json().all(db).await.unwrap();
    let shown = |mut row: Value| {
        let id = row["id"].as_i64().unwrap();
        if !SEEDED.iter().any(|ids| ids.contains(&id)) {
            row["id"] = json!("new");
        }
        if let Some(modified) = row.get_mut("modified")
            && !modified.as_str().unwrap().starts_with("2020-01-01")
        {
            *modified = json!("now");
        }
        format!("{} {row}", E::default().table_name())
    };
    rows.into_iter().map(shown).collect()
}

async fn all_rows(db: &DatabaseConnection) -> Vec<String> {
    let mut rows = rows_of::<owners::Entity>(db).await;
    rows.extend(rows_of::<parents::Entity>(db).await);
    rows.extend(rows_of::<kids::Entity>(db).await);
    rows.extend(rows_of::<tags::Entity>(db).await);
    rows.extend(rows_of::<links::Entity>(db).await);
    rows.extend(rows_of::<records::Entity>(db).await);
    rows.sort();
    rows
}

/// The rows of only one of the two.
fn difference(before: &[String], after: &[String]) -> String {
    let gone = before.iter().filter(|row| !after.contains(row));
    let new = after.iter().filter(|row| !before.contains(row));
    let gone = gone.map(|row| format!("- {row}"));
    let rows: Vec<String> = gone.chain(new.map(|row| format!("+ {row}"))).collect();
    rows.join("\n    ")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Insert,
    PatchNew,
    Update,
    UpdateIf,
    PatchOld,
    Touch,
    Delete,
    Purge,
    Restore,
    Select,
    Clear,
    AddKid,
    ChangeKid,
    DeleteKid,
    DeleteKids,
    ReleaseKid,
    AddOne,
    ChangeOne,
    DeleteOne,
    ReleaseOne,
    Attach,
    Detach,
    DetachAll,
    Sync,
    ChangeLink,
    AttachWith,
    SyncWith,
}

use Op::*;

const OPS: [Op; 27] = [
    Insert, PatchNew, Update, UpdateIf, PatchOld, Touch, Delete, Purge, Restore, Select, Clear,
    AddKid, ChangeKid, DeleteKid, DeleteKids, ReleaseKid, AddOne, ChangeOne, DeleteOne, ReleaseOne,
    Attach, Detach, DetachAll, Sync, ChangeLink, AttachWith, SyncWith,
];

/// Those that are given values.
const SAVES: [Op; 12] = [
    Insert, PatchNew, Update, UpdateIf, PatchOld, AddKid, ChangeKid, AddOne, ChangeOne, ChangeLink,
    AttachWith, SyncWith,
];

/// Runs `op` on the seeded rows. `owner` is the `owner_id` of each row that is given values.
async fn run(ctx: &Context, op: Op, owner: Option<i64>) -> Result<(), RepoError> {
    let repo = ctx.repo::<Parents>();
    let input = || {
        let mut row = json!({"name": "changed"});
        if let Some(owner) = owner {
            row["owner_id"] = json!(owner);
        }
        columns(row)
    };
    macro_rules! changed {
        ($table:ident, $name:expr) => {{
            let mut am = <$table::ActiveModel as ActiveModelTrait>::default();
            am.name = Set($name);
            if owner.is_some() {
                am.owner_id = Set(owner);
            }
            am
        }};
    }
    let parent = || changed!(parents, "changed".to_string());
    let kid = || changed!(kids, "changed".to_string());
    let link = || changed!(links, Some("changed".to_string()));
    let kids = repo.has_many(KIDS, PARENT);
    let of_one = if op == AddOne {
        PARENT_OF_NONE
    } else {
        PARENT_OF_ONE
    };
    let only_kid = repo.has_one(ONLY_KID, of_one);
    let tags = repo.belongs_to_many(TAGS, PARENT);
    match op {
        Insert => repo.insert(parent()).await.map(drop),
        PatchNew => repo
            .insert(repo.patch(None, &input()).await?)
            .await
            .map(drop),
        Update => repo.update(PARENT, parent()).await.map(drop),
        UpdateIf => {
            let unchanged = parents::Column::Name.eq("parent");
            repo.update_if(PARENT, parent(), unchanged).await.map(drop)
        }
        PatchOld => {
            let am = repo.patch(Some(PARENT), &input()).await?;
            repo.update(PARENT, am).await.map(drop)
        }
        Touch => repo.touch(PARENT).await.map(drop),
        Delete => repo.delete(PARENT).await,
        Purge => repo.purge(PARENT).await,
        Restore => repo.restore(DELETED_PARENT).await.map(drop),
        Select => repo
            .belongs_to(OWNER, PARENT)
            .select(NEW_OWNER)
            .await
            .map(drop),
        Clear => repo.belongs_to(OWNER, PARENT).clear().await.map(drop),
        AddKid => kids.insert(kid()).await.map(drop),
        ChangeKid => kids.update(KID, kid()).await.map(drop),
        DeleteKid => kids.delete(KID).await,
        DeleteKids => kids.delete_all().await,
        ReleaseKid => kids.nullify(KID).await,
        AddOne => only_kid.insert(kid()).await.map(drop),
        ChangeOne => only_kid.update(kid()).await.map(drop),
        DeleteOne => only_kid.delete().await,
        ReleaseOne => only_kid.nullify().await,
        // Of the four tags, the first two are linked.
        Attach => tags.attach(vec![TAG, TAG + 2, TAG + 3]).await,
        Detach => tags.detach(vec![TAG, TAG + 1]).await,
        DetachAll => tags.detach_all().await,
        Sync => tags.sync(vec![TAG + 1, TAG + 2, TAG + 3]).await,
        ChangeLink => tags.update_join(TAG, link()).await.map(drop),
        AttachWith => {
            let pairs = [TAG, TAG + 2, TAG + 3].map(|tag| (tag, link()));
            tags.attach_with(pairs.into()).await
        }
        SyncWith => {
            let pairs = [TAG + 1, TAG + 2].map(|tag| (tag, link()));
            tags.sync_with(pairs.into()).await
        }
    }
}

fn outcome(result: Result<(), RepoError>) -> String {
    match result {
        Ok(()) => "ok".to_string(),
        Err(e) => error(e),
    }
}

/// `op` on the seeded rows, alone or in a transaction that is committed whatever its result is. Also
/// what was called, and the rows it leaves.
async fn run_and_commit(
    db: &DatabaseConnection,
    in_transaction: bool,
    op: Op,
    owner: Option<i64>,
    script: Script,
) -> (String, Vec<String>, Vec<String>) {
    let (ctx, script) = context_with(db, "", script);
    let result = if in_transaction {
        let tx = ctx.begin().await.unwrap();
        let result = run(&tx, op, owner).await;
        tx.commit().await.unwrap();
        result
    } else {
        run(&ctx, op, owner).await
    };
    (outcome(result), script.calls(), all_rows(db).await)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Rollback,
    Drop,
    Finish,
    Commit,
}

/// With the records that the hooks save, and also when one of the hooks fails: a commit keeps what the
/// operation writes without a transaction, and any other end keeps nothing. The observer gets no
/// hidden column of any change.
#[tokio::test]
async fn every_operation_is_undone_or_kept_with_its_transaction() {
    let db = db().await;
    create_tables(&db).await;
    reset(&db).await;
    let seeded = all_rows(&db).await;
    let mut wrong = Vec::new();
    let mut observed = BTreeSet::new();
    for op in OPS {
        let of = |turn, act| Script {
            turn,
            act,
            saves_records: true,
            ..Default::default()
        };
        reset(&db).await;
        let (ctx, script) = context_with(&db, "", of(Turn::Never, Act::Nothing));
        run(&ctx, op, None).await.unwrap();
        observed.append(&mut script.observed.lock().unwrap());
        let calls = script.calls();
        let turns = (0..calls.len()).map(Turn::Call);
        let fail = turns.flat_map(|turn| [(turn, Act::Fail), (turn, Act::Refuse)]);
        for (turn, act) in std::iter::once((Turn::Never, Act::Nothing)).chain(fail) {
            reset(&db).await;
            let (ctx, _) = context_with(&db, "", of(turn, act));
            let alone = outcome(run(&ctx, op, None).await);
            let written = all_rows(&db).await;
            let hook = match turn {
                Turn::Call(turn) => &calls[turn],
                _ => "no hook",
            };
            if (alone == "ok") != (turn == Turn::Never) || written == seeded && alone == "ok" {
                wrong.push(format!("{op:?}, {act:?} in {hook}: {alone}"));
            }
            for end in [End::Rollback, End::Drop, End::Finish, End::Commit] {
                if end == End::Finish && alone == "ok" {
                    continue;
                }
                reset(&db).await;
                let (ctx, _) = context_with(&db, "", of(turn, act));
                let tx = ctx.begin().await.unwrap();
                let result = run(&tx, op, None).await;
                let result = match end {
                    End::Rollback => {
                        tx.rollback().await.unwrap();
                        result
                    }
                    End::Drop => {
                        drop(tx);
                        result
                    }
                    End::Finish => tx.finish(result).await,
                    End::Commit => {
                        tx.commit().await.unwrap();
                        result
                    }
                };
                let left = all_rows(&db).await;
                let expected = if end == End::Commit {
                    &written
                } else {
                    &seeded
                };
                let result = outcome(result);
                if result != alone || left != *expected {
                    let rows = difference(expected, &left);
                    wrong.push(format!(
                        "{op:?}, {act:?} in {hook}, {end:?}: {result}\n    {rows}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));

    let mut kinds: Vec<String> = Vec::new();
    for table in ["kids", "links", "parents"] {
        for kind in ["after add", "after edit", "before delete", "before edit"] {
            kinds.push(format!("{kind} of {table}"));
        }
    }
    kinds.push("after restore of parents".to_string());
    let expected: BTreeSet<(String, bool)> = kinds.into_iter().map(|kind| (kind, false)).collect();
    assert_eq!(observed, expected);
}

/// Also when the hook is one of the checks before the write.
#[tokio::test]
async fn no_operation_succeeds_after_a_failed_statement_that_a_hook_ignored() {
    let db = db().await;
    create_tables(&db).await;
    reset(&db).await;
    let seeded = all_rows(&db).await;
    let mut wrong = Vec::new();
    for op in OPS {
        let (ok, calls, written) = run_and_commit(&db, false, op, None, Script::default()).await;
        assert_eq!(ok, "ok", "{op:?}");
        reset(&db).await;
        for (number, hook) in calls.iter().enumerate() {
            let ignoring = || Script {
                turn: Turn::Call(number),
                act: Act::IgnoreFailedStatement,
                ..Default::default()
            };
            let (ctx, _) = context_with(&db, "", ignoring());
            let tx = ctx.begin().await.unwrap();
            let result = outcome(run(&tx, op, None).await);
            let commits = tx.commit().await.is_ok();
            let left = all_rows(&db).await;
            if result != "db" || commits || left != seeded {
                let rows = difference(&seeded, &left);
                wrong.push(format!(
                    "{op:?} after {hook}: {result}, commits: {commits}\n    {rows}"
                ));
            }
            // Without a transaction, the failed statement says nothing about the row.
            let (result, _, left) = run_and_commit(&db, false, op, None, ignoring()).await;
            if result != "ok" || left != written {
                let rows = difference(&written, &left);
                wrong.push(format!("{op:?} after {hook}, alone: {result}\n    {rows}"));
            }
            reset(&db).await;
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Read {
    All,
    First,
    Count,
    Get,
    GetDetail,
    LoadKids,
    LoadFound,
    LoadOwner,
    LoadTags,
    LoadWhere,
    ContainKids,
    ContainFound,
    ContainOwner,
    ContainTags,
    ContainNested,
    WithCount,
    WithExists,
    Has,
    DoesntHave,
    OrderByOwner,
    Chunk,
    FilterPath,
    CountPath,
    FilterPathOfFound,
    OrderByPath,
    OrderByLongPath,
    ContainPath,
    ContainPathOfTags,
    ChunkPath,
    // These read no row.
    Subquery,
    IntoSelect,
    SubqueryPath,
    IntoSelectPath,
    Scope,
    Can,
    Columns,
    ToJson,
    ToJsonOne,
    Schema,
    Patch,
}

const READS_OF_ROWS: [Read; 29] = [
    Read::All,
    Read::First,
    Read::Count,
    Read::Get,
    Read::GetDetail,
    Read::LoadKids,
    Read::LoadFound,
    Read::LoadOwner,
    Read::LoadTags,
    Read::LoadWhere,
    Read::ContainKids,
    Read::ContainFound,
    Read::ContainOwner,
    Read::ContainTags,
    Read::ContainNested,
    Read::WithCount,
    Read::WithExists,
    Read::Has,
    Read::DoesntHave,
    Read::OrderByOwner,
    Read::Chunk,
    Read::FilterPath,
    Read::CountPath,
    Read::FilterPathOfFound,
    Read::OrderByPath,
    Read::OrderByLongPath,
    Read::ContainPath,
    Read::ContainPathOfTags,
    Read::ChunkPath,
];

const READS_OF_NO_ROW: [Read; 11] = [
    Read::Subquery,
    Read::IntoSelect,
    Read::SubqueryPath,
    Read::IntoSelectPath,
    Read::Scope,
    Read::Can,
    Read::Columns,
    Read::ToJson,
    Read::ToJsonOne,
    Read::Schema,
    Read::Patch,
];

async fn read(ctx: &Context, read: Read, rows: &[parents::Model]) -> Result<(), RepoError> {
    let repo = ctx.repo::<Parents>();
    let find = repo.find();
    let named = || {
        let of_x = PathFilter::all().column("owner.name", |name| name.eq("x"));
        PathFilter::any()
            .doesnt_have("kids", of_x)
            .has("tags", PathFilter::all())
            .column("owner.name", |name| name.eq("owner"))
    };
    match read {
        Read::All => find.all().await.map(drop),
        Read::First => find.first().await.map(drop),
        Read::Count => find.count().await.map(drop),
        Read::Get => repo.get(PARENT).await.map(drop),
        Read::GetDetail => repo.get_detail(PARENT).await.map(drop),
        Read::LoadKids => repo.load(rows, KIDS).await.map(drop),
        Read::LoadFound => repo.load(rows, FOUND).await.map(drop),
        Read::LoadOwner => repo.load(rows, OWNER).await.map(drop),
        Read::LoadTags => repo.load(rows, TAGS).await.map(drop),
        Read::LoadWhere => {
            let named = |q: LoadQuery<Kids>| q.filter(kids::Column::Name.eq("kid"));
            repo.load_where(rows, KIDS, named).await.map(drop)
        }
        Read::ContainKids => find.contain(KIDS).all().await.map(drop),
        Read::ContainFound => find.contain(FOUND).all().await.map(drop),
        Read::ContainOwner => find.contain(OWNER).all().await.map(drop),
        Read::ContainTags => find.contain(TAGS).all().await.map(drop),
        Read::ContainNested => {
            let kids = KIDS.with(OWNER_OF_KID);
            find.contain(kids).all().await.map(drop)
        }
        Read::WithCount => find.with_count(KIDS).all().await.map(drop),
        Read::WithExists => find.with_exists(FOUND).all().await.map(drop),
        Read::Has => find.has(FOUND).all().await.map(drop),
        Read::DoesntHave => find.doesnt_have(TAGS).all().await.map(drop),
        Read::OrderByOwner => {
            let ordered = find.order_by_related(OWNER, owners::Column::Name, Order::Asc);
            ordered.all().await.map(drop)
        }
        Read::Chunk => {
            let mut chunks = find.contain(KIDS).chunk_by_id(2)?;
            while chunks.next_page().await?.is_some() {}
            Ok(())
        }
        Read::FilterPath => find.filter_path(named()).all().await.map(drop),
        Read::CountPath => find.filter_path(named()).count().await.map(drop),
        Read::FilterPathOfFound => {
            let found = PathFilter::all().has("found", PathFilter::all());
            find.filter_path(found).all().await.map(drop)
        }
        Read::OrderByPath => {
            let ordered = find.order_by_path("owner.name", Order::Asc);
            ordered.all().await.map(drop)
        }
        Read::OrderByLongPath => {
            let ordered = find.order_by_path("only_kid.owner.name", Order::Desc);
            ordered.all().await.map(drop)
        }
        Read::ContainPath => {
            let find = find.contain_path("kids.owner").contain_path("owner");
            find.all().await.map(drop)
        }
        Read::ContainPathOfTags => find.contain_path("tags").first().await.map(drop),
        Read::ChunkPath => {
            let find = find.filter_path(named()).contain_path("found.owner");
            let mut chunks = find.chunk_by_id(2)?;
            while chunks.next_page().await?.is_some() {}
            Ok(())
        }
        Read::Subquery => find.subquery(parents::Column::Id).await.map(drop),
        Read::IntoSelect => find.into_select().await.map(drop),
        Read::SubqueryPath => {
            let find = find.filter_path(named());
            find.subquery(parents::Column::Id).await.map(drop)
        }
        Read::IntoSelectPath => {
            let find = find.filter_path(named());
            let ordered = find.order_by_path("owner.name", Order::Asc);
            ordered.into_select().await.map(drop)
        }
        Read::Scope => repo.scope(Action::Edit).await.map(drop),
        Read::Can => repo.can(Action::Edit).await.map(drop),
        Read::Columns => repo.column_access().await.map(drop),
        Read::ToJson => {
            let rows: Vec<_> = rows.iter().cloned().map(Into::into).collect();
            repo.to_json(&rows).await.map(drop)
        }
        Read::ToJsonOne => repo.to_json_one(&rows[0].clone().into()).await.map(drop),
        Read::Schema => repo.schema().await.map(drop),
        Read::Patch => {
            let input = columns(json!({"name": "changed"}));
            repo.patch(Some(PARENT), &input).await.map(drop)
        }
    }
}

/// What runs no statement itself does not tell, and the transaction is not committed either.
#[tokio::test]
async fn no_read_of_rows_succeeds_after_a_failed_statement_that_a_hook_ignored() {
    let db = db().await;
    create_tables(&db).await;
    reset(&db).await;
    let rows = parents::Entity::find().all(&*db).await.unwrap();
    let mut wrong = Vec::new();
    let mut hooks = BTreeSet::new();
    let reads = READS_OF_ROWS.map(|op| (op, "db"));
    for (op, expected) in reads
        .into_iter()
        .chain(READS_OF_NO_ROW.map(|op| (op, "ok")))
    {
        let (ctx, script) = context_with(&db, "", Script::default());
        read(&ctx, op, &rows).await.unwrap();
        for (number, hook) in script.calls().into_iter().enumerate() {
            let ignoring = Script {
                turn: Turn::Call(number),
                act: Act::IgnoreFailedStatement,
                ..Default::default()
            };
            let (ctx, _) = context_with(&db, "", ignoring);
            let tx = ctx.begin().await.unwrap();
            let result = outcome(read(&tx, op, &rows).await);
            let commits = tx.commit().await.is_ok();
            // Making the condition on a target can tell, although it runs no statement.
            let may_tell = matches!(op, Read::SubqueryPath | Read::IntoSelectPath);
            if result != expected && !(may_tell && result == "db") || commits {
                wrong.push(format!("{op:?} after {hook}: {result}, commits: {commits}"));
            }
            hooks.insert(hook.split_once('.').unwrap().1.to_string());
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
    let every = [
        "before_find",
        "can",
        "column_access",
        "finder",
        "label",
        "row_access",
    ];
    assert_eq!(Vec::from_iter(hooks), every);
}

/// The write succeeds, and only reading the row back fails. Such a row makes every list that has it
/// fail, so a transaction does not keep it.
#[tokio::test]
async fn no_operation_commits_a_row_that_cannot_be_read_back() {
    let db = db().await;
    create_tables(&db).await;
    let mut wrong = Vec::new();
    for op in OPS {
        let trap = match op {
            // No row is left.
            Purge | Detach | DetachAll => continue,
            Insert | PatchNew | Update | UpdateIf | PatchOld => "named",
            AddKid | ChangeKid | AddOne | ChangeOne => "named",
            ChangeLink | AttachWith | SyncWith => "named",
            Touch => "touched",
            Delete | DeleteKid | DeleteKids | DeleteOne => "deleted",
            Restore => "restored",
            Select | Clear => "owned",
            ReleaseKid | ReleaseOne => "released",
            Attach | Sync => "linked",
        };
        let seed = async || {
            reset(&db).await;
            // A row with one of the others could not be read before the operation.
            if !matches!(trap, "restored" | "linked") {
                for table in ["parents", "kids", "links"] {
                    let of_table = "active = TRUE";
                    let rows = if table == "links" { "1 = 1" } else { of_table };
                    let set = format!("UPDATE {table} SET trap = '{trap}' WHERE {rows}");
                    sql(&db, &set).await;
                }
            } else if trap == "restored" {
                let set = format!("UPDATE parents SET trap = '{trap}' WHERE id = {DELETED_PARENT}");
                sql(&db, &set).await;
            }
        };
        seed().await;
        let seeded = all_rows(&db).await;
        let (ctx, _) = context_with(&db, trap, Script::default());
        let tx = ctx.begin().await.unwrap();
        let result = outcome(run(&tx, op, None).await);
        let commits = tx.commit().await.is_ok();
        let left = all_rows(&db).await;
        if result != "db" || commits || left != seeded {
            let rows = difference(&seeded, &left);
            wrong.push(format!("{op:?}: {result}, commits: {commits}\n    {rows}"));
        }
        // Without a transaction it stays.
        let result = outcome(run(&ctx, op, None).await);
        if result != "db" || all_rows(&db).await == seeded {
            wrong.push(format!("{op:?}, alone: {result}"));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// Whether the caller or `before_save` sets it.
#[tokio::test]
async fn every_save_checks_a_foreign_key_that_changes() {
    let db = db().await;
    create_tables(&db).await;
    let mut wrong = Vec::new();
    for by_hook in [false, true] {
        let others = [Select, Clear, ReleaseKid, ReleaseOne, Attach, Sync];
        let others = others.into_iter().filter(|_| by_hook);
        for op in SAVES.into_iter().chain(others) {
            for (owner, denies_owners) in [
                (NEW_OWNER, false),
                (NEW_OWNER, true),
                (OUTSIDE_OWNER, false),
                (LEFT_OUT_OWNER, false),
                (DELETED_OWNER, false),
                (NO_OWNER, false),
            ] {
                for in_transaction in [false, true] {
                    reset(&db).await;
                    let script = Script {
                        denies_owners,
                        owner: by_hook.then_some(owner),
                        ..Default::default()
                    };
                    let given = (!by_hook).then_some(owner);
                    let (result, calls, left) =
                        run_and_commit(&db, in_transaction, op, given, script).await;
                    let is_visible = owner == NEW_OWNER && !denies_owners;
                    let is_written = left.iter().any(|row| {
                        !row.starts_with("owners") && row.contains(&format!("\"owner_id\":{owner}"))
                    });
                    let is_saved = calls.iter().any(|hook| hook.ends_with("after_save"));
                    let is_right = if is_visible {
                        result == "ok" && is_written
                    } else if denies_owners && matches!(op, Select | Clear) {
                        // The association itself needs the owners.
                        result == "forbidden" && !is_written
                    } else {
                        result.contains("owner_id: invalid_ref") && !is_written && !is_saved
                    };
                    if !is_right {
                        wrong.push(format!(
                            "{op:?} to {owner}, denied: {denies_owners}, by a hook: {by_hook}, in a \
                             transaction: {in_transaction}: {result}"
                        ));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// Only a purge takes a row in either state.
#[tokio::test]
async fn a_row_that_a_hook_deletes_or_restores_is_not_written() {
    const SOFT_DELETE: &str = "UPDATE parents SET active = FALSE WHERE id = 2000000";
    const DELETE: &str = "DELETE FROM parents WHERE id = 2000000";
    const RESTORE: &str = "UPDATE parents SET active = TRUE WHERE id = 2000003";
    const DELETE_THE_DELETED: &str = "DELETE FROM parents WHERE id = 2000003";
    let db = db().await;
    create_tables(&db).await;
    let mut wrong = Vec::new();
    let mut cells = vec![
        (Purge, "parents.before_delete", SOFT_DELETE, "ok"),
        (Restore, "parents.before_restore", RESTORE, "not found"),
        (
            Restore,
            "parents.before_restore",
            DELETE_THE_DELETED,
            "not found",
        ),
        (Purge, "parents.before_delete", DELETE, "not found"),
    ];
    for sql in [SOFT_DELETE, DELETE] {
        cells.push((Delete, "parents.before_delete", sql, "not found"));
        cells.push((UpdateIf, "parents.before_save", sql, "conflict"));
        for op in [Update, PatchOld, Select, Clear] {
            cells.push((op, "parents.before_save", sql, "not found"));
        }
    }
    for (op, hook, statement, expected) in cells {
        for in_transaction in [false, true] {
            reset(&db).await;
            sql(&db, statement).await;
            let mut after_hook = all_rows(&db).await;
            if expected == "ok" {
                after_hook.retain(|row| !row.contains(&format!("\"id\":{PARENT},")));
            }
            reset(&db).await;
            let script = Script {
                turn: Turn::Hook(hook),
                act: Act::Run(statement),
                ..Default::default()
            };
            let (result, calls, left) = run_and_commit(&db, in_transaction, op, None, script).await;
            let is_done = calls.last().is_some_and(|hook| hook.ends_with("observer"));
            if result != expected || left != after_hook || is_done != (expected == "ok") {
                let rows = difference(&after_hook, &left);
                wrong.push(format!("{op:?} after {statement}: {result}\n    {rows}"));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// The others are left as they are, and no hook of a write runs.
#[tokio::test]
async fn one_hidden_row_refuses_an_operation_on_the_whole_set() {
    let of_kids: &[Op] = &[DeleteKids];
    let of_links: &[Op] = &[DetachAll, Sync, SyncWith];
    let of_one: &[Op] = &[ChangeOne, DeleteOne, ReleaseOne];
    let second_kid = format!(
        "INSERT INTO kids (id, parent_id, name, mark, active, modified, trap) \
         SELECT id + 1, parent_id, name, 'MARK', active, modified, trap FROM kids \
         WHERE id = {}",
        KID + 3
    );
    let mark = |table: &str, id: i64| format!("UPDATE {table} SET mark = 'MARK' WHERE id = {id}");
    let db = db().await;
    create_tables(&db).await;
    let mut wrong = Vec::new();
    for (ops, hide, expected) in [
        (of_kids, mark("kids", KID + 1), "forbidden"),
        (of_links, mark("links", LINK), "forbidden"),
        (of_links, mark("links", LINK + 1), "forbidden"),
        (&of_links[1..], mark("tags", TAG), "forbidden"),
        (&of_links[1..], mark("tags", TAG + 1), "forbidden"),
        // It takes the links whatever their tags are.
        (&of_links[..1], mark("tags", TAG), "ok"),
        (of_one, mark("kids", KID + 3), "forbidden"),
        (of_one, second_kid, "usage"),
    ] {
        for mark in ["outside", "left out"] {
            for &op in ops {
                reset(&db).await;
                sql(&db, &hide.replace("MARK", mark)).await;
                let before = all_rows(&db).await;
                let (result, calls, left) =
                    run_and_commit(&db, false, op, None, Script::default()).await;
                let is_written = left != before || calls.iter().any(|hook| is_around_a_write(hook));
                if result != expected || is_written != (expected == "ok") {
                    let rows = difference(&before, &left);
                    wrong.push(format!("{op:?} after {hide} {mark}: {result}\n    {rows}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// The targets are checked before the first write, and the parent before the first pair is added.
/// Two inserts of the pairs themselves check them twice.
#[tokio::test]
async fn a_pair_is_linked_although_a_hook_of_an_earlier_one_takes_its_ends_away() {
    let last = TAG + 3;
    let db = db().await;
    create_tables(&db).await;
    let mut wrong = Vec::new();
    for (field, statement) in [
        (
            "tag_id",
            "UPDATE tags SET active = FALSE WHERE id = 4000003",
        ),
        (
            "tag_id",
            "UPDATE tags SET mark = 'outside' WHERE id = 4000003",
        ),
        ("tag_id", "DELETE FROM tags WHERE id = 4000003"),
        (
            "parent_id",
            "UPDATE parents SET active = FALSE WHERE id = 2000000",
        ),
        (
            "parent_id",
            "UPDATE parents SET mark = 'outside' WHERE id = 2000000",
        ),
        ("parent_id", "DELETE FROM parents WHERE id = 2000000"),
    ] {
        for (op, hook) in [
            ("attach", "links.after_save"),
            ("attach_with", "links.after_save"),
            ("sync", "links.after_save"),
            ("sync_with", "links.after_save"),
            ("insert", "links.after_save"),
            // Of a pair that is removed, before the others are added.
            ("sync", "links.after_delete"),
            ("sync_with", "links.after_delete"),
        ] {
            reset(&db).await;
            let script = Script {
                turn: Turn::Hook(hook),
                act: Act::Run(statement),
                ..Default::default()
            };
            let (ctx, _) = context_with(&db, "", script);
            let tags = ctx.repo::<Parents>().belongs_to_many(TAGS, PARENT);
            let ids = [TAG + 2, last];
            let pairs = || {
                ids.map(|tag| (tag, <links::ActiveModel as Default>::default()))
                    .into()
            };
            let result = match op {
                "attach" => tags.attach(ids.into()).await,
                "attach_with" => tags.attach_with(pairs()).await,
                "sync" => tags.sync(ids.into()).await,
                "sync_with" => tags.sync_with(pairs()).await,
                _ => {
                    let link = |tag| links::ActiveModel {
                        parent_id: Set(PARENT),
                        tag_id: Set(tag),
                        ..Default::default()
                    };
                    let repo = ctx.repo::<Links>();
                    repo.insert(link(ids[0])).await.unwrap();
                    repo.insert(link(last)).await.map(drop)
                }
            };
            let result = outcome(result);
            let to_last = links::Column::TagId.eq(last);
            let linked = links::Entity::find().filter(to_last).count(&*db).await;
            let is_linked = linked.unwrap() == 1;
            let refused = format!("{field}: invalid_ref");
            let is_checked_later =
                op == "insert" || (hook == "links.after_delete" && field == "parent_id");
            let is_right = if is_checked_later {
                result.contains(&refused) && !is_linked
            } else {
                result == "ok" && is_linked
            };
            if !is_right {
                wrong.push(format!(
                    "{op}, {statement} in {hook}: {result}, linked: {is_linked}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

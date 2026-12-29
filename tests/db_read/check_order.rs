//! The order in which an operation makes its checks: with two of them failing, it returns the error
//! of the earlier one and calls no function of a Dome that belongs to a later one.
//!
//! Every pair of faults an operation can meet is tried, each in a transaction that is rolled back.

use std::marker::PhantomData;
use std::sync::Arc;

use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, HasOneOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig, DomeEntity};
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::policy::{Action, ColumnAccess};
use cakedome::repo::{FindOptions, FindQuery, PathFilter, Repo, RepoError};
use cakedome::validate::ValidationInput;
use sea_orm::ActiveValue::{Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ActiveModelTrait, ColumnTrait, Condition, DatabaseConnection, ExprTrait, Order};

use crate::common::{Conventions, PlainDome, registry};
use crate::entities::{customers, logs, master_tags, order_items, order_tag_links, orders};
use crate::support::{
    Log, context, db, fail_a_statement, insert_customer, insert_item, insert_order, insert_tag,
    order_row, user,
};

/// What goes wrong, in the order an operation is to find it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Fault {
    /// The association is not the registered one, or is used twice.
    Declaration,
    /// A column cakedome sets, or another primary key, is given.
    Managed,
    /// Something failed in the transaction before.
    Transaction,
    /// `can` of the Dome itself. The permission methods and hooks fail with an error of their own.
    Can,
    /// `can(View)` of the associated Domes.
    Usable,
    /// `contain_path` names an association that is contained by its declaration too.
    ContainedByName,
    RowAccess,
    BeforeFind,
    /// No row has the id.
    Missing,
    /// The columns to write are read-only.
    Columns,
    /// The condition of `update_if` does not hold.
    Unmet,
    /// The target of `select` does not exist.
    Target,
    /// `can` of the Dome of the rows an association operation writes.
    Child,
    BeforeHook,
    /// `validate`, or for a restore a `unique` group.
    Invalid,
    AfterHook,
}

use Fault::*;

struct State {
    faults: Vec<Fault>,
    log: Log,
}

impl State {
    fn has(&self, fault: Fault) -> bool {
        self.faults.contains(&fault)
    }

    // Records the call `name`, which fails under `fault`.
    fn call(&self, name: &str, fault: Fault) -> Result<(), RepoError> {
        self.log.push(name);
        if self.has(fault) {
            return Err(RepoError::app(name.to_string()));
        }
        Ok(())
    }
}

struct Own(Arc<State>);

type Customers = Other<customers::Entity>;
type Items = Other<order_items::Entity>;
type Links = Other<order_tag_links::Entity>;
type Tags = Other<master_tags::Entity>;

impl Own {
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    const ITEMS: HasManyOf<Self, Items> = HasManyOf::new("items", order_items::Column::OrderId);
    const ONLY_ITEM: HasOneOf<Self, Items> =
        HasOneOf::new("only_item", order_items::Column::OrderId);
    const TAGS: ManyToManyOf<Self, Links, Tags> = ManyToManyOf::new(
        "tags",
        order_tag_links::Column::OrderId,
        order_tag_links::Column::TagId,
    );

    // The same under names that are not registered.
    const NO_CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("no_customer", orders::Column::CustomerId);
    const NO_ITEMS: HasManyOf<Self, Items> =
        HasManyOf::new("no_items", order_items::Column::OrderId);
    const NO_ONLY_ITEM: HasOneOf<Self, Items> =
        HasOneOf::new("no_only_item", order_items::Column::OrderId);
    const NO_TAGS: ManyToManyOf<Self, Links, Tags> = ManyToManyOf::new(
        "no_tags",
        order_tag_links::Column::OrderId,
        order_tag_links::Column::TagId,
    );
}

impl Items {
    const NO_TAG: BelongsToOf<Self, Tags> = BelongsToOf::new("no_tag", order_items::Column::TagId);
}

#[async_trait]
impl Dome for Own {
    type Entity = orders::Entity;

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .unique([orders::Column::Title])
            .association(Self::CUSTOMER)
            .association(Self::ITEMS)
            .association(Self::ONLY_ITEM)
            .association(Self::TAGS)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        vec!["items"]
    }

    async fn can(&self, _ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        self.0.call("can", Can)?;
        Ok(true)
    }

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        self.0.call("row_access", RowAccess)?;
        Ok(Condition::all())
    }

    async fn column_access(
        &self,
        _ctx: &Context,
    ) -> Result<ColumnAccess<orders::Entity>, RepoError> {
        self.0.log.push("column_access");
        Ok(if self.0.has(Columns) {
            ColumnAccess::all()
                .read_only(orders::Column::Title)
                .read_only(orders::Column::CustomerId)
        } else {
            ColumnAccess::all()
        })
    }

    async fn before_find(
        &self,
        _ctx: &Context,
        _query: &mut FindQuery<orders::Entity>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        self.0.call("before_find", BeforeFind)
    }

    async fn validate(
        &self,
        _input: &ValidationInput<'_, orders::Entity>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        self.0.log.push("validate");
        if self.0.has(Invalid) {
            errors.add("title", "ng", "使えない件名");
        }
        Ok(())
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        _am: &mut orders::ActiveModel,
        _mode: WriteMode,
        _before: Option<&orders::Model>,
    ) -> Result<(), RepoError> {
        self.0.call("before", BeforeHook)
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        _model: &orders::Model,
        _mode: WriteMode,
        _before: Option<&orders::Model>,
    ) -> Result<(), RepoError> {
        self.0.call("after", AfterHook)
    }

    async fn before_delete(&self, _ctx: &Context, _model: &orders::Model) -> Result<(), RepoError> {
        self.0.call("before", BeforeHook)
    }

    async fn after_delete(&self, _ctx: &Context, _model: &orders::Model) -> Result<(), RepoError> {
        self.0.call("after", AfterHook)
    }

    async fn before_restore(
        &self,
        _ctx: &Context,
        _model: &orders::Model,
    ) -> Result<(), RepoError> {
        self.0.call("before", BeforeHook)
    }

    async fn after_restore(&self, _ctx: &Context, _model: &orders::Model) -> Result<(), RepoError> {
        self.0.call("after", AfterHook)
    }
}

/// The Dome of an associated table.
struct Other<E> {
    state: Arc<State>,
    _entity: PhantomData<fn() -> E>,
}

impl<E> Other<E> {
    fn new(state: &Arc<State>) -> Self {
        Self {
            state: Arc::clone(state),
            _entity: PhantomData,
        }
    }
}

#[async_trait]
impl<E: DomeEntity> Dome for Other<E> {
    type Entity = E;

    async fn can(&self, _ctx: &Context, action: Action) -> Result<bool, RepoError> {
        match action {
            Action::View => self.state.call("other.can_view", Usable)?,
            _ => self.state.call("other.can_write", Child)?,
        }
        Ok(true)
    }

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        self.state.log.push("other.row_access");
        Ok(Condition::all())
    }

    async fn before_find(
        &self,
        _ctx: &Context,
        _query: &mut FindQuery<E>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        self.state.log.push("other.before_find");
        Ok(())
    }
}

/// The associations a read uses. With `Declaration`, the last one is wrong.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Uses {
    Has,
    DoesntHave,
    WithCount,
    Contain,
    Nested,
    Twice,
    HasAndContain,
    WithCountAndContain,
    ContainAndHas,
    DefaultAndContain,
    ContainPath,
    ContainPathAndContain,
    OrderByRelated,
    OrderByPathAndRelated,
    FilterPathAndHas,
}

#[derive(Clone, Copy, Debug)]
enum By {
    All,
    First,
    Count,
    Subquery,
    IntoSelect,
    Chunk,
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Read(Uses, By),
    Get,
    GetDetail,
    Load,
    Scope,
    Insert,
    Update,
    UpdateIf,
    Touch,
    Delete,
    Purge,
    Restore,
    Select,
    Clear,
    AddItem,
    ChangeItem,
    DeleteItem,
    DeleteItems,
    ReleaseItem,
    AddOnlyItem,
    ChangeOnlyItem,
    DeleteOnlyItem,
    ReleaseOnlyItem,
    Attach,
    Detach,
    DetachAll,
    Sync,
    ChangeLink,
    AttachWith,
    SyncWith,
}

use Op::*;

/// The faults an operation can meet.
fn faults(op: Op) -> Vec<Fault> {
    // The parent row of an association operation is read like that of `get`.
    let parent = [
        Declaration,
        Transaction,
        Can,
        Usable,
        RowAccess,
        BeforeFind,
        Missing,
    ];
    match op {
        // The name may be that of a user, who is not to learn what it stands for before `Usable`.
        Read(Uses::ContainPath, _) => [&parent[1..4], &[ContainedByName], &parent[4..6]].concat(),
        Read(..) => parent[..6].to_vec(),
        Get => vec![Transaction, Can, RowAccess, BeforeFind, Missing],
        GetDetail => parent[1..].to_vec(),
        Load => vec![Declaration, Transaction, Usable],
        Scope => vec![Transaction, Can, RowAccess, BeforeFind],
        Insert => vec![
            Managed,
            Transaction,
            Can,
            Columns,
            BeforeHook,
            Invalid,
            AfterHook,
        ],
        Update => vec![
            Managed,
            Transaction,
            Can,
            RowAccess,
            BeforeFind,
            Missing,
            Columns,
            BeforeHook,
            Invalid,
            AfterHook,
        ],
        UpdateIf => vec![
            Managed,
            Transaction,
            Can,
            RowAccess,
            BeforeFind,
            Missing,
            Columns,
            Unmet,
            BeforeHook,
            Invalid,
            AfterHook,
        ],
        Touch => vec![Transaction, Can, RowAccess, BeforeFind, Missing],
        Delete | Purge => vec![
            Transaction,
            Can,
            RowAccess,
            BeforeFind,
            Missing,
            BeforeHook,
            AfterHook,
        ],
        Restore => vec![
            Transaction,
            Can,
            RowAccess,
            BeforeFind,
            Missing,
            BeforeHook,
            Invalid,
            AfterHook,
        ],
        Select => vec![
            Declaration,
            Transaction,
            Can,
            Usable,
            RowAccess,
            BeforeFind,
            Missing,
            Columns,
            Target,
            BeforeHook,
            Invalid,
            AfterHook,
        ],
        Clear => [&parent[..], &[Columns]].concat(),
        AddItem | ChangeItem | AddOnlyItem | ChangeOnlyItem | ChangeLink | AttachWith
        | SyncWith => [&[Declaration, Managed], &parent[1..], &[Child]].concat(),
        DeleteItem | DeleteItems | DeleteOnlyItem | Attach | Detach | DetachAll | Sync => {
            [&parent[..], &[Child]].concat()
        }
        // The foreign key takes no NULL, which is found after the row.
        ReleaseItem | ReleaseOnlyItem => parent.to_vec(),
    }
}

/// The outcome of `op` under `fault`.
fn expected(op: Op, fault: Option<Fault>) -> &'static str {
    let Some(fault) = fault else {
        return match op {
            Clear => "customer: required",
            ReleaseItem => "items: required",
            ReleaseOnlyItem => "only_item: required",
            _ => "ok",
        };
    };
    match fault {
        Declaration | ContainedByName => "usage",
        Managed => "managed column",
        Transaction => "db",
        Can => "can",
        Usable => "other.can_view",
        RowAccess => "row_access",
        BeforeFind => "before_find",
        Missing => "not found",
        Columns => "forbidden",
        Unmet => "conflict",
        Target => "customer: invalid_ref",
        Child => "other.can_write",
        BeforeHook => "before",
        Invalid if matches!(op, Restore) => "title: unique",
        Invalid => "title: ng",
        AfterHook => "after",
    }
}

/// The first fault that can come from a function of a Dome or lies before all calls of it: it must
/// not be called when an earlier one is found.
fn stage(op: Op, call: &str) -> Fault {
    let reads_the_foreign_key = match op {
        Read(uses, _) => !matches!(
            uses,
            Uses::Has | Uses::DoesntHave | Uses::WithCount | Uses::FilterPathAndHas
        ),
        Select | Clear => true,
        _ => false,
    };
    match call {
        "can" => Can,
        "row_access" => RowAccess,
        "before_find" => BeforeFind,
        "column_access" if reads_the_foreign_key => Usable,
        "column_access" => Columns,
        "before" => BeforeHook,
        "validate" => Invalid,
        "after" => AfterHook,
        // The check of a reference that a save writes.
        _ if matches!(op, Insert) => Invalid,
        "other.can_view" => Usable,
        _ if matches!(op, Select) => Target,
        _ if matches!(op, Read(..) | GetDetail | Load) => Missing,
        _ => Child,
    }
}

fn outcome(result: Result<(), RepoError>) -> String {
    match result {
        Ok(()) => "ok".to_string(),
        Err(RepoError::Usage(_)) => "usage".to_string(),
        Err(RepoError::ManagedColumn(_)) => "managed column".to_string(),
        Err(RepoError::Db(_)) => "db".to_string(),
        Err(RepoError::App(error)) => error.to_string(),
        Err(RepoError::NotFound) => "not found".to_string(),
        Err(RepoError::Forbidden) => "forbidden".to_string(),
        Err(RepoError::Conflict) => "conflict".to_string(),
        Err(RepoError::Validation(errors)) => errors
            .0
            .iter()
            .flat_map(|(field, list)| list.iter().map(move |e| format!("{field}: {}", e.code)))
            .collect::<Vec<_>>()
            .join(", "),
        Err(other) => format!("{other:?}"),
    }
}

struct Seed {
    customer: i64,
    new_customer: i64,
    row: orders::Model,
    order: i64,
    without_item: i64,
    deleted: i64,
    /// Deleted, with the title of `order`.
    deleted_twin: i64,
    item: i64,
    tag: i64,
    new_tag: i64,
}

const NO_ROW: i64 = 999_999;

async fn seed(db: &DatabaseConnection) -> Seed {
    let customer = insert_customer(db, "顧客", true).await.id;
    let new_customer = insert_customer(db, "新しい顧客", true).await.id;
    let row = insert_order(db, customer, "注文").await;
    let order = row.id;
    let without_item = insert_order(db, customer, "明細なし").await.id;
    let mut deleted = Vec::new();
    for title in ["削除済み", "注文"] {
        let row = orders::ActiveModel {
            is_active: Set(false),
            ..order_row(customer, title)
        };
        deleted.push(row.insert(db).await.unwrap().id);
    }
    let item = insert_item(db, order, "明細", 0).await.id;
    let tag = insert_tag(db, "a", true).await.id;
    let new_tag = insert_tag(db, "b", true).await.id;
    order_tag_links::ActiveModel {
        order_id: Set(order),
        tag_id: Set(tag),
        ..Default::default()
    }
    .insert(db)
    .await
    .unwrap();
    Seed {
        customer,
        new_customer,
        row,
        order,
        without_item,
        deleted: deleted[0],
        deleted_twin: deleted[1],
        item,
        tag,
        new_tag,
    }
}

macro_rules! read {
    ($find:expr, $by:expr) => {
        match $by {
            By::All => $find.all().await.map(drop),
            By::First => $find.first().await.map(drop),
            By::Count => $find.count().await.map(drop),
            By::Subquery => $find.subquery(orders::Column::Id).await.map(drop),
            By::IntoSelect => $find.into_select().await.map(drop),
            By::Chunk => $find.chunk_by_id(10)?.next_page().await.map(drop),
        }
    };
}

async fn read(repo: &Repo<'_, Own>, uses: Uses, by: By, wrong: bool) -> Result<(), RepoError> {
    let find = repo.find();
    let items = if wrong { Own::NO_ITEMS } else { Own::ITEMS };
    let customer = if wrong {
        Own::NO_CUSTOMER
    } else {
        Own::CUSTOMER
    };
    match uses {
        Uses::Has => read!(find.has(items), by),
        Uses::DoesntHave => read!(find.doesnt_have(items), by),
        Uses::WithCount => read!(find.with_count(items), by),
        Uses::Contain => read!(find.contain(customer), by),
        Uses::Nested if wrong => read!(find.contain(Own::ITEMS.with(Items::NO_TAG)), by),
        Uses::Twice if wrong => read!(find.contain(Own::ITEMS).contain(Own::ITEMS), by),
        Uses::Nested | Uses::Twice => read!(find.contain(Own::ITEMS), by),
        Uses::HasAndContain => read!(find.has(Own::ITEMS).contain(customer), by),
        Uses::WithCountAndContain => read!(find.with_count(Own::ITEMS).contain(customer), by),
        Uses::ContainAndHas => read!(find.contain(Own::CUSTOMER).has(items), by),
        Uses::DefaultAndContain if wrong => {
            read!(find.contain_default().contain(Own::ITEMS), by)
        }
        Uses::DefaultAndContain => read!(find.contain_default().contain(Own::CUSTOMER), by),
        Uses::ContainPath if wrong => {
            read!(find.contain(Own::ITEMS).contain_path("items"), by)
        }
        Uses::ContainPath => read!(find.contain_path("items"), by),
        Uses::ContainPathAndContain => read!(find.contain_path("items").contain(customer), by),
        Uses::OrderByRelated => {
            let id = customers::Column::Id;
            read!(find.order_by_related(customer, id, Order::Asc), by)
        }
        Uses::FilterPathAndHas => {
            let named = PathFilter::any().column("items.name", |name| name.is_not_null());
            read!(find.filter_path(named).has(items), by)
        }
        Uses::OrderByPathAndRelated => {
            let find = find.order_by_path("only_item.name", Order::Asc);
            let id = customers::Column::Id;
            read!(find.order_by_related(customer, id, Order::Asc), by)
        }
    }
}

async fn call(ctx: &Context, seed: &Seed, op: Op, faults: &[Fault]) -> Result<(), RepoError> {
    let has = |fault: Fault| faults.contains(&fault);
    let repo = ctx.repo::<Own>();
    let wrong = has(Declaration) || has(ContainedByName);
    let id = match op {
        _ if has(Missing) => NO_ROW,
        Restore if has(Invalid) => seed.deleted_twin,
        Restore => seed.deleted,
        AddOnlyItem => seed.without_item,
        _ => seed.order,
    };
    let title = |title: &str| orders::ActiveModel {
        title: Set(title.to_string()),
        ..Default::default()
    };
    let item = || {
        let mut am = order_items::ActiveModel {
            name: Set("変えた明細".to_string()),
            ..Default::default()
        };
        if has(Managed) {
            am.order_id = Set(-1);
        }
        am
    };
    let items = if wrong { Own::NO_ITEMS } else { Own::ITEMS };
    let items = repo.has_many(items, id);
    let only_item = if wrong {
        Own::NO_ONLY_ITEM
    } else {
        Own::ONLY_ITEM
    };
    let only_item = repo.has_one(only_item, id);
    let customer = if wrong {
        Own::NO_CUSTOMER
    } else {
        Own::CUSTOMER
    };
    let customer = repo.belongs_to(customer, id);
    let tags = if wrong { Own::NO_TAGS } else { Own::TAGS };
    let tags = repo.belongs_to_many(tags, id);
    match op {
        Read(uses, by) => read(&repo, uses, by, wrong).await,
        Get => repo.get(id).await.map(drop),
        GetDetail => repo.get_detail(id).await.map(drop),
        Load => {
            let items = if wrong { Own::NO_ITEMS } else { Own::ITEMS };
            repo.load(std::slice::from_ref(&seed.row), items)
                .await
                .map(drop)
        }
        Scope => repo.scope(Action::Edit).await.map(drop),
        Insert => {
            let mut am = title("新しい注文");
            am.customer_id = Set(seed.customer);
            if has(Managed) {
                am.is_active = Set(false);
            }
            repo.insert(am).await.map(drop)
        }
        Update => {
            let mut am = title("変えた注文");
            if has(Managed) {
                am.id = Set(id + 1);
            }
            repo.update(id, am).await.map(drop)
        }
        UpdateIf => {
            let mut am = title("変えた注文");
            am.id = Unchanged(id);
            if has(Managed) {
                am.is_active = Set(false);
            }
            let now = if has(Unmet) { "違う件名" } else { "注文" };
            repo.update_if(id, am, orders::Column::Title.eq(now))
                .await
                .map(drop)
        }
        Touch => repo.touch(id).await.map(drop),
        Delete => repo.delete(id).await,
        Purge => repo.purge(id).await,
        Restore => repo.restore(id).await.map(drop),
        Select => {
            let target = if has(Target) {
                NO_ROW
            } else {
                seed.new_customer
            };
            customer.select(target).await.map(drop)
        }
        Clear => customer.clear().await.map(drop),
        AddItem => items.insert(item()).await.map(drop),
        ChangeItem => items.update(seed.item, item()).await.map(drop),
        DeleteItem => items.delete(seed.item).await,
        DeleteItems => items.delete_all().await,
        ReleaseItem => items.nullify(seed.item).await,
        AddOnlyItem => only_item.insert(item()).await.map(drop),
        ChangeOnlyItem => only_item.update(item()).await.map(drop),
        DeleteOnlyItem => only_item.delete().await,
        ReleaseOnlyItem => only_item.nullify().await,
        Attach => tags.attach(vec![seed.new_tag]).await,
        Detach => tags.detach(vec![seed.tag]).await,
        DetachAll => tags.detach_all().await,
        Sync => tags.sync(vec![seed.new_tag]).await,
        ChangeLink => {
            let mut am = <order_tag_links::ActiveModel as ActiveModelTrait>::default();
            if has(Managed) {
                am.order_id = Set(-1);
            }
            tags.update_join(seed.tag, am).await.map(drop)
        }
        AttachWith | SyncWith => {
            let mut am = <order_tag_links::ActiveModel as ActiveModelTrait>::default();
            if has(Managed) {
                am.order_id = Set(-1);
            }
            let pairs = vec![(seed.new_tag, am)];
            if matches!(op, AttachWith) {
                tags.attach_with(pairs).await
            } else {
                tags.sync_with(pairs).await
            }
        }
    }
}

/// Runs `op` in a transaction that is rolled back; returns the outcome and the functions called.
async fn run(
    db: &DatabaseConnection,
    seed: &Seed,
    op: Op,
    faults: &[Fault],
) -> (String, Vec<String>) {
    let (ctx, state) = context_with(db, faults);
    let tx = ctx.begin().await.unwrap();
    if faults.contains(&Transaction) {
        fail_a_statement(&tx).await;
    }
    let result = call(&tx, seed, op, faults).await;
    let calls = state.log.take();
    let _ = tx.rollback().await;
    (outcome(result), calls)
}

fn context_with(db: &DatabaseConnection, faults: &[Fault]) -> (Context, Arc<State>) {
    let state = Arc::new(State {
        faults: faults.to_vec(),
        log: Log::default(),
    });
    let mut r = registry();
    r.add(Own(Arc::clone(&state)));
    r.add(Customers::new(&state)).conventions();
    r.add(Items::new(&state)).conventions();
    r.add(Links::new(&state)).conventions();
    r.add(Tags::new(&state)).conventions();
    r.add(PlainDome::<logs::Entity>::new()).conventions();
    r.verify();
    (context(db, user(&["*"]), r), state)
}

/// Tries `op` without a fault, with each one and with each pair.
async fn check(ops: Vec<Op>) {
    let db = db().await;
    let seed = seed(&db).await;
    let mut wrong = Vec::new();
    for op in ops {
        let faults = faults(op);
        let mut cases = vec![Vec::new()];
        for (i, first) in faults.iter().enumerate() {
            cases.push(vec![*first]);
            cases.extend(faults[i + 1..].iter().map(|later| vec![*first, *later]));
        }
        for case in cases {
            let first = case.first().copied();
            let (actual, calls) = run(&db, &seed, op, &case).await;
            let expected = expected(op, first);
            let late = |call: &String| first.is_some_and(|first| stage(op, call) > first);
            let own: Vec<Fault> = calls
                .iter()
                .filter(|call| !call.starts_with("other."))
                .map(|call| stage(op, call))
                .collect();
            if actual != expected || calls.iter().any(late) || !own.is_sorted() {
                wrong.push(format!(
                    "{op:?} with {case:?}: expected {expected:?}, got {actual:?} after {calls:?}"
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} cases differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[tokio::test]
async fn a_read_returns_the_error_of_the_first_check_that_fails() {
    use Uses::*;
    let mut ops = vec![Get, GetDetail, Load, Scope];
    for uses in [
        Has,
        DoesntHave,
        WithCount,
        OrderByRelated,
        OrderByPathAndRelated,
        FilterPathAndHas,
    ] {
        ops.extend([By::Count, By::Subquery, By::IntoSelect].map(|by| Read(uses, by)));
    }
    for uses in [
        Has,
        DoesntHave,
        WithCount,
        Contain,
        Nested,
        Twice,
        HasAndContain,
        WithCountAndContain,
        ContainAndHas,
        DefaultAndContain,
        ContainPath,
        ContainPathAndContain,
        FilterPathAndHas,
    ] {
        ops.extend([By::All, By::First, By::Chunk].map(|by| Read(uses, by)));
    }
    // The pages follow the primary key and take no order.
    for uses in [OrderByRelated, OrderByPathAndRelated] {
        ops.extend([By::All, By::First].map(|by| Read(uses, by)));
    }
    check(ops).await;
}

#[tokio::test]
async fn a_write_returns_the_error_of_the_first_check_that_fails() {
    check(vec![
        Insert, Update, UpdateIf, Touch, Delete, Purge, Restore, Select, Clear,
    ])
    .await;
}

#[tokio::test]
async fn an_association_operation_returns_the_error_of_the_first_check_that_fails() {
    check(ASSOCIATION_WRITES.to_vec()).await;
}

const ASSOCIATION_WRITES: [Op; 16] = [
    AddItem,
    ChangeItem,
    DeleteItem,
    DeleteItems,
    ReleaseItem,
    AddOnlyItem,
    ChangeOnlyItem,
    DeleteOnlyItem,
    ReleaseOnlyItem,
    Attach,
    Detach,
    DetachAll,
    Sync,
    ChangeLink,
    AttachWith,
    SyncWith,
];

#[tokio::test]
async fn a_write_refused_for_a_mistake_in_the_code_leaves_the_transaction_usable() {
    let db = db().await;
    let seed = seed(&db).await;
    let mut wrong = Vec::new();
    let writes = [Insert, Update, UpdateIf, Select, Clear];
    for op in writes.into_iter().chain(ASSOCIATION_WRITES) {
        for fault in faults(op) {
            if fault > Managed {
                break;
            }
            let (ctx, _) = context_with(&db, &[fault]);
            let tx = ctx.begin().await.unwrap();
            let refused = outcome(call(&tx, &seed, op, &[fault]).await);
            assert_eq!(refused, expected(op, Some(fault)), "{op:?}");
            let read = tx.repo::<Own>().get(seed.order).await;
            let committed = tx.commit().await;
            if read.is_err() || committed.is_err() {
                wrong.push(format!("{op:?} with {fault:?}: {read:?}, {committed:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

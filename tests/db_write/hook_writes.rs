//! What the hooks of a read and of a save write besides, such as an audit record: it stays unless the
//! application rolls back.

use std::time::Duration;

use cakedome::Context;
use cakedome::association::{BelongsToOf, FinderFuture, HasManyOf, LoadQuery};
use cakedome::dome::{Dome, DomeConfig, VirtualField, VirtualFuture};
use cakedome::marshal::{FieldErrors, WriteMode};
use cakedome::policy::{Action, ColumnAccess};
use cakedome::repo::{FindOptions, FindQuery, RepoError};
use cakedome::validate::ValidationInput;
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::DateTimeUtc;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{ActiveModelTrait, Condition, DatabaseConnection, EntityTrait, QueryOrder};
use tokio::sync::Notify;
use tokio::time::timeout;

use crate::common::{Conventions, PlainDome, registry};
use crate::entities::{customer_notes, customers, logs, master_tags, order_items, orders};
use crate::support::{
    db, insert_customer, insert_item, insert_note, insert_order_of_new_customer, new_customer,
    system_context,
};

type Logs = PlainDome<logs::Entity>;
type Items = PlainDome<order_items::Entity>;

/// Where in the read of an order the hook writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Can,
    RowAccess,
    ColumnAccess,
    BeforeFind,
    Finder,
    VirtualField,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Write {
    Insert,
    Update,
    Touch,
    Delete,
    InsertOfParent,
    Select,
    /// An insert that is not permitted.
    Refused,
}

/// What the hook does after its write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Then {
    Fail,
    /// Returns the result of the write.
    Return,
    Ignore,
}

/// Extension: one hook, and the rows that it writes.
#[derive(Clone, Copy, Debug)]
struct Hook {
    place: Place,
    write: Write,
    then: Then,
    in_own_transaction: bool,
    log: i64,
    customer: i64,
    note: i64,
}

fn log(message: &str) -> logs::ActiveModel {
    logs::ActiveModel {
        message: Set(message.to_string()),
        ..Default::default()
    }
}

impl Hook {
    async fn write(&self, ctx: &Context) -> Result<(), RepoError> {
        let logs = ctx.repo::<Logs>();
        let customers = ctx.repo::<Customers>();
        match self.write {
            Write::Insert => logs.insert(log("new")).await.map(drop),
            Write::Update => logs.update(self.log, log("changed")).await.map(drop),
            Write::Touch => customers.touch(self.customer).await.map(drop),
            Write::Delete => logs.delete(self.log).await,
            Write::InsertOfParent => {
                let note = customer_notes::ActiveModel {
                    body: Set("new".to_string()),
                    ..Default::default()
                };
                let notes = customers.has_many(Customers::NOTES, self.customer);
                notes.insert(note).await.map(drop)
            }
            Write::Select => {
                let notes = ctx.repo::<Notes>();
                let customer = notes.belongs_to(Notes::CUSTOMER, self.note);
                customer.select(self.customer).await.map(drop)
            }
            Write::Refused => {
                let tag = master_tags::ActiveModel {
                    code: Set("refused".to_string()),
                    name: Set("refused".to_string()),
                    is_active: Set(true),
                    ..Default::default()
                };
                ctx.repo::<Tags>().insert(tag).await.map(drop)
            }
        }
    }

    async fn run(ctx: &Context, place: Place) -> Result<(), RepoError> {
        let Some(hook) = ctx.extension::<Hook>().filter(|hook| hook.place == place) else {
            return Ok(());
        };
        let written = if hook.in_own_transaction {
            let own = ctx.begin().await?;
            let written = hook.write(&own).await;
            own.finish(written).await
        } else {
            hook.write(ctx).await
        };
        match hook.then {
            Then::Fail => written.and(Err(RepoError::app("no more reads"))),
            Then::Return => written,
            Then::Ignore => Ok(()),
        }
    }
}

struct Customers;

impl Customers {
    const NOTES: HasManyOf<Self, Notes> =
        HasManyOf::new("notes", customer_notes::Column::CustomerId);
}

impl Dome for Customers {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(t: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        t.conventions().association(Self::NOTES)
    }
}

struct Notes;

impl Notes {
    const CUSTOMER: BelongsToOf<Self, Customers> =
        BelongsToOf::new("customer", customer_notes::Column::CustomerId);
}

impl Dome for Notes {
    type Entity = customer_notes::Entity;

    crate::common::can_by_user!();

    fn initialize(
        t: DomeConfig<'_, customer_notes::Entity>,
    ) -> DomeConfig<'_, customer_notes::Entity> {
        t.conventions().association(Self::CUSTOMER)
    }
}

/// Nobody may add one.
struct Tags;

#[async_trait]
impl Dome for Tags {
    type Entity = master_tags::Entity;

    async fn can(&self, _ctx: &Context, action: Action) -> Result<bool, RepoError> {
        Ok(action != Action::Add)
    }
}

fn finder(ctx: &Context, query: LoadQuery<Items>) -> FinderFuture<'_, Items> {
    Box::pin(async move {
        Hook::run(ctx, Place::Finder).await?;
        Ok(query)
    })
}

fn label<'a>(ctx: &'a Context, row: &'a orders::Model) -> VirtualFuture<'a, String> {
    Box::pin(async move {
        Hook::run(ctx, Place::VirtualField).await?;
        Ok(row.title.clone())
    })
}

/// Read by the tests.
struct Orders;

impl Orders {
    const ITEMS: HasManyOf<Self, Items> =
        HasManyOf::new("items", order_items::Column::OrderId).finder(finder);
    const LABEL: VirtualField<orders::Entity, String> = VirtualField::new("label");
}

#[async_trait]
impl Dome for Orders {
    type Entity = orders::Entity;

    fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        t.conventions()
            .association(Self::ITEMS)
            .virtual_field(Self::LABEL, |f| f.value(label))
    }

    async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Hook::run(ctx, Place::Can).await?;
        Ok(true)
    }

    async fn row_access(&self, ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Hook::run(ctx, Place::RowAccess).await?;
        Ok(Condition::all())
    }

    async fn column_access(
        &self,
        ctx: &Context,
    ) -> Result<ColumnAccess<orders::Entity>, RepoError> {
        Hook::run(ctx, Place::ColumnAccess).await?;
        Ok(ColumnAccess::all())
    }

    async fn before_find(
        &self,
        ctx: &Context,
        _query: &mut FindQuery<orders::Entity>,
        _options: &FindOptions,
        _primary: bool,
    ) -> Result<(), RepoError> {
        if let Some(wait) = ctx.extension::<Wait>() {
            wait.reading.notify_one();
            wait.saved.notified().await;
        }
        Hook::run(ctx, Place::BeforeFind).await
    }
}

fn hook_context(db: &DatabaseConnection) -> Context {
    let mut r = registry();
    r.add(Customers);
    r.add(Notes);
    r.add(Logs::new());
    r.add(Tags);
    r.add(Items::new()).conventions();
    r.add(Orders);
    r.verify();
    system_context(db, r)
}

/// The rows a hook may write.
type Rows = (
    Vec<logs::Model>,
    Vec<(i64, DateTimeUtc)>,
    Vec<(String, Option<i64>)>,
);

async fn rows(db: &DatabaseConnection) -> Rows {
    let logs = logs::Entity::find().order_by_asc(logs::Column::Id);
    let customers = customers::Entity::find().order_by_asc(customers::Column::Id);
    let notes = customer_notes::Entity::find().order_by_asc(customer_notes::Column::Id);
    let customers = customers.all(db).await.unwrap();
    let notes = notes.all(db).await.unwrap();
    (
        logs.all(db).await.unwrap(),
        customers.iter().map(|row| (row.id, row.modified)).collect(),
        notes
            .into_iter()
            .map(|row| (row.body, row.customer_id))
            .collect(),
    )
}

/// A hook with rows of its own to write.
async fn hook(db: &DatabaseConnection, place: Place, write: Write, then: Then) -> Hook {
    Hook {
        place,
        write,
        then,
        in_own_transaction: false,
        log: log("old").insert(db).await.unwrap().id,
        customer: insert_customer(db, "customer", true).await.id,
        note: insert_note(db, None, "old").await.id,
    }
}

/// Passes every place.
async fn read(ctx: &Context) -> Result<(), RepoError> {
    let repo = ctx.repo::<Orders>();
    let rows = repo.find().contain(Orders::ITEMS).all().await?;
    repo.to_json(&rows).await?;
    Ok(())
}

fn is_error_of_the_hook<T>(result: &Result<T, RepoError>) -> bool {
    matches!(result, Err(RepoError::App(error)) if error.to_string() == "no more reads")
}

#[tokio::test]
async fn a_write_of_any_hook_of_a_failed_read_is_undone_only_by_the_application() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "order").await;
    insert_item(&db, order.id, "item", 1).await;
    let mut wrong = Vec::new();

    for place in [
        Place::Can,
        Place::RowAccess,
        Place::ColumnAccess,
        Place::BeforeFind,
        Place::Finder,
        Place::VirtualField,
    ] {
        for write in [
            Write::Insert,
            Write::Update,
            Write::Touch,
            Write::Delete,
            Write::InsertOfParent,
            Write::Select,
        ] {
            let hook = hook(&db, place, write, Then::Fail).await;
            let hooked = hook_context(&db).with_extension(hook);
            let before = rows(&db).await;

            let tx = hooked.begin().await.unwrap();
            let in_transaction = read(&tx).await;
            tx.rollback().await.unwrap();
            let rolled_back = rows(&db).await == before;
            let outside = read(&hooked).await;
            let kept = rows(&db).await != before;

            let failed = is_error_of_the_hook(&in_transaction) && is_error_of_the_hook(&outside);
            if !(failed && rolled_back && kept) {
                wrong.push(format!(
                    "{place:?} {write:?}: {in_transaction:?}, {outside:?}, \
                     rolled back: {rolled_back}, kept: {kept}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[derive(Clone, Copy, Debug)]
enum End {
    NoTransaction,
    HookCommits,
    Rollback,
    Finish,
    Commit,
}

#[tokio::test]
async fn a_write_of_before_find_stays_as_the_application_ends_its_transaction() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "order").await;

    for op in ["get", "all", "touch"] {
        for (end, is_kept) in [
            (End::NoTransaction, true),
            (End::HookCommits, true),
            (End::Rollback, false),
            (End::Finish, false),
            (End::Commit, true),
        ] {
            let mut hook = hook(&db, Place::BeforeFind, Write::Insert, Then::Fail).await;
            hook.in_own_transaction = matches!(end, End::HookCommits);
            let hooked = hook_context(&db).with_extension(hook);
            let call = async |ctx: &Context| {
                let repo = ctx.repo::<Orders>();
                match op {
                    "get" => repo.get(order.id).await.map(drop),
                    "all" => repo.find().all().await.map(drop),
                    _ => repo.touch(order.id).await.map(drop),
                }
            };
            let before = rows(&db).await.0;

            let result = match end {
                End::NoTransaction | End::HookCommits => call(&hooked).await,
                End::Rollback | End::Finish | End::Commit => {
                    let tx = hooked.begin().await.unwrap();
                    let result = call(&tx).await;
                    match end {
                        End::Finish => tx.finish(result).await,
                        End::Commit => tx.commit().await.map_err(RepoError::from).and(result),
                        _ => tx.rollback().await.map_err(RepoError::from).and(result),
                    }
                }
            };

            assert!(is_error_of_the_hook(&result), "{op} {end:?}: {result:?}");
            let added = rows(&db).await.0.len() - before.len();
            assert_eq!(added, usize::from(is_kept), "{op} {end:?}");
        }
    }
    let now = orders::Entity::find_by_id(order.id).one(&*db).await;
    assert_eq!(now.unwrap(), Some(order), "touched");
}

#[tokio::test]
async fn a_read_goes_on_after_a_write_of_its_hook() {
    let db = db().await;
    let order = insert_order_of_new_customer(&db, "order").await;

    for in_transaction in [false, true] {
        for (write, then) in [
            (Write::Insert, Then::Return),
            (Write::Refused, Then::Return),
            (Write::Refused, Then::Ignore),
        ] {
            let hook = hook(&db, Place::BeforeFind, write, then).await;
            let hooked = hook_context(&db).with_extension(hook);
            let before = rows(&db).await.0;

            let read = if in_transaction {
                let tx = hooked.begin().await.unwrap();
                let read = tx.repo::<Orders>().get(order.id).await;
                tx.repo::<Logs>().insert(log("later")).await.unwrap();
                tx.commit().await.unwrap();
                read
            } else {
                hooked.repo::<Orders>().get(order.id).await
            };

            if (write, then) == (Write::Refused, Then::Return) {
                assert!(matches!(read, Err(RepoError::Forbidden)), "{read:?}");
            } else {
                assert_eq!(read.unwrap(), order);
            }
            let mut expected: Vec<&str> = Vec::new();
            if write == Write::Insert {
                expected.push("new");
            }
            if in_transaction {
                expected.push("later");
            }
            let after = rows(&db).await.0;
            let added = after[before.len()..].iter().map(|row| row.message.as_str());
            let added: Vec<&str> = added.collect();
            assert_eq!(added, expected, "{write:?} {then:?}");
        }
    }
    let tags = master_tags::Entity::find().all(&*db).await.unwrap();
    assert!(tags.is_empty(), "{tags:?}");
}

/// Extension: `before_find` of the orders waits until another save has ended.
#[derive(Default)]
struct Wait {
    reading: Notify,
    saved: Notify,
}

#[tokio::test]
async fn a_save_does_not_wait_for_an_overlapping_read_whose_before_find_waits() {
    let db = db().await;
    insert_order_of_new_customer(&db, "order").await;
    let ctx = hook_context(&db).with_extension(Wait::default());
    let read_and_save = async |ctx: &Context| {
        let wait = ctx.extension::<Wait>().unwrap();
        let orders = ctx.repo::<Orders>();
        let save = async {
            wait.reading.notified().await;
            let saved = ctx.repo::<Logs>().insert(log("saved")).await;
            wait.saved.notify_one();
            saved
        };
        let both = async { tokio::join!(orders.find().all(), save) };
        let (read, saved) = timeout(Duration::from_secs(5), both)
            .await
            .expect("the save waits for the read");
        assert_eq!(read.unwrap().len(), 1);
        saved.unwrap();
    };

    read_and_save(&ctx).await;
    let tx = ctx.begin().await.unwrap();
    read_and_save(&tx).await;
    tx.commit().await.unwrap();

    assert_eq!(rows(&db).await.0.len(), 2);
}

/// Saves a log in each of the hooks of a save, and fails after the last.
struct Logged;

#[async_trait]
impl Dome for Logged {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    async fn before_save(
        &self,
        ctx: &Context,
        _am: &mut customers::ActiveModel,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        ctx.repo::<Logs>().insert(log("before_save")).await?;
        Ok(())
    }

    async fn validate(
        &self,
        input: &ValidationInput<'_, customers::Entity>,
        _errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        input.ctx.repo::<Logs>().insert(log("validate")).await?;
        Ok(())
    }

    async fn after_save(
        &self,
        ctx: &Context,
        _model: &customers::Model,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        ctx.repo::<Logs>().insert(log("after_save")).await?;
        Err(RepoError::app("saved and logged"))
    }
}

#[tokio::test]
async fn the_hooks_of_a_save_save_without_waiting_for_it() {
    let db = db().await;
    let mut r = registry();
    r.add(Logged).conventions();
    r.add(Logs::new());
    r.verify();
    let ctx = system_context(&db, r);
    let save = async |ctx: &Context| {
        let customers = ctx.repo::<Logged>();
        let save = customers.insert(new_customer("customer"));
        let saved = timeout(Duration::from_secs(5), save).await;
        let saved = saved.expect("a hook waits for its save");
        assert!(matches!(saved, Err(RepoError::App(_))), "{saved:?}");
    };

    let tx = ctx.begin().await.unwrap();
    save(&tx).await;
    tx.rollback().await.unwrap();
    assert_eq!(rows(&db).await, (vec![], vec![], vec![]));

    save(&ctx).await;
    let (logs, customers, _) = rows(&db).await;
    let logs: Vec<&str> = logs.iter().map(|row| row.message.as_str()).collect();
    assert_eq!(logs, ["before_save", "validate", "after_save"]);
    assert_eq!(customers.len(), 1);
}

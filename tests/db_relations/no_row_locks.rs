//! Writes lock no row of their own. They go by the rows that the UPDATE or DELETE itself finds, so a
//! row that is gone by then is an error, and `update_if` checks its condition there again.

use crate::common::Conventions;
use crate::common::PlainDome;
use crate::common::columns;
use cakedome::Context;
use cakedome::association::{BelongsToOf, HasManyOf, HasOneOf, ManyToManyOf};
use cakedome::dome::{Dome, DomeConfig};
use cakedome::marshal::WriteMode;
use cakedome::observer::{Change, ChangeObserver};
use cakedome::policy::{Action, ColumnAccess};
use cakedome::repo::RepoError;
use sea_orm::ActiveValue::{self, NotSet, Set, Unchanged};
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait,
    IntoActiveModel,
};
use serde_json::json;

use crate::common::registry;
use crate::entities::{
    customer_billings, customer_notes, customers, master_tags, orders, setting_order_tags,
};
use crate::support::{
    Log, create_table, db, in_transaction, insert_customer, insert_order_of_new_customer,
    insert_tag, past, raw_customer, record_sql, system_context,
};

type Notes = PlainDome<customer_notes::Entity>;
type Billings = PlainDome<customer_billings::Entity>;
type Tags = PlainDome<master_tags::Entity>;

struct Accounts;

impl Accounts {
    const NOTES: HasManyOf<Self, Notes> =
        HasManyOf::new("notes", customer_notes::Column::CustomerId);
    const BILLING: HasOneOf<Self, Billings> =
        HasOneOf::new("billing", customer_billings::Column::CustomerId);
}

impl Dome for Accounts {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.conventions()
            .association(Self::NOTES)
            .association(Self::BILLING)
    }
}

/// A new pair gets the position 0.
struct OrderTags;

#[async_trait]
impl Dome for OrderTags {
    type Entity = setting_order_tags::Entity;

    crate::common::can_by_user!();

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut setting_order_tags::ActiveModel,
        _mode: WriteMode,
        _before: Option<&setting_order_tags::Model>,
    ) -> Result<(), RepoError> {
        if matches!(am.seq, NotSet) {
            am.seq = Set(0);
        }
        Ok(())
    }
}

struct Orders;

impl Orders {
    const CUSTOMER: BelongsToOf<Self, Accounts> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    const TAGS: ManyToManyOf<Self, OrderTags, Tags> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

impl Dome for Orders {
    type Entity = orders::Entity;

    crate::common::can_by_user!();

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.conventions()
            .association(Self::CUSTOMER)
            .association(Self::TAGS)
    }
}

fn shop_context(db: &DatabaseConnection) -> Context {
    let mut r = registry();
    r.add(Accounts);
    r.add(Notes::new()).conventions();
    r.add(Billings::new()).conventions();
    r.add(Orders);
    r.add(OrderTags).conventions();
    r.add(Tags::new()).conventions();
    r.verify();
    system_context(db, r)
}

fn renamed(name: &str) -> customers::ActiveModel {
    customers::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    }
}

fn rename(id: i64, name: &str) -> customers::ActiveModel {
    customers::ActiveModel {
        id: Unchanged(id),
        ..renamed(name)
    }
}

fn note(body: &str) -> customer_notes::ActiveModel {
    customer_notes::ActiveModel {
        body: Set(body.to_string()),
        ..Default::default()
    }
}

fn billing(name: &str) -> customer_billings::ActiveModel {
    customer_billings::ActiveModel {
        billing_name: Set(name.to_string()),
        ..Default::default()
    }
}

/// The recorded statements that lock the rows they read.
fn locking(sql: &Log) -> Vec<String> {
    const LOCKS: [&str; 5] = [
        " FOR UPDATE",
        " FOR NO KEY UPDATE",
        " FOR SHARE",
        " FOR KEY SHARE",
        " LOCK IN SHARE MODE",
    ];
    let mut statements = sql.take();
    assert!(!statements.is_empty());
    statements.retain(|q| LOCKS.iter().any(|lock| q.contains(lock)));
    statements
}

#[tokio::test]
async fn only_lock_exclusive_locks_rows() {
    let mut db = db().await;
    let customer = insert_customer(&db, "customer", true).await.id;
    let leaving = insert_customer(&db, "leaving", true).await.id;
    let order = insert_order_of_new_customer(&db, "order").await.id;
    let a = insert_tag(&db, "a", true).await.id;
    let b = insert_tag(&db, "b", true).await.id;
    let sql = record_sql(&mut db);
    let ctx = shop_context(&db);

    let accounts = ctx.repo::<Accounts>();
    accounts.insert(renamed("added")).await.unwrap();
    accounts.update(customer, renamed("updated")).await.unwrap();
    accounts.touch(customer).await.unwrap();
    let named = |name: &str| customers::Column::Name.eq(name);
    accounts
        .update_if(customer, rename(customer, "checked"), named("updated"))
        .await
        .unwrap();
    for name in ["patched", "patched again"] {
        let input = columns(json!({ "name": name }));
        let am = accounts.patch(Some(customer), &input).await.unwrap();
        if name == "patched" {
            accounts.update(customer, am).await.unwrap();
        } else {
            accounts
                .update_if(customer, am, named("patched"))
                .await
                .unwrap();
        }
    }
    accounts.delete(leaving).await.unwrap();
    accounts.purge(leaving).await.unwrap();

    let notes = accounts.has_many(Accounts::NOTES, customer);
    let first = notes.insert(note("first")).await.unwrap().id;
    notes.update(first, note("changed")).await.unwrap();
    notes.nullify(first).await.unwrap();
    let second = notes.insert(note("second")).await.unwrap().id;
    notes.delete(second).await.unwrap();
    notes.insert(note("third")).await.unwrap();
    notes.delete_all().await.unwrap();
    let one = accounts.has_one(Accounts::BILLING, customer);
    one.insert(billing("first")).await.unwrap();
    one.update(billing("changed")).await.unwrap();
    one.delete().await.unwrap();

    let orders = ctx.repo::<Orders>();
    let owner = orders.belongs_to(Orders::CUSTOMER, order);
    owner.select(customer).await.unwrap();
    let tags = orders.belongs_to_many(Orders::TAGS, order);
    tags.attach(vec![a]).await.unwrap();
    tags.sync(vec![b]).await.unwrap();
    let noted = setting_order_tags::ActiveModel {
        note: Set(Some("noted".to_string())),
        ..Default::default()
    };
    tags.update_join(b, noted).await.unwrap();
    tags.detach(vec![b]).await.unwrap();
    tags.attach(vec![a]).await.unwrap();
    tags.detach_all().await.unwrap();

    let locked = locking(&sql);
    assert!(locked.is_empty(), "{locked:#?}");

    accounts.find().lock_exclusive().all().await.unwrap();
    let locked = locking(&sql);
    let has_row_locks = db.get_database_backend() != DbBackend::Sqlite;
    assert_eq!(locked.len(), usize::from(has_row_locks), "{locked:#?}");
}

/// Runs `sql` in the transaction of each write, after the row was read and before it is written.
struct Disturbed {
    sql: &'static str,
    log: Log,
}

#[async_trait]
impl Dome for Disturbed {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    async fn before_save(
        &self,
        ctx: &Context,
        _am: &mut customers::ActiveModel,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log.push("before");
        ctx.conn().execute_unprepared(self.sql).await?;
        Ok(())
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        _model: &customers::Model,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log.push("after");
        Ok(())
    }

    async fn before_delete(
        &self,
        ctx: &Context,
        _model: &customers::Model,
    ) -> Result<(), RepoError> {
        self.log.push("before");
        ctx.conn().execute_unprepared(self.sql).await?;
        Ok(())
    }

    async fn after_delete(
        &self,
        _ctx: &Context,
        _model: &customers::Model,
    ) -> Result<(), RepoError> {
        self.log.push("after");
        Ok(())
    }

    async fn before_restore(
        &self,
        ctx: &Context,
        _model: &customers::Model,
    ) -> Result<(), RepoError> {
        self.log.push("before");
        ctx.conn().execute_unprepared(self.sql).await?;
        Ok(())
    }

    async fn after_restore(
        &self,
        _ctx: &Context,
        _model: &customers::Model,
    ) -> Result<(), RepoError> {
        self.log.push("after");
        Ok(())
    }
}

fn disturbed_context(db: &DatabaseConnection, sql: &'static str) -> (Context, Log) {
    let log = Log::default();
    let mut r = registry();
    r.add(Disturbed {
        sql,
        log: log.clone(),
    })
    .conventions();
    (system_context(db, r), log)
}

#[tokio::test]
async fn a_row_gone_before_it_is_written_is_not_found_or_a_conflict() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let (ctx, log) = disturbed_context(&db, "DELETE FROM customers");
    let repo = ctx.repo::<Disturbed>();
    let named = || customers::Column::Name.eq("row");
    let patch = async || {
        let input = columns(json!({ "name": "new" }));
        repo.patch(Some(row.id), &input).await.unwrap()
    };

    let update = async |am| {
        in_transaction(&ctx, async |tx| {
            tx.repo::<Disturbed>().update(row.id, am).await.map(drop)
        })
        .await
    };
    let update_if = async |am| {
        in_transaction(&ctx, async |tx| {
            let repo = tx.repo::<Disturbed>();
            repo.update_if(row.id, am, named()).await.map(drop)
        })
        .await
    };
    let updated = update(renamed("new")).await;
    let patched = update(patch().await).await;
    let deleted =
        in_transaction(&ctx, async |tx| tx.repo::<Disturbed>().delete(row.id).await).await;
    let purged = in_transaction(&ctx, async |tx| tx.repo::<Disturbed>().purge(row.id).await).await;
    let updated_if = update_if(rename(row.id, "new")).await;
    let patched_if = update_if(patch().await).await;

    assert!(matches!(updated, Err(RepoError::NotFound)), "{updated:?}");
    assert!(matches!(patched, Err(RepoError::NotFound)), "{patched:?}");
    assert!(matches!(deleted, Err(RepoError::NotFound)), "{deleted:?}");
    assert!(matches!(purged, Err(RepoError::NotFound)), "{purged:?}");
    assert!(
        matches!(updated_if, Err(RepoError::Conflict)),
        "{updated_if:?}"
    );
    assert!(
        matches!(patched_if, Err(RepoError::Conflict)),
        "{patched_if:?}"
    );
    assert_eq!(log.take(), ["before"; 6]);
    assert_eq!(raw_customer(&db, row.id).await, Some(row));
}

#[tokio::test]
async fn a_row_restored_before_it_is_written_is_not_found() {
    let db = db().await;
    let row = insert_customer(&db, "row", false).await;
    let (ctx, log) = disturbed_context(&db, "UPDATE customers SET is_active = TRUE");

    let restored = in_transaction(&ctx, async |tx| {
        tx.repo::<Disturbed>().restore(row.id).await
    })
    .await;

    assert!(matches!(restored, Err(RepoError::NotFound)), "{restored:?}");
    assert_eq!(log.take(), ["before"]);
    assert_eq!(raw_customer(&db, row.id).await, Some(row));
}

/// Takes back the only change, by setting the name to `name`, and runs `sql` before the row is
/// written.
struct Undone {
    name: ActiveValue<String>,
    sql: &'static str,
    log: Log,
}

#[async_trait]
impl Dome for Undone {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    async fn before_save(
        &self,
        ctx: &Context,
        am: &mut customers::ActiveModel,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        am.name = self.name.clone();
        ctx.conn().execute_unprepared(self.sql).await?;
        Ok(())
    }

    async fn after_save(
        &self,
        _ctx: &Context,
        _model: &customers::Model,
        _mode: WriteMode,
        _before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        self.log.push("after");
        Ok(())
    }
}

fn undone_context(db: &DatabaseConnection, sql: &'static str) -> (Context, Log) {
    let log = Log::default();
    let mut r = registry();
    // No `conventions`: a stamped update time would be a column to write.
    r.add(Undone {
        name: NotSet,
        sql,
        log: log.clone(),
    })
    .soft_deleted_when_false(customers::Column::IsActive);
    r.observe(Observed(log.clone()));
    (system_context(db, r), log)
}

struct Observed(Log);

#[async_trait]
impl ChangeObserver for Observed {
    fn name(&self) -> &'static str {
        "observed"
    }

    async fn on_change(&self, _ctx: &Context, _change: &Change<'_>) -> Result<(), RepoError> {
        self.0.push("observed");
        Ok(())
    }
}

#[tokio::test]
async fn a_row_gone_before_an_update_without_changes_is_not_found_or_a_conflict() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    for sql in ["DELETE FROM customers", SOFT_DELETE] {
        let (ctx, log) = undone_context(&db, sql);
        let updated = in_transaction(&ctx, async |tx| {
            tx.repo::<Undone>().update(row.id, renamed("new")).await
        })
        .await;
        let updated_if = in_transaction(&ctx, async |tx| {
            let named = customers::Column::Name.eq("row");
            let repo = tx.repo::<Undone>();
            repo.update_if(row.id, rename(row.id, "new"), named).await
        })
        .await;

        assert!(
            matches!(updated, Err(RepoError::NotFound)),
            "{sql}: {updated:?}"
        );
        assert!(
            matches!(updated_if, Err(RepoError::Conflict)),
            "{sql}: {updated_if:?}"
        );
        assert!(log.take().is_empty(), "{sql}");
        assert_eq!(raw_customer(&db, row.id).await, Some(row.clone()));
    }
}

#[tokio::test]
async fn update_if_without_changes_left_checks_its_condition_again() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let (ctx, log) = undone_context(&db, "UPDATE customers SET account_no = 9");
    let unnumbered = customers::Column::AccountNo.is_null();

    let updated_if = in_transaction(&ctx, async |tx| {
        let repo = tx.repo::<Undone>();
        repo.update_if(row.id, rename(row.id, "new"), unnumbered)
            .await
    })
    .await;

    assert!(
        matches!(updated_if, Err(RepoError::Conflict)),
        "{updated_if:?}"
    );
    assert!(log.take().is_empty());
    assert_eq!(raw_customer(&db, row.id).await, Some(row.clone()));
}

#[tokio::test]
async fn an_update_whose_hooks_leave_no_column_to_write_is_no_change() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let (ctx, log) = undone_context(&db, "UPDATE customers SET account_no = 9");
    let repo = ctx.repo::<Undone>();

    let updated = repo.update(row.id, renamed("new")).await.unwrap();
    let named = customers::Column::Name.eq("row");
    let updated_if = repo
        .update_if(row.id, rename(row.id, "new"), named)
        .await
        .unwrap();

    // The row as it is now.
    for returned in [updated, updated_if] {
        assert_eq!(
            (returned.name.as_str(), returned.account_no),
            ("row", Some(9))
        );
    }
    assert!(log.take().is_empty());
}

/// The update time is a column to write, and so is one that the hook sets to the value it had.
#[tokio::test]
async fn an_update_that_still_has_a_column_to_write_is_a_change() {
    let db = db().await;
    for (name, modified) in [(NotSet, true), (Set("row".to_string()), false)] {
        let row = insert_customer(&db, "row", true).await;
        let log = Log::default();
        let mut r = registry();
        let undone = r.add(Undone {
            name,
            sql: "UPDATE customers SET account_no = 9",
            log: log.clone(),
        });
        if modified {
            undone.modified_column(customers::Column::Modified);
        }
        r.observe(Observed(log.clone()));
        let ctx = system_context(&db, r);

        let updated = ctx.repo::<Undone>().update(row.id, renamed("new")).await;

        let updated = updated.unwrap();
        assert_eq!(updated.name, "row");
        assert_eq!(updated.modified > row.modified, modified);
        assert_eq!(log.take(), ["after", "observed"]);
    }
}

#[tokio::test]
async fn the_condition_of_update_if_is_checked_again_when_the_row_is_written() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let (ctx, log) = disturbed_context(&db, "UPDATE customers SET account_no = 9");
    let repo = ctx.repo::<Disturbed>();
    let unnumbered = || customers::Column::AccountNo.is_null();
    let or_third = Condition::any()
        .add(unnumbered())
        .add(customers::Column::AccountNo.eq(3));

    for condition in [Condition::all().add(unnumbered()), or_third] {
        let saved = in_transaction(&ctx, async |tx| {
            let repo = tx.repo::<Disturbed>();
            repo.update_if(row.id, rename(row.id, "new"), condition)
                .await
        })
        .await;

        assert!(matches!(saved, Err(RepoError::Conflict)), "{saved:?}");
        assert_eq!(log.take(), ["before"]);
        assert_eq!(raw_customer(&db, row.id).await, Some(row.clone()));
    }

    let saved = repo.update(row.id, renamed("new")).await.unwrap();
    assert_eq!((saved.name.as_str(), saved.account_no), ("new", Some(9)));
}

const SOFT_DELETE: &str = "UPDATE customers SET is_active = FALSE";

#[tokio::test]
async fn a_row_soft_deleted_before_it_is_written_is_not_found_or_a_conflict() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;
    let (ctx, log) = disturbed_context(&db, SOFT_DELETE);

    let updated = in_transaction(&ctx, async |tx| {
        tx.repo::<Disturbed>().update(row.id, renamed("new")).await
    })
    .await;
    let updated_if = in_transaction(&ctx, async |tx| {
        let named = customers::Column::Name.eq("row");
        let repo = tx.repo::<Disturbed>();
        repo.update_if(row.id, renamed("new"), named).await
    })
    .await;

    assert!(matches!(updated, Err(RepoError::NotFound)), "{updated:?}");
    assert!(
        matches!(updated_if, Err(RepoError::Conflict)),
        "{updated_if:?}"
    );
    assert_eq!(log.take(), ["before"; 2]);
    assert_eq!(raw_customer(&db, row.id).await, Some(row));
}

/// Runs `sql` in each update, between its first read of the row and the check of
/// the condition: the column permissions are asked for there. Rows named "secret" are out of reach.
/// Logs the account number that `before_save` is given as the current one.
struct Overtaken {
    sql: &'static str,
    log: Log,
}

#[async_trait]
impl Dome for Overtaken {
    type Entity = customers::Entity;

    crate::common::can_by_user!();

    async fn row_access(&self, _ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
        Ok(Condition::all().add(customers::Column::Name.ne("secret")))
    }

    async fn column_access(
        &self,
        ctx: &Context,
    ) -> Result<ColumnAccess<customers::Entity>, RepoError> {
        ctx.conn().execute_unprepared(self.sql).await?;
        Ok(ColumnAccess::all())
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        _am: &mut customers::ActiveModel,
        _mode: WriteMode,
        before: Option<&customers::Model>,
    ) -> Result<(), RepoError> {
        let number = before.and_then(|row| row.account_no);
        self.log.push(format!("{number:?}"));
        Ok(())
    }
}

fn overtaken_context(db: &DatabaseConnection, sql: &'static str) -> (Context, Log) {
    let log = Log::default();
    let mut r = registry();
    r.add(Overtaken {
        sql,
        log: log.clone(),
    })
    .conventions();
    (system_context(db, r), log)
}

fn numbered(number: i64) -> customers::ActiveModel {
    customers::ActiveModel {
        account_no: Set(Some(number)),
        ..Default::default()
    }
}

#[tokio::test]
async fn update_if_compares_the_values_with_the_row_that_met_the_condition() {
    let db = db().await;
    let row = insert_customer(&db, "published", true).await;
    db.execute_unprepared("UPDATE customers SET account_no = 100")
        .await
        .unwrap();
    let sql = "UPDATE customers SET name = 'draft', account_no = 200";
    let (ctx, log) = overtaken_context(&db, sql);
    let draft = customers::Column::Name.eq("draft");

    let saved = ctx
        .repo::<Overtaken>()
        .update_if(row.id, numbered(100), draft)
        .await
        .unwrap();

    assert_eq!(
        (saved.name.as_str(), saved.account_no),
        ("draft", Some(100))
    );
    assert_eq!(raw_customer(&db, row.id).await, Some(saved));
    assert_eq!(log.take(), ["Some(200)"]);
}

#[tokio::test]
async fn update_if_of_a_row_that_left_the_scope_before_the_condition_is_a_conflict() {
    let db = db().await;
    let row = insert_customer(&db, "row", true).await;

    for sql in [SOFT_DELETE, "UPDATE customers SET name = 'secret'"] {
        let (ctx, log) = overtaken_context(&db, sql);
        let unnumbered = customers::Column::AccountNo.is_null();
        let saved = in_transaction(&ctx, async |tx| {
            let repo = tx.repo::<Overtaken>();
            repo.update_if(row.id, numbered(1), unnumbered).await
        })
        .await;

        assert!(
            matches!(saved, Err(RepoError::Conflict)),
            "{sql}: {saved:?}"
        );
        assert!(log.take().is_empty(), "{sql}");
        assert_eq!(raw_customer(&db, row.id).await, Some(row.clone()));
    }
}

mod stamped {
    use sea_orm::entity::prelude::*;
    use sea_orm::prelude::async_trait::async_trait;
    use sea_orm::{ConnectionTrait, Set};
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "stamped")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        #[sea_orm(column_type = "String(StringLen::N(50))")]
        pub name: String,
        #[sea_orm(column_type = "String(StringLen::N(20))")]
        pub mark: String,
        pub is_active: bool,
        pub modified: DateTimeUtc,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    /// Marks the row it writes and the row it returns.
    #[async_trait]
    impl ActiveModelBehavior for ActiveModel {
        async fn before_save<C: ConnectionTrait>(
            mut self,
            _db: &C,
            insert: bool,
        ) -> Result<Self, DbErr> {
            let mark = if insert { "insert" } else { "update" };
            self.mark = Set(mark.to_string());
            Ok(self)
        }

        async fn after_save<C: ConnectionTrait>(
            mut model: Model,
            _db: &C,
            _insert: bool,
        ) -> Result<Model, DbErr> {
            model.name.push('!');
            Ok(model)
        }
    }
}

type Stamped = PlainDome<stamped::Entity>;

#[tokio::test]
async fn the_active_model_behavior_of_the_entity_runs_on_every_update() {
    let db = db().await;
    create_table(&db, stamped::Entity).await;
    let mut r = registry();
    r.add(Stamped::new()).conventions();
    let ctx = system_context(&db, r);
    let repo = ctx.repo::<Stamped>();
    let changes = |name: &str| stamped::ActiveModel {
        name: Set(name.to_string()),
        ..Default::default()
    };
    // The mark of the stored row, which is then cleared.
    let mark = async |id: i64| {
        let row = stamped::Entity::find_by_id(id).one(&*db).await.unwrap();
        let row = row.unwrap();
        let cleared = stamped::ActiveModel {
            id: Set(id),
            mark: Set(String::new()),
            modified: Set(past()),
            ..row.clone().into_active_model()
        };
        stamped::Entity::update(cleared).exec(&*db).await.unwrap();
        row.mark
    };

    let row = stamped::ActiveModel {
        mark: Set(String::new()),
        ..changes("a")
    };
    let added = repo.insert(row).await.unwrap();
    assert_eq!((added.name.as_str(), added.mark.as_str()), ("a!", "insert"));
    let id = added.id;
    assert_eq!(mark(id).await, "insert");

    let saved = repo.update(id, changes("b")).await.unwrap();
    assert_eq!((saved.name.as_str(), saved.mark.as_str()), ("b!", "update"));
    assert_eq!(mark(id).await, "update");

    let checked = stamped::ActiveModel {
        id: Unchanged(id),
        ..changes("c")
    };
    let saved = repo.update_if(id, checked, stamped::Column::Name.eq("b"));
    assert_eq!(saved.await.unwrap().name, "c!");
    assert_eq!(mark(id).await, "update");

    assert_eq!(repo.touch(id).await.unwrap().name, "c!");
    assert_eq!(mark(id).await, "update");

    repo.delete(id).await.unwrap();
    assert_eq!(mark(id).await, "update");
}

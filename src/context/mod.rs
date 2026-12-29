//! The entry point of Repo operations: which DB (a pool or a transaction) and the values of the
//! request, such as its user.

mod transaction;

pub use transaction::Transaction;

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::Datelike;
use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DatabaseConnectionType, DatabaseExecutor,
    DatabaseTransaction, DbBackend, DbErr, ExecResult, QueryResult, Statement, Value,
};
use tokio::sync::Mutex as AsyncMutex;

use crate::dome::Dome;
use crate::policy::resolve::PolicyCache;
use crate::registry::Registry;
use crate::repo::{Repo, RepoError};

enum Conn {
    Pool(DatabaseConnection),
    /// A transaction; every operation uses the same connection until commit or rollback. `tx` and
    /// `failed` are shared with the writes in it.
    Tx {
        tx: Arc<DatabaseTransaction>,
        failed: Arc<Failed>,
        /// Held by a write until it ends and by any other statement while it runs. The Context of a
        /// write has its own, so that its hooks do not wait for it.
        operations: AsyncMutex<()>,
    },
}

/// Whether a statement in the transaction failed or was cancelled, or a `Repo` saved a row that could
/// not be read back. The database may have ended the transaction in the first two cases, and what
/// follows would run outside it, and stay.
#[derive(Default)]
struct Failed(AtomicBool);

impl Failed {
    fn set(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    fn check(&self) -> Result<(), DbErr> {
        if self.0.load(Ordering::SeqCst) {
            return Err(DbErr::Custom(
                "the transaction can only be rolled back, because a statement in it failed or was \
                 cancelled"
                    .to_string(),
            ));
        }
        Ok(())
    }
}

/// Marks the transaction as failed when dropped before `disarm`, as a cancelled future is only seen
/// by its drop.
struct FailOnDrop<'a>(Option<&'a Failed>);

impl FailOnDrop<'_> {
    fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for FailOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(failed) = self.0 {
            failed.set();
        }
    }
}

/// The connection of a [`Context`], from [`Context::conn`].
///
/// SeaORM statements run on it. In a transaction, a statement waits for the write in progress, and
/// one that fails, or is cancelled while it runs, fails the transaction (see [`Context::begin`]). It
/// cannot begin a transaction itself.
pub struct ContextConnection<'c> {
    db: DatabaseExecutor<'c>,
    /// `Context::backend`.
    backend: Option<DbBackend>,
    /// In a transaction, its `operations` and `failed`.
    tx: Option<(&'c AsyncMutex<()>, &'c Failed)>,
}

impl ContextConnection<'_> {
    async fn run<T>(
        &self,
        statement: impl Future<Output = Result<T, DbErr>> + Send,
    ) -> Result<T, DbErr> {
        let Some((operations, failed)) = self.tx else {
            return statement.await;
        };
        // Released after `on_drop`, so that those waiting see the failure.
        let _operation = operations.lock().await;
        failed.check()?;
        let on_drop = FailOnDrop(Some(failed));
        let value = statement.await?;
        on_drop.disarm();
        Ok(value)
    }

    /// Refuses a statement with a date whose year sqlx-mysql cannot send. It finds that out halfway,
    /// and its connection then waits for an answer for ever, also back in the pool.
    fn check_years(&self, stmt: &Statement) -> Result<(), DbErr> {
        if self.backend != Some(DbBackend::MySql) {
            return Ok(());
        }
        let values = stmt.values.iter().flat_map(|values| &values.0);
        let mut dates = values.filter_map(|value| match value {
            Value::ChronoDate(date) => *date,
            Value::ChronoDateTime(time) => time.map(|time| time.date()),
            Value::ChronoDateTimeUtc(time) => time.map(|time| time.date_naive()),
            Value::ChronoDateTimeLocal(time) => time.map(|time| time.naive_utc().date()),
            _ => None,
        });
        match dates.find(|date| u16::try_from(date.year()).is_err()) {
            Some(date) => Err(DbErr::Type(format!(
                "the year of the date {date} is out of the range of MySQL"
            ))),
            None => Ok(()),
        }
    }
}

#[async_trait]
impl ConnectionTrait for ContextConnection<'_> {
    fn get_database_backend(&self) -> DbBackend {
        self.db.get_database_backend()
    }

    async fn execute_raw(&self, stmt: Statement) -> Result<ExecResult, DbErr> {
        self.run(async {
            self.check_years(&stmt)?;
            self.db.execute_raw(stmt).await
        })
        .await
    }

    async fn execute_unprepared(&self, sql: &str) -> Result<ExecResult, DbErr> {
        self.run(self.db.execute_unprepared(sql)).await
    }

    async fn query_one_raw(&self, stmt: Statement) -> Result<Option<QueryResult>, DbErr> {
        self.run(async {
            self.check_years(&stmt)?;
            self.db.query_one_raw(stmt).await
        })
        .await
    }

    async fn query_all_raw(&self, stmt: Statement) -> Result<Vec<QueryResult>, DbErr> {
        self.run(async {
            self.check_years(&stmt)?;
            self.db.query_all_raw(stmt).await
        })
        .await
    }
}

/// Holds the connection and registry that Repo operations need, and the values of the request.
///
/// Create one per request, then get a `Repo` with `repo::<D>()`. cakedome has no user type: add the
/// user of the request with `with_extension`, and read it in the Domes with `extension::<T>()`.
pub struct Context {
    conn: Conn,
    registry: Arc<Registry>,
    /// A Context made by `begin` has its own, on top of this one.
    policy_cache: Arc<PolicyCache>,
    extensions: Arc<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
}

impl Context {
    /// Creates a Context on a connection pool.
    pub fn new(db: DatabaseConnection, registry: Arc<Registry>) -> Self {
        Self {
            conn: Conn::Pool(db),
            registry,
            policy_cache: Arc::default(),
            extensions: Arc::default(),
        }
    }

    /// Returns the Context with `value` added (a value of the same type is replaced).
    ///
    /// Set values when creating the Context. They are inherited by transactions from `begin`.
    /// Adding a value starts a fresh cache of permission answers, since they may read it;
    /// transactions begun earlier keep the previous values and cache.
    pub fn with_extension<T: Any + Send + Sync>(mut self, value: T) -> Self {
        Arc::make_mut(&mut self.extensions).insert(TypeId::of::<T>(), Arc::new(value));
        self.policy_cache = Arc::default();
        self
    }

    /// Returns the value of type `T` added with `with_extension`, if any.
    pub fn extension<T: Any + Send + Sync>(&self) -> Option<&T> {
        self.extensions
            .get(&TypeId::of::<T>())
            .and_then(|v| v.downcast_ref::<T>())
    }

    /// Returns the connection (pool or transaction) that Repo operations use, for SeaORM statements
    /// of your own. They skip the permission checks.
    ///
    /// In a transaction, a statement waits for the write in progress on it, such as a save, to end.
    /// One that fails, or is cancelled while it runs, fails the transaction, even if its error is
    /// ignored: only a rollback is left (see [`Self::begin`]).
    ///
    /// If SeaORM writes a row through it but cannot read the row back, such as a time that the database
    /// rounded to `24:00:00`, only the `Err` that SeaORM returns tells you: the transaction can still
    /// be committed. Return the error, or give it to [`Transaction::finish`], to undo the row.
    ///
    /// Do not run `BEGIN`, `COMMIT` or `ROLLBACK` on it, nor, in a transaction on MySQL, a statement
    /// that commits implicitly, such as DDL. They succeed without cakedome noticing, and what
    /// follows runs outside the transaction.
    pub fn conn(&self) -> ContextConnection<'_> {
        let backend = self.backend();
        match &self.conn {
            Conn::Pool(db) => ContextConnection {
                db: DatabaseExecutor::Connection(db),
                backend,
                tx: None,
            },
            Conn::Tx {
                tx,
                failed,
                operations,
            } => ContextConnection {
                db: DatabaseExecutor::Transaction(tx),
                backend,
                tx: Some((operations, failed)),
            },
        }
    }

    pub(crate) fn repo_conn(&self) -> Result<ContextConnection<'_>, RepoError> {
        self.check_usable()?;
        Ok(self.conn())
    }

    /// Fails the transaction if `result`, that of writing one row, is an `Err`. The statement may have
    /// succeeded: the row is then there, but its values, or the row by its key, could not be read back.
    pub(crate) fn written<T>(&self, result: Result<T, DbErr>) -> Result<T, DbErr> {
        if result.is_err()
            && let Conn::Tx { failed, .. } = &self.conn
        {
            failed.set();
        }
        result
    }

    /// The database, or `None` when not connected, where `get_database_backend` would panic.
    pub(crate) fn backend(&self) -> Option<DbBackend> {
        match &self.conn {
            Conn::Pool(db) if matches!(db.inner, DatabaseConnectionType::Disconnected) => None,
            Conn::Pool(db) => Some(db.get_database_backend()),
            Conn::Tx { tx, .. } => Some(tx.get_database_backend()),
        }
    }

    /// Returns the registry.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    fn check_not_failed(&self) -> Result<(), DbErr> {
        match &self.conn {
            Conn::Pool(_) => Ok(()),
            Conn::Tx { failed, .. } => failed.check(),
        }
    }

    /// Fails in a failed transaction. Call it before reading or writing any row.
    pub(crate) fn check_usable(&self) -> Result<(), RepoError> {
        Ok(self.check_not_failed()?)
    }

    pub(crate) fn policy_cache(&self) -> &PolicyCache {
        &self.policy_cache
    }

    /// Returns the `Repo` of Dome `D`, the entry point to read and write entities.
    ///
    /// Every `Repo` operation passes the permission checks before it reads or writes a row, and uses the
    /// transaction connection when called on a `Transaction`. Creating a `Repo` never fails; the
    /// registry is checked by each operation, which returns `NotRegistered` if `D` is not
    /// registered.
    ///
    /// ```text
    /// let c = ctx.repo::<CustomersDome>().get(id).await?;
    /// ```
    pub fn repo<D: Dome>(&self) -> Repo<'_, D> {
        Repo::new(self)
    }
}

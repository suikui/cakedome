//! The entry point of Repo operations: who (`Identity`) and which DB (a pool or a transaction).

mod transaction;

pub use transaction::Transaction;

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DatabaseExecutor, DatabaseTransaction, DbBackend, DbErr,
    ExecResult, QueryResult, Statement,
};
use tokio::sync::Mutex as AsyncMutex;

use crate::dome::Dome;
use crate::policy::resolve::PolicyCache;
use crate::policy::{AuthzMark, Identity};
use crate::registry::{Registry, StringKeys};
use crate::repo::{Repo, RepoError};

/// The connection of a `Context`: a plain `DatabaseConnection`, or one that
/// `Registry::verify_keys` has checked.
///
/// A registry with string keys refuses every read and write on a plain one
/// (`RepoError::UnverifiedKeys`). Cheap to clone, like `DatabaseConnection`.
#[derive(Clone)]
pub struct Connection {
    db: DatabaseConnection,
    keys: Option<Arc<StringKeys>>,
}

impl Connection {
    /// Returns the connection itself.
    pub fn db(&self) -> &DatabaseConnection {
        &self.db
    }

    pub(crate) fn verified(db: DatabaseConnection, keys: Arc<StringKeys>) -> Self {
        Self {
            db,
            keys: Some(keys),
        }
    }
}

impl From<DatabaseConnection> for Connection {
    fn from(db: DatabaseConnection) -> Self {
        Self { db, keys: None }
    }
}

impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connection")
            .field("db", &self.db)
            .field("verified", &self.keys.is_some())
            .finish()
    }
}

enum Conn {
    Pool(DatabaseConnection),
    /// A transaction; every operation uses the same connection until commit or rollback. `tx` and
    /// `level` are shared with the writes that join it.
    Tx {
        tx: Arc<DatabaseTransaction>,
        level: Arc<Level>,
        /// Held by a write until it ends and by any other statement while it runs. A write that
        /// joins has its own, so that its hooks do not wait for it.
        operations: Arc<AsyncMutex<()>>,
    },
}

/// One transaction or savepoint: whether it can still go on.
struct Level {
    failed: AtomicBool,
    outer: Option<Arc<Level>>,
}

impl Level {
    fn failed(&self) -> bool {
        self.failed.load(Ordering::SeqCst)
    }

    fn check(&self) -> Result<(), DbErr> {
        if self.failed() {
            return Err(DbErr::Custom(
                "the transaction can only be rolled back, because a statement or an operation in \
                 it failed or was cancelled"
                    .to_string(),
            ));
        }
        Ok(())
    }

    fn fail(&self) {
        self.failed.store(true, Ordering::SeqCst);
    }

    fn fail_all(&self) {
        self.fail();
        if let Some(outer) = &self.outer {
            outer.fail_all();
        }
    }

    fn fail_outer_if_failed(&self) {
        if let Some(outer) = &self.outer
            && self.failed()
        {
            outer.fail();
        }
    }
}

/// Calls `fail` on the level when dropped before `disarm`, as a cancelled future is only seen by
/// its drop.
struct FailOnDrop {
    level: Option<Arc<Level>>,
    fail: fn(&Level),
}

impl FailOnDrop {
    fn new(level: &Arc<Level>, fail: fn(&Level)) -> Self {
        Self {
            level: Some(Arc::clone(level)),
            fail,
        }
    }

    fn disarm(mut self) {
        self.level = None;
    }
}

impl Drop for FailOnDrop {
    fn drop(&mut self) {
        if let Some(level) = &self.level {
            (self.fail)(level);
        }
    }
}

/// The connection of a [`Context`], from [`Context::conn`].
///
/// SeaORM statements run on it. In a transaction, a statement waits for the write in progress, and
/// one that fails or is cancelled fails the transaction (see [`Context::begin`]). It cannot begin a
/// transaction itself.
pub struct ContextConnection<'c> {
    db: DatabaseExecutor<'c>,
    /// In a transaction, its `operations` and `level`.
    tx: Option<(&'c AsyncMutex<()>, &'c Arc<Level>)>,
}

impl ContextConnection<'_> {
    async fn run<T>(
        &self,
        statement: impl Future<Output = Result<T, DbErr>> + Send,
    ) -> Result<T, DbErr> {
        let Some((operations, level)) = self.tx else {
            return statement.await;
        };
        // Released after `on_drop`, so that those waiting see the failure.
        let _operation = operations.lock().await;
        level.check()?;
        let on_drop = FailOnDrop::new(level, Level::fail);
        let value = statement.await?;
        on_drop.disarm();
        Ok(value)
    }
}

#[async_trait]
impl ConnectionTrait for ContextConnection<'_> {
    fn get_database_backend(&self) -> DbBackend {
        self.db.get_database_backend()
    }

    async fn execute_raw(&self, stmt: Statement) -> Result<ExecResult, DbErr> {
        self.run(self.db.execute_raw(stmt)).await
    }

    async fn execute_unprepared(&self, sql: &str) -> Result<ExecResult, DbErr> {
        self.run(self.db.execute_unprepared(sql)).await
    }

    async fn query_one_raw(&self, stmt: Statement) -> Result<Option<QueryResult>, DbErr> {
        self.run(self.db.query_one_raw(stmt)).await
    }

    async fn query_all_raw(&self, stmt: Statement) -> Result<Vec<QueryResult>, DbErr> {
        self.run(self.db.query_all_raw(stmt)).await
    }
}

/// Holds the identity, connection, authz mark and registry that Repo operations need.
///
/// Create one per request, then get a `Repo` with `repo::<D>()`.
pub struct Context {
    identity: Arc<dyn Identity>,
    conn: Conn,
    /// The string keys `Registry::verify_keys` checked on the connection.
    verified_keys: Option<Arc<StringKeys>>,
    authz: AuthzMark,
    registry: Arc<Registry>,
    /// A Context made by `begin` has its own, on top of this one.
    policy_cache: Arc<PolicyCache>,
    extensions: Arc<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
}

impl Context {
    /// Creates a Context on a connection pool.
    ///
    /// `db` is a `DatabaseConnection`, or the `Connection` that `Registry::verify_keys` returned,
    /// which a registry with string keys needs.
    pub fn new(
        identity: impl Identity,
        db: impl Into<Connection>,
        authz: AuthzMark,
        registry: Arc<Registry>,
    ) -> Self {
        Self::new_shared(Arc::new(identity), db, authz, registry)
    }

    /// Like `new`, from an `Arc<dyn Identity>`.
    pub fn new_shared(
        identity: Arc<dyn Identity>,
        db: impl Into<Connection>,
        authz: AuthzMark,
        registry: Arc<Registry>,
    ) -> Self {
        let Connection { db, keys } = db.into();
        Self {
            identity,
            conn: Conn::Pool(db),
            verified_keys: keys,
            authz,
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

    /// Returns the identity of the request.
    pub fn identity(&self) -> &dyn Identity {
        &*self.identity
    }

    /// Returns the identity as the application's type, or `None` if it is another type.
    pub fn identity_as<T: Identity>(&self) -> Option<&T> {
        self.identity().downcast_ref::<T>()
    }

    /// Returns the connection (pool or transaction) that Repo operations use, for SeaORM statements
    /// of your own. They skip the permission checks.
    ///
    /// In a transaction, a statement waits for the write in progress on it, such as a save, to end.
    /// One that fails or is cancelled fails the transaction, even if its error is ignored: only a
    /// rollback is left (see [`Self::begin`]). To go on after such an error, run the statement in a
    /// savepoint.
    ///
    /// Do not run `BEGIN`, `COMMIT` or `ROLLBACK` on it, nor, in a transaction on MySQL, a statement
    /// that commits implicitly, such as DDL. They succeed without cakedome noticing, and what
    /// follows runs outside the transaction.
    pub fn conn(&self) -> ContextConnection<'_> {
        match &self.conn {
            Conn::Pool(db) => ContextConnection {
                db: DatabaseExecutor::Connection(db),
                tx: None,
            },
            Conn::Tx {
                tx,
                level,
                operations,
            } => ContextConnection {
                db: DatabaseExecutor::Transaction(tx),
                tx: Some((operations, level)),
            },
        }
    }

    pub(crate) async fn repo_conn(&self) -> Result<ContextConnection<'_>, RepoError> {
        self.check_usable()?;
        Ok(self.conn())
    }

    /// Returns the authz mark shared with the request.
    pub fn authz(&self) -> &AuthzMark {
        &self.authz
    }

    /// Returns the registry.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    fn check_not_failed(&self) -> Result<(), DbErr> {
        match &self.conn {
            Conn::Pool(_) => Ok(()),
            Conn::Tx { level, .. } => level.check(),
        }
    }

    /// Fails in a failed transaction, and when the registry has string keys that its `verify_keys`
    /// has not checked on this connection. Call it before reading or writing any row.
    pub(crate) fn check_usable(&self) -> Result<(), RepoError> {
        self.check_not_failed()?;
        let keys = self.registry.string_keys();
        let verified = self
            .verified_keys
            .as_ref()
            .is_some_and(|verified| Arc::ptr_eq(verified, keys));
        if keys.is_empty() || verified {
            Ok(())
        } else {
            Err(RepoError::UnverifiedKeys)
        }
    }

    pub(crate) fn policy_cache(&self) -> &PolicyCache {
        &self.policy_cache
    }

    /// Returns the `Repo` of Dome `D`, the entry point to read and write entities.
    ///
    /// Every `Repo` operation passes the permission checks before touching the DB, and uses the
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

//! The entry point of Repo operations: who (`Identity`) and which DB (a pool or a transaction).

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use std::ops::Deref;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DatabaseConnectionType, DatabaseExecutor,
    DatabaseTransaction, DbBackend, DbErr, EntityTrait, IsolationLevel, TransactionTrait,
};

use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use crate::marshal::WriteMode;
use crate::policy::resolve::PolicyCache;
use crate::policy::{AuthzMark, Identity};
use crate::registry::{Registry, StringKeys};
use crate::repo::{GuardedRepo, Repo, RepoError, RepoHandle};

#[async_trait]
trait Deferred: Send {
    async fn run(self: Box<Self>, ctx: &Context) -> Result<(), RepoError>;
}

struct SaveCommit<R: Repo> {
    repo: Arc<R>,
    model: <R::Entity as EntityTrait>::Model,
    mode: WriteMode,
}

#[async_trait]
impl<R: Repo> Deferred for SaveCommit<R> {
    async fn run(self: Box<Self>, ctx: &Context) -> Result<(), RepoError> {
        self.repo
            .after_save_commit(ctx, &self.model, self.mode)
            .await
    }
}

struct DeleteCommit<R: Repo> {
    repo: Arc<R>,
    model: <R::Entity as EntityTrait>::Model,
}

#[async_trait]
impl<R: Repo> Deferred for DeleteCommit<R> {
    async fn run(self: Box<Self>, ctx: &Context) -> Result<(), RepoError> {
        self.repo.after_delete_commit(ctx, &self.model).await
    }
}

type Pending = Arc<Mutex<Vec<Box<dyn Deferred>>>>;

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
    /// A transaction; every operation uses the same connection until commit or rollback.
    Tx {
        tx: DatabaseTransaction,
        operations: Arc<AsyncMutex<()>>,
        /// The database no longer holds the whole transaction. Shared by all its levels.
        lost: Arc<AtomicBool>,
    },
}

/// Keeps the transaction lock until the Repo finishes using the executor.
pub(crate) struct RepoConnection<'a> {
    db: DatabaseExecutor<'a>,
    _guard: Option<OwnedMutexGuard<()>>,
}

impl RepoConnection<'_> {
    pub(crate) fn db(&self) -> &DatabaseExecutor<'_> {
        &self.db
    }
}

/// Sets `lost` when dropped before `done`, as a cancelled future is only seen by its drop.
struct LostUnlessDone<'a> {
    lost: &'a AtomicBool,
    done: bool,
}

impl Drop for LostUnlessDone<'_> {
    fn drop(&mut self) {
        if !self.done {
            self.lost.store(true, Ordering::SeqCst);
        }
    }
}

/// Returns the error of an aborted PostgreSQL transaction; other databases have no such state.
async fn check_not_aborted(tx: &DatabaseTransaction) -> Result<(), DbErr> {
    if tx.get_database_backend() == DbBackend::Postgres {
        tx.execute_unprepared("SELECT 1").await?;
    }
    Ok(())
}

/// Whether SQLite no longer holds the transaction of `tx`. sqlx (from 0.9.1) reports a savepoint
/// rollback as done once the transaction has ended. SQL cannot ask SQLite directly, but `BEGIN`
/// fails only inside a transaction; a `BEGIN` that succeeds is rolled back at once.
async fn sqlite_transaction_ended(tx: &DatabaseTransaction) -> bool {
    if tx.get_database_backend() != DbBackend::Sqlite
        || tx.execute_unprepared("BEGIN").await.is_err()
    {
        return false;
    }
    if let Err(error) = tx.execute_unprepared("ROLLBACK").await {
        tracing::error!(%error, "rollback of a probe transaction failed");
    }
    true
}

/// Holds the identity, connection, authz mark and registry that Repo operations need.
///
/// Create one per request, then get a handle with `repo::<R>()`.
pub struct Context {
    identity: Arc<dyn Identity>,
    conn: Conn,
    /// The connection outside any transaction, used for the Context of after-commit hooks.
    pool: DatabaseConnection,
    /// The string keys `Registry::verify_keys` checked on the connection.
    verified_keys: Option<Arc<StringKeys>>,
    /// Hooks to run after commit; `None` for a pool, where they run right after the save.
    pending: Option<Pending>,
    authz: AuthzMark,
    registry: Arc<Registry>,
    /// Shared with Contexts made by `begin`.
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
            conn: Conn::Pool(db.clone()),
            pool: db,
            verified_keys: keys,
            pending: None,
            authz,
            registry,
            policy_cache: Arc::default(),
            extensions: Arc::default(),
        }
    }

    /// Returns the Context with `value` added (a value of the same type is replaced).
    ///
    /// Set values when creating the Context. They are inherited by transactions from `begin` and by
    /// the Context of after-commit hooks. Adding a value starts a fresh Policy result cache, since
    /// Policies may read it; transactions begun earlier keep the previous values and cache.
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

    /// Returns the connection (pool or transaction) that Repo operations use.
    ///
    /// Direct queries bypass the Repo lock. On a transaction, await them separately from other
    /// work on that transaction. Cancelling a save while a direct query holds the connection
    /// can panic and return the connection to the pool with its transaction still open.
    ///
    /// On PostgreSQL a failed statement makes the whole transaction unusable. To ignore its error,
    /// run it inside a savepoint from `begin`.
    pub fn conn(&self) -> DatabaseExecutor<'_> {
        match &self.conn {
            Conn::Pool(db) => DatabaseExecutor::Connection(db),
            Conn::Tx { tx, .. } => DatabaseExecutor::Transaction(tx),
        }
    }

    /// Begins a transaction (a savepoint when already inside one).
    ///
    /// Identity, authz mark and registry are inherited. Dropping the `Transaction` without
    /// `commit` rolls back, including an early return through `?`.
    ///
    /// Repo queries on the same transaction wait for a save or delete to finish its savepoint.
    /// Hooks can read and write through the Context they receive. Await direct queries through
    /// [`Self::conn`] and manual savepoints separately. Use the innermost transaction until it
    /// commits or rolls back.
    ///
    /// Once a save or delete finds that the database ended the transaction (such as a MySQL
    /// deadlock), or is cancelled while it opens its savepoint, the transaction is lost: later Repo
    /// operations and `commit` return an `Err`. Roll back and start over.
    ///
    /// ```text
    /// let tx = ctx.begin().await?;
    /// tx.repo::<OrdersRepo>().save(order).await?;
    /// tx.repo::<OrderItemsRepo>().save(item).await?;
    /// tx.commit().await?;
    /// ```
    pub async fn begin(&self) -> Result<Transaction, DbErr> {
        let Conn::Tx { tx, lost, .. } = &self.conn else {
            let tx = self.conn().begin().await?;
            return Ok(self.transaction(tx, Arc::default()));
        };
        self.check_not_lost()?;
        // SeaORM rolls back one level too many if the savepoint fails, so stop before it.
        check_not_aborted(tx).await?;
        let mut opening = LostUnlessDone { lost, done: false };
        let savepoint = tx.begin().await?;
        opening.done = true;
        Ok(self.transaction(savepoint, Arc::clone(lost)))
    }

    // SeaORM needs exclusive access to the connection to roll back a dropped savepoint.
    // A sibling read holding it at that point would cause a panic and skip the rollback.
    async fn lock_operations(&self) -> Option<OwnedMutexGuard<()>> {
        match &self.conn {
            Conn::Pool(_) => None,
            Conn::Tx { operations, .. } => Some(operations.clone().lock_owned().await),
        }
    }

    /// Acquire only for DB work. Policies and hooks may call another Repo on this Context.
    pub(crate) async fn repo_conn(&self) -> Result<RepoConnection<'_>, RepoError> {
        let guard = self.lock_operations().await;
        // A sibling may have lost the transaction while this operation waited.
        self.check_usable()?;
        Ok(RepoConnection {
            db: self.conn(),
            _guard: guard,
        })
    }

    // Hold the parent's lock through the savepoint and the handoff of commit hooks.
    // Each child has its own lock so hooks can read or save through their Context.
    pub(crate) async fn begin_write(&self) -> Result<Transaction, DbErr> {
        let guard = self.lock_operations().await;
        let mut tx = self.begin().await?;
        tx.write_guard = guard;
        Ok(tx)
    }

    /// Begins a transaction with the isolation level `isolation`; otherwise the same as `begin`.
    ///
    /// Use it when separate reads must see the same point in time, such as the parent rows and the
    /// aggregates of `with_count` and `with_exists`. Returns an error without starting anything
    /// inside a transaction (a savepoint cannot take an isolation level) and on SQLite, which does
    /// not support setting one.
    ///
    /// ```text
    /// let tx = ctx.begin_with(IsolationLevel::RepeatableRead).await?;
    /// let rows = tx.repo::<OrdersRepo>().find().with_count(OrdersRepo::ITEMS).all().await?;
    /// tx.commit().await?;
    /// ```
    pub async fn begin_with(&self, isolation: IsolationLevel) -> Result<Transaction, DbErr> {
        let Conn::Pool(pool) = &self.conn else {
            return Err(DbErr::Custom(
                "begin_with: the isolation level cannot be set inside a transaction".to_string(),
            ));
        };
        // SeaORM only logs a warning on SQLite and begins without the isolation level. A
        // disconnected pool is left to `begin_with_config`, as the backend lookup would panic.
        if !matches!(pool.inner, DatabaseConnectionType::Disconnected)
            && pool.get_database_backend() == DbBackend::Sqlite
        {
            return Err(DbErr::Custom(
                "begin_with: SQLite does not support setting the isolation level".to_string(),
            ));
        }
        let tx = self.conn().begin_with_config(Some(isolation), None).await?;
        Ok(self.transaction(tx, Arc::default()))
    }

    fn transaction(&self, tx: DatabaseTransaction, lost: Arc<AtomicBool>) -> Transaction {
        Transaction {
            ctx: Context {
                identity: Arc::clone(&self.identity),
                conn: Conn::Tx {
                    tx,
                    operations: Arc::default(),
                    lost,
                },
                pool: self.pool.clone(),
                verified_keys: self.verified_keys.clone(),
                pending: Some(Pending::default()),
                authz: self.authz.clone(),
                registry: self.registry.clone(),
                policy_cache: Arc::clone(&self.policy_cache),
                extensions: Arc::clone(&self.extensions),
            },
            // A nested transaction hands its hooks to the outer one on commit.
            parent: self.pending.clone(),
            write_guard: None,
        }
    }

    /// Runs the after-commit hook now outside a transaction, or holds it until commit inside one.
    pub(crate) async fn after_save_commit<R: Repo>(
        &self,
        repo: Arc<R>,
        model: &<R::Entity as EntityTrait>::Model,
        mode: WriteMode,
    ) {
        self.defer(Box::new(SaveCommit {
            repo,
            model: model.clone(),
            mode,
        }))
        .await;
    }

    pub(crate) async fn after_delete_commit<R: Repo>(
        &self,
        repo: Arc<R>,
        model: &<R::Entity as EntityTrait>::Model,
    ) {
        self.defer(Box::new(DeleteCommit {
            repo,
            model: model.clone(),
        }))
        .await;
    }

    async fn defer(&self, hook: Box<dyn Deferred>) {
        // A poisoned lock still holds usable data; do not panic here.
        match &self.pending {
            Some(pending) => pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(hook),
            None => run_hooks(self, vec![hook]).await,
        }
    }

    /// Returns the authz mark shared with the request.
    pub fn authz(&self) -> &AuthzMark {
        &self.authz
    }

    /// Returns the registry.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    fn check_not_lost(&self) -> Result<(), DbErr> {
        match &self.conn {
            Conn::Tx { lost, .. } if lost.load(Ordering::SeqCst) => Err(DbErr::Custom(
                "the transaction was lost, so its changes cannot be committed; roll it back and \
                 start over"
                    .to_string(),
            )),
            _ => Ok(()),
        }
    }

    /// Fails in a lost transaction, and when the registry has string keys that its `verify_keys`
    /// has not checked on this connection. Call it before reading or writing any row.
    pub(crate) fn check_usable(&self) -> Result<(), RepoError> {
        self.check_not_lost()?;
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

    /// Returns a handle for Repo `R`, the entry point to read and write entities.
    ///
    /// Every handle operation passes the Policy checks before touching the DB, and uses the
    /// transaction connection when called on a `Transaction`. Creating a handle never fails; the
    /// registry is checked by each operation, which returns `NotRegistered` if `R` is not
    /// registered (even with `unchecked`).
    ///
    /// ```text
    /// let c = ctx.repo::<CustomersRepo>().get(id).await?;
    /// ```
    pub fn repo<R: GuardedRepo>(&self) -> RepoHandle<'_, R> {
        RepoHandle::new(self)
    }
}

/// Runs the hooks in order. An `Err` is logged, not returned, and the rest still run (the save is
/// committed).
async fn run_hooks(ctx: &Context, hooks: Vec<Box<dyn Deferred>>) {
    for hook in hooks {
        if let Err(error) = hook.run(ctx).await {
            tracing::error!(%error, "after-commit hook failed");
        }
    }
}

/// A Context for an open transaction, usable as a `Context` through `Deref` (`tx.repo::<R>()`).
///
/// `commit` commits and `rollback` cancels; dropping it rolls back. After-commit hooks run after
/// the outermost commit, in save order. A nested commit hands them to the outer transaction and a
/// nested rollback discards them.
pub struct Transaction {
    ctx: Context,
    parent: Option<Pending>,
    // Drop after the DB transaction, also when a pending save is cancelled.
    write_guard: Option<OwnedMutexGuard<()>>,
}

impl Transaction {
    /// Commits. At the outermost level, runs after-commit hooks afterwards (their `Err` is not
    /// returned).
    ///
    /// On PostgreSQL, returns an `Err` and commits nothing if the error of a failed statement was
    /// ignored. An `Err` here rolls back and runs no after-commit hooks.
    pub async fn commit(self) -> Result<(), DbErr> {
        self.check_not_lost()?;
        let Transaction {
            ctx,
            parent,
            write_guard: _guard,
        } = self;
        let Context {
            identity,
            conn,
            pool,
            verified_keys,
            pending,
            authz,
            registry,
            policy_cache,
            extensions,
        } = ctx;
        let Conn::Tx { tx, .. } = conn else {
            unreachable!("a Transaction always holds a transaction connection")
        };
        if parent.is_none() {
            // PostgreSQL answers COMMIT with a silent ROLLBACK after a failed statement.
            check_not_aborted(&tx).await?;
        }
        tx.commit().await?;
        let hooks = pending
            .map(|p| {
                std::mem::take(&mut *p.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
            })
            .unwrap_or_default();
        match parent {
            Some(parent) => parent
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .extend(hooks),
            None => {
                let outside = Context {
                    identity,
                    conn: Conn::Pool(pool.clone()),
                    pool,
                    verified_keys,
                    pending: None,
                    authz,
                    registry,
                    policy_cache,
                    extensions,
                };
                run_hooks(&outside, hooks).await;
            }
        }
        Ok(())
    }

    /// Rolls back without running after-commit hooks.
    pub async fn rollback(self) -> Result<(), DbErr> {
        let Conn::Tx { tx, lost, .. } = self.ctx.conn else {
            unreachable!("a Transaction always holds a transaction connection")
        };
        let ended = self.parent.is_some() && sqlite_transaction_ended(&tx).await;
        let result = tx.rollback().await;
        // The savepoint is gone because the database ended the whole transaction.
        if (result.is_err() || ended) && self.parent.is_some() {
            lost.store(true, Ordering::SeqCst);
        }
        result
    }

    /// Commits if `result` is `Ok`; otherwise rolls back and returns the error.
    /// A rollback failure is logged and the original error wins.
    ///
    /// ```text
    /// let tx = ctx.begin().await?;
    /// let result = tx.repo::<OrdersRepo>().save(order).await;
    /// tx.finish(result).await
    /// ```
    pub async fn finish<T, E: From<DbErr>>(self, result: Result<T, E>) -> Result<T, E> {
        match result {
            Ok(value) => {
                self.commit().await?;
                Ok(value)
            }
            Err(e) => {
                if let Err(error) = self.rollback().await {
                    tracing::error!(%error, "transaction rollback failed");
                }
                Err(e)
            }
        }
    }
}

impl Deref for Transaction {
    type Target = Context;

    fn deref(&self) -> &Context {
        &self.ctx
    }
}

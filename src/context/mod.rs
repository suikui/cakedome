//! The entry point of Repo operations: who (`Identity`) and which DB (a pool or a transaction).

mod deferred;
mod transaction;

pub use transaction::Transaction;

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sea_orm::{DatabaseConnection, DatabaseExecutor, DatabaseTransaction, DbErr};

use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use crate::policy::resolve::PolicyCache;
use crate::policy::{AuthzMark, Identity};
use crate::registry::{Registry, StringKeys};
use crate::repo::{GuardedRepo, RepoError, RepoHandle};
use deferred::Pending;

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

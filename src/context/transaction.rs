//! `Transaction`, a Context on an open transaction or savepoint, and the `Context` methods that
//! begin one.

use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sea_orm::{
    ConnectionTrait, DatabaseConnectionType, DatabaseTransaction, DbBackend, DbErr, IsolationLevel,
    TransactionTrait,
};

use tokio::sync::OwnedMutexGuard;

use super::{Conn, Context, lost_error};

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

impl Context {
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
    /// tx.repo::<OrdersDome>().save(order).await?;
    /// tx.repo::<OrderItemsDome>().save(item).await?;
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
        // sqlx would begin a new transaction in place of the savepoint and commit it on its own.
        if sqlite_transaction_ended(tx).await {
            return Err(lost_error());
        }
        let savepoint = tx.begin().await?;
        opening.done = true;
        Ok(self.transaction(savepoint, Arc::clone(lost)))
    }

    // Hold the parent's lock until the savepoint ends.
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
    /// let rows = tx.repo::<OrdersDome>().find().with_count(OrdersDome::ITEMS).all().await?;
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
                verified_keys: self.verified_keys.clone(),
                authz: self.authz.clone(),
                registry: self.registry.clone(),
                policy_cache: Arc::clone(&self.policy_cache),
                extensions: Arc::clone(&self.extensions),
            },
            nested: matches!(self.conn, Conn::Tx { .. }),
            write_guard: None,
        }
    }
}

/// A Context for an open transaction, usable as a `Context` through `Deref` (`tx.repo::<D>()`).
///
/// `commit` commits and `rollback` cancels; dropping it rolls back. Inside a transaction they
/// release or roll back the savepoint.
pub struct Transaction {
    ctx: Context,
    /// A savepoint inside another transaction.
    nested: bool,
    // Drop after the DB transaction, also when a pending save is cancelled.
    write_guard: Option<OwnedMutexGuard<()>>,
}

impl Transaction {
    /// Commits.
    ///
    /// On PostgreSQL, returns an `Err` and commits nothing if the error of a failed statement was
    /// ignored. An `Err` here rolls back.
    pub async fn commit(self) -> Result<(), DbErr> {
        self.check_not_lost()?;
        let Transaction {
            ctx,
            nested,
            write_guard: _guard,
        } = self;
        let Conn::Tx { tx, .. } = ctx.conn else {
            unreachable!("a Transaction always holds a transaction connection")
        };
        if !nested {
            // PostgreSQL answers COMMIT with a silent ROLLBACK after a failed statement.
            check_not_aborted(&tx).await?;
        }
        tx.commit().await
    }

    /// Rolls back.
    pub async fn rollback(self) -> Result<(), DbErr> {
        let Conn::Tx { tx, lost, .. } = self.ctx.conn else {
            unreachable!("a Transaction always holds a transaction connection")
        };
        let ended = self.nested && sqlite_transaction_ended(&tx).await;
        let result = tx.rollback().await;
        // The savepoint is gone because the database ended the whole transaction.
        if (result.is_err() || ended) && self.nested {
            lost.store(true, Ordering::SeqCst);
        }
        result
    }

    /// Commits if `result` is `Ok`; otherwise rolls back and returns the error.
    /// A rollback failure is logged and the original error wins.
    ///
    /// ```text
    /// let tx = ctx.begin().await?;
    /// let result = tx.repo::<OrdersDome>().save(order).await;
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

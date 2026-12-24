//! `Transaction`, a Context on an open transaction or savepoint, and the `Context` methods that
//! begin one.

use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use sea_orm::{
    ConnectionTrait, DatabaseConnectionType, DatabaseTransaction, DbBackend, DbErr, IsolationLevel,
    SqliteTransactionMode, TransactionOptions, TransactionTrait,
};
use tokio::sync::OwnedMutexGuard;

use super::{Conn, Context, FailOnDrop, Level};
use crate::policy::resolve::PolicyCache;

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
    /// The registry and the values of `with_extension` are inherited. Dropping the `Transaction`
    /// without `commit` rolls back, including an early return through `?`.
    ///
    /// ```text
    /// let tx = ctx.begin().await?;
    /// tx.repo::<OrdersDome>().insert(order).await?;
    /// tx.repo::<OrderItemsDome>().insert(item).await?;
    /// tx.commit().await?;
    /// ```
    ///
    /// Operations that write (a save, delete, restore, `touch` or association operation) join the
    /// transaction they are called in. Once one of them returns an `Err`, such as a validation
    /// error or a `Conflict`, or any statement in the transaction fails, or either is cancelled,
    /// the transaction can only be rolled back: every later read, write, `begin` and `commit` in
    /// it is an `Err`. A read that returns `NotFound` or `Forbidden` changes nothing. Neither does a
    /// write refused before it begins for a mistake in the code: a wrong declaration (`Usage`) or a
    /// column the caller cannot give (`ManagedColumn`, except for what `before_save` set).
    ///
    /// To go on after a failure, call the operation in a savepoint and end that with `rollback` or
    /// `finish`. A failed savepoint that is only dropped, or that `commit` refuses, fails the
    /// transaction around it too, as the database may not have been able to undo it alone.
    ///
    /// ```text
    /// for row in rows {
    ///     let savepoint = tx.begin().await?;
    ///     let added = savepoint.repo::<ProductsDome>().insert(row).await;
    ///     match savepoint.finish(added).await {
    ///         Ok(_) => {}
    ///         Err(RepoError::Validation(errors)) => skipped.push(errors),
    ///         Err(error) => return Err(error),
    ///     }
    /// }
    /// ```
    ///
    /// Operations on one transaction may be called concurrently, but they run one after another: a
    /// write holds back every other operation and statement until it ends, hooks included. If one
    /// fails, those still waiting return an `Err`, and all of them are undone. While a savepoint is
    /// open, use only the innermost one until it ends.
    pub async fn begin(&self) -> Result<Transaction, DbErr> {
        let (tx, level, operations) = match &self.conn {
            Conn::Pool(pool) => return Ok(self.transaction(pool.begin().await?, None)),
            Conn::Tx {
                tx,
                level,
                operations,
            } => (tx, level, operations),
        };
        let _operation = operations.lock().await;
        level.check()?;
        // SeaORM rolls back one level too many if the savepoint fails or is cancelled.
        let on_drop = FailOnDrop::new(level, Level::fail_all);
        let savepoint = tx.begin().await?;
        on_drop.disarm();
        Ok(self.transaction(savepoint, Some(Arc::clone(level))))
    }

    /// Begins a transaction that takes SQLite's write lock at once (`BEGIN IMMEDIATE`); otherwise
    /// the same as [`Self::begin`].
    ///
    /// Use it for a transaction that reads and then writes. On SQLite it waits, up to the busy
    /// timeout, for another connection to finish writing. With `begin`, the write fails with
    /// `database is locked` if another connection wrote after the read.
    ///
    /// On other databases, and inside a transaction, it is the same as `begin`. Inside one, how the
    /// outermost transaction was begun decides when the write lock is taken.
    ///
    /// ```text
    /// let tx = ctx.begin_immediate().await?;
    /// let product = tx.repo::<ProductsDome>().get(42).await?;
    /// // check the row, then save it through `tx`
    /// tx.commit().await?;
    /// ```
    pub async fn begin_immediate(&self) -> Result<Transaction, DbErr> {
        let Conn::Pool(pool) = &self.conn else {
            return self.begin().await;
        };
        let options = TransactionOptions {
            sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
            ..Default::default()
        };
        let tx = pool.begin_with_options(options).await?;
        Ok(self.transaction(tx, None))
    }

    // Inside a transaction the write joins it, without a savepoint, and holds back the other
    // operations until it ends. One of them could otherwise be undone by a savepoint of its hooks.
    pub(crate) async fn begin_write(&self) -> Result<Transaction, DbErr> {
        let Conn::Tx {
            tx,
            level,
            operations,
        } = &self.conn
        else {
            return self.begin_immediate().await;
        };
        let operation = Arc::clone(operations).lock_owned().await;
        level.check()?;
        Ok(Transaction {
            ctx: self.on(
                Conn::Tx {
                    tx: Arc::clone(tx),
                    level: Arc::clone(level),
                    operations: Arc::default(),
                },
                Arc::clone(&self.policy_cache),
            ),
            joined: true,
            on_drop: FailOnDrop::new(level, Level::fail),
            _operation: Some(operation),
        })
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
        let tx = pool.begin_with_config(Some(isolation), None).await?;
        Ok(self.transaction(tx, None))
    }

    fn transaction(&self, tx: DatabaseTransaction, outer: Option<Arc<Level>>) -> Transaction {
        let level = Arc::new(Level {
            failed: AtomicBool::new(false),
            outer,
        });
        let on_drop = FailOnDrop::new(&level, Level::fail_outer_if_failed);
        Transaction {
            ctx: self.on(
                Conn::Tx {
                    tx: Arc::new(tx),
                    level,
                    operations: Arc::default(),
                },
                Arc::new(PolicyCache::inside(&self.policy_cache)),
            ),
            joined: false,
            on_drop,
            _operation: None,
        }
    }

    fn on(&self, conn: Conn, policy_cache: Arc<PolicyCache>) -> Context {
        Context {
            conn,
            registry: self.registry.clone(),
            policy_cache,
            extensions: Arc::clone(&self.extensions),
        }
    }
}

/// A Context for an open transaction, usable as a `Context` through `Deref` (`tx.repo::<D>()`).
///
/// `commit` commits and `rollback` cancels; dropping it rolls back. Inside a transaction they
/// release or roll back the savepoint. End a savepoint in which something failed with `rollback` or
/// `finish`: otherwise the transaction around it cannot go on (see [`Context::begin`]).
pub struct Transaction {
    ctx: Context,
    /// A write that joined the transaction of its caller, which is the one to end it.
    joined: bool,
    on_drop: FailOnDrop,
    /// The `operations` of the joined transaction. Dropped after `on_drop`, so that those waiting
    /// see the failure.
    _operation: Option<OwnedMutexGuard<()>>,
}

impl Transaction {
    /// Commits.
    ///
    /// Returns an `Err` and commits nothing if something in the transaction failed or was
    /// cancelled (see [`Context::begin`]), even if its error was ignored. An `Err` here rolls back.
    pub async fn commit(self) -> Result<(), DbErr> {
        self.check_not_failed()?;
        if self.joined {
            self.on_drop.disarm();
            return Ok(());
        }
        let policy_cache = Arc::clone(&self.ctx.policy_cache);
        let (tx, on_drop) = self.end()?;
        tx.commit().await?;
        on_drop.disarm();
        policy_cache.commit();
        Ok(())
    }

    /// Rolls back. The transaction around a savepoint can then go on, unless this is an `Err` or the
    /// database had ended the whole transaction, such as on a MySQL deadlock.
    pub async fn rollback(self) -> Result<(), DbErr> {
        if self.joined {
            return Ok(());
        }
        let failed_savepoint = match &self.ctx.conn {
            Conn::Tx { level, .. } => level.failed() && level.outer.is_some(),
            Conn::Pool(_) => false,
        };
        let (tx, on_drop) = self.end()?;
        let ended = failed_savepoint && sqlite_transaction_ended(&tx).await;
        tx.rollback().await?;
        if !ended {
            on_drop.disarm();
        }
        Ok(())
    }

    // Counts as failed from here on, so that the transaction around a savepoint fails unless the
    // database confirms the end.
    fn end(self) -> Result<(DatabaseTransaction, FailOnDrop), DbErr> {
        let Conn::Tx { tx, level, .. } = self.ctx.conn else {
            unreachable!("a Transaction always holds a transaction connection")
        };
        level.fail();
        let tx = Arc::try_unwrap(tx)
            .map_err(|_| DbErr::Custom("the transaction is still in use".to_string()))?;
        Ok((tx, self.on_drop))
    }

    /// Commits if `result` is `Ok`; otherwise rolls back and returns the error.
    /// A rollback failure is logged and the original error wins.
    ///
    /// ```text
    /// let tx = ctx.begin().await?;
    /// let result = tx.repo::<OrdersDome>().insert(order).await;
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

//! `Transaction`, a Context on an open transaction, and the `Context` methods that begin one.

use std::ops::Deref;
use std::sync::Arc;

use sea_orm::{
    DatabaseConnection, DatabaseTransaction, DbBackend, DbErr, IsolationLevel,
    SqliteTransactionMode, TransactionOptions, TransactionTrait,
};
use tokio::runtime::Handle;
use tokio::sync::{Mutex as AsyncMutex, MutexGuard as AsyncMutexGuard};
use tracing::Instrument;

use super::{Conn, Context};
use crate::policy::resolve::PolicyCache;

impl Context {
    /// Begins a transaction.
    ///
    /// What is called on the `Transaction`, hooks included, is committed or rolled back together: the
    /// application decides how much that is. cakedome begins no transaction on its own. An
    /// operation called outside one runs its statements one by one, and what was written before an
    /// `Err` stays.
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
    /// On SQLite, use [`Self::begin_immediate`] for a transaction that saves. A save reads before it
    /// writes, and in one from `begin` it fails at once if another connection wrote in between.
    ///
    /// After an error, it depends on what happened whether the transaction can go on:
    ///
    /// | What happened | Later reads, writes and `commit` |
    /// |---|---|
    /// | A statement failed, as with `Db`, `Duplicate` or a `Restricted` of the database. Also one of a read, of a hook or through [`Self::conn`], and also if its error was ignored | `Err`: only `rollback` is left |
    /// | A statement was cancelled while it ran | The same |
    /// | A `Repo` wrote a row that could not be read back (`Db`), such as a time that the database rounded to `24:00:00` | The same |
    /// | An operation was refused (`Validation`, `Forbidden`, `NotFound`, `Conflict` and the like), or a hook returned an `Err` | Go on |
    /// | An operation was cancelled while it waited for another one, or between two statements, as in a hook that waits for something else | Go on |
    ///
    /// Where it can go on, it is for the application to decide whether to commit. Roll back unless you
    /// know what was written: a hook may have saved other rows before the error, and a few checks
    /// come after the write, such as that of a foreign key that the database chose. The kind of the
    /// error does not tell.
    ///
    /// A row that SeaORM writes through [`Self::conn`] and cannot read back does not fail the
    /// transaction: cakedome does not see that error. Return it, or give it to
    /// [`Transaction::finish`]. If it is ignored, `commit` keeps the row, and reads of it fail.
    ///
    /// Transactions do not nest: inside one, `begin`, `begin_immediate` and `begin_with` do nothing
    /// and return an `Err`, and the transaction goes on. So do not begin one in a hook, whose caller
    /// may have begun one. To keep one part when another fails, commit it before you begin the
    /// next transaction.
    ///
    /// Operations on one transaction may be called concurrently, but a write runs alone: it holds back
    /// every other write and statement until it ends, hooks included. A read does not hold back the
    /// others, and only its statements wait: its permission methods and `before_find` can run while a
    /// save is not finished. Await the save first if the read depends on it.
    ///
    /// On MySQL with an async runtime other than Tokio, do not cancel a `begin`: a later save on its
    /// connection can then be lost.
    pub async fn begin(&self) -> Result<Transaction, DbErr> {
        self.begin_on(self.pool()?, TransactionOptions::default())
            .await
    }

    /// Begins a transaction that takes SQLite's write lock at once (`BEGIN IMMEDIATE`); otherwise
    /// the same as [`Self::begin`].
    ///
    /// Use it for a transaction that reads and then writes, as every save does. On SQLite it waits,
    /// up to the busy timeout, for another connection to finish writing. With `begin`, the write
    /// fails with `database is locked` if another connection wrote after the read.
    ///
    /// On other databases it is the same as `begin`.
    ///
    /// ```text
    /// let tx = ctx.begin_immediate().await?;
    /// let product = tx.repo::<ProductsDome>().get(42).await?;
    /// // check the row, then save it through `tx`
    /// tx.commit().await?;
    /// ```
    pub async fn begin_immediate(&self) -> Result<Transaction, DbErr> {
        let options = TransactionOptions {
            sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
            ..Default::default()
        };
        self.begin_on(self.pool()?, options).await
    }

    /// Begins a transaction with the isolation level `isolation`; otherwise the same as `begin`.
    ///
    /// Use it when separate reads must see the same point in time, such as the parent rows and the
    /// aggregates of `with_count` and `with_exists`. Returns an error without starting anything on
    /// SQLite, which does not support setting one, and inside a transaction, as `begin` does.
    ///
    /// ```text
    /// let tx = ctx.begin_with(IsolationLevel::RepeatableRead).await?;
    /// let rows = tx.repo::<OrdersDome>().find().with_count(OrdersDome::ITEMS).all().await?;
    /// tx.commit().await?;
    /// ```
    pub async fn begin_with(&self, isolation: IsolationLevel) -> Result<Transaction, DbErr> {
        let pool = self.pool()?;
        // SeaORM only logs a warning on SQLite and begins without the isolation level.
        if self.backend() == Some(DbBackend::Sqlite) {
            return Err(DbErr::Custom(
                "begin_with: SQLite does not support setting the isolation level".to_string(),
            ));
        }
        let options = TransactionOptions {
            isolation_level: Some(isolation),
            ..Default::default()
        };
        self.begin_on(pool, options).await
    }

    // sqlx-mysql (0.9.1) does not roll back a `BEGIN` that is cancelled before its answer: the next
    // user of the connection would save in that transaction, which nobody commits. A task of its own
    // goes on until the answer, and then drops the transaction, which rolls back.
    async fn begin_on(
        &self,
        pool: &DatabaseConnection,
        options: TransactionOptions,
    ) -> Result<Transaction, DbErr> {
        let tx = match Handle::try_current() {
            Ok(runtime) if self.backend() == Some(DbBackend::MySql) => {
                let pool = pool.clone();
                let begin = async move { pool.begin_with_options(options).await };
                runtime
                    .spawn(begin.in_current_span())
                    .await
                    .map_err(|e| DbErr::Custom(format!("begin: {e}")))??
            }
            _ => pool.begin_with_options(options).await?,
        };
        Ok(self.transaction(tx))
    }

    // SeaORM would begin a savepoint in a transaction.
    fn pool(&self) -> Result<&DatabaseConnection, DbErr> {
        match &self.conn {
            Conn::Pool(pool) => Ok(pool),
            Conn::Tx { .. } => Err(DbErr::Custom(
                "already in a transaction, and transactions do not nest".to_string(),
            )),
        }
    }

    fn transaction(&self, tx: DatabaseTransaction) -> Transaction {
        let conn = Conn::Tx {
            tx: Arc::new(tx),
            failed: Arc::default(),
            operations: AsyncMutex::default(),
        };
        let policy_cache = Arc::new(PolicyCache::inside(&self.policy_cache));
        Transaction {
            ctx: self.on(conn, policy_cache),
        }
    }

    /// In a transaction, waits until no other operation runs in it, and returns the Context for one
    /// write. The guard holds back the others until the write ends. `None` outside a transaction.
    pub(crate) async fn begin_write(
        &self,
    ) -> Result<Option<(Context, AsyncMutexGuard<'_, ()>)>, DbErr> {
        let Conn::Tx {
            tx,
            failed,
            operations,
        } = &self.conn
        else {
            return Ok(None);
        };
        let operation = operations.lock().await;
        failed.check()?;
        let conn = Conn::Tx {
            tx: Arc::clone(tx),
            failed: Arc::clone(failed),
            operations: AsyncMutex::default(),
        };
        let ctx = self.on(conn, Arc::clone(&self.policy_cache));
        Ok(Some((ctx, operation)))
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
/// `commit` commits and `rollback` cancels; dropping it rolls back. Once a statement in it has
/// failed, only a rollback is left (see [`Context::begin`]).
pub struct Transaction {
    ctx: Context,
}

impl Transaction {
    /// Commits.
    ///
    /// Returns an `Err` and commits nothing if a statement in the transaction failed or was
    /// cancelled (see [`Context::begin`]), even if its error was ignored. An `Err` here rolls back.
    pub async fn commit(self) -> Result<(), DbErr> {
        self.check_not_failed()?;
        let policy_cache = Arc::clone(&self.ctx.policy_cache);
        self.into_tx()?.commit().await?;
        policy_cache.commit();
        Ok(())
    }

    /// Rolls back.
    pub async fn rollback(self) -> Result<(), DbErr> {
        self.into_tx()?.rollback().await
    }

    // A write shares it only while it runs, and borrows `self`, so none is left here unless its future
    // was leaked.
    fn into_tx(self) -> Result<DatabaseTransaction, DbErr> {
        let Conn::Tx { tx, .. } = self.ctx.conn else {
            unreachable!("a Transaction always holds a transaction connection")
        };
        Arc::into_inner(tx).ok_or_else(|| {
            DbErr::Custom("an operation in the transaction has not ended".to_string())
        })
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

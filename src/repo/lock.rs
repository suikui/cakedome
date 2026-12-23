//! The row locks, and the reads that take them.

use sea_orm::sea_query::LockType;
use sea_orm::{
    Condition, ConnectionTrait, DbBackend, EntityTrait, QueryFilter, QuerySelect, Select,
};

use super::RepoError;
use crate::context::Context;
use crate::dome::Dome;
use crate::key::Key;
use crate::row::ModelOf;

#[derive(Clone, Copy)]
pub(crate) enum RowLock {
    // `SELECT … FOR UPDATE` (SeaORM adds nothing on SQLite).
    Exclusive,
    // For a row that is about to be updated: as strong as the UPDATE itself takes. PostgreSQL's
    // `FOR NO KEY UPDATE` does not wait for the shared lock (`FOR KEY SHARE`) of a save whose row
    // refers to this one, as `FOR UPDATE` would.
    Update,
    // For a row that another row is about to refer to: as strong as the database's own foreign key
    // check takes. PostgreSQL's `FOR KEY SHARE` lets updates of the other columns go on; MySQL has
    // only `FOR SHARE` (sea-query would write `FOR KEY SHARE` there too, which MySQL does not
    // parse).
    Shared,
}

impl RowLock {
    // SQLite has no row lock: `select` is returned as it is.
    pub(crate) fn on<E: EntityTrait>(self, select: Select<E>, backend: DbBackend) -> Select<E> {
        let lock = match (self, backend) {
            (Self::Exclusive, _) => LockType::Update,
            (Self::Update, DbBackend::Postgres) => LockType::NoKeyUpdate,
            (Self::Update, DbBackend::MySql) => LockType::Update,
            (Self::Shared, DbBackend::Postgres) => LockType::KeyShare,
            (Self::Shared, DbBackend::MySql) => LockType::Share,
            (Self::Update | Self::Shared, _) => return select,
        };
        select.lock(lock)
    }
}

// The row `id` if it meets `condition`. Always locked, so that the row written later is the one the
// condition was checked on, and so that MySQL returns the latest committed row rather than the
// transaction's snapshot.
pub(crate) async fn one_locked<D: Dome>(
    ctx: &Context,
    id: Key<D>,
    condition: Condition,
    lock: RowLock,
) -> Result<Option<ModelOf<D>>, RepoError> {
    let select = D::Entity::find_by_id(id).filter(condition);
    let conn = ctx.repo_conn().await?;
    let select = lock.on(select, conn.get_database_backend());
    Ok(select.one(&conn).await?)
}

pub(crate) async fn all_shared<E: EntityTrait>(
    ctx: &Context,
    select: Select<E>,
) -> Result<Vec<E::Model>, RepoError> {
    let conn = ctx.repo_conn().await?;
    let select = RowLock::Shared.on(select, conn.get_database_backend());
    Ok(select.all(&conn).await?)
}

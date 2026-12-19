//! Checks that a row may be chosen as the target of a foreign key, and bulk helpers that work
//! without the target's Policy.

use crate::repo::GuardedRepo;
use std::collections::{HashMap, HashSet};

use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DbErr, EntityTrait, QueryFilter, QuerySelect, Value,
};

use super::util::{ColumnOf, primary_column, row_id_of, row_key};
use crate::context::Context;
use crate::key::{Key, RowId, RowKey};
use crate::meta::{active_column, active_filter};
use crate::policy::{Action, resolve};
use crate::repo::{RepoError, shared_lock};

/// Returns whether the row `id` can be chosen as a foreign-key target.
///
/// False without `can(View)` on `R`; otherwise the row must be within scope and soft delete, and
/// active if `R` is Activatable. The row is read with a shared lock as strong as the database's
/// own foreign key check takes (`FOR KEY SHARE` on PostgreSQL, `FOR SHARE` on MySQL, none on
/// SQLite), so that MySQL sees a row committed after the first read of the transaction.
pub async fn selectable<R: GuardedRepo>(ctx: &Context, id: &RowId) -> Result<bool, RepoError> {
    selectable_by::<R, Key<R>>(ctx, primary_column::<R>(), id, None).await
}

/// A `value` that is not a `K` counts as not found.
pub(crate) async fn selectable_by<R: GuardedRepo, K: RowKey>(
    ctx: &Context,
    column: ColumnOf<R>,
    value: &RowId,
    extra: Option<Condition>,
) -> Result<bool, RepoError> {
    let Some(id) = K::from_row_id(value) else {
        return Ok(false);
    };
    let viewable = match ctx.registry().repo::<R>() {
        Some(repo) => resolve::can(ctx, &*repo, Action::View).await?,
        None => false,
    };
    if !viewable {
        return Ok(false);
    }
    let mut find = ctx
        .repo::<R>()
        .find()
        .for_association()
        .filter(column.eq(id))
        .limit(1)
        .lock_shared();
    if let Some(extra) = extra {
        find = find.filter(extra);
    }
    if let Some(active) = active_filter::<R::Entity>(&ctx.registry().spec_of::<R::Entity>()) {
        find = find.filter(active);
    }
    Ok(!find.all().await?.is_empty())
}

/// Returns the `column` values among `ids` whose rows match the association condition.
///
/// Policy and soft delete are deliberately skipped: the condition alone defines which rows are
/// related, so the targets an association operation accepts do not depend on the viewer. Read with
/// a shared lock like `selectable`.
pub(crate) async fn matching_by<R: GuardedRepo, K: RowKey>(
    ctx: &Context,
    column: ColumnOf<R>,
    ids: &[RowId],
    filter: Condition,
) -> Result<HashSet<RowId>, RepoError> {
    ctx.check_usable()?;
    let ids: Vec<K> = ids.iter().filter_map(K::from_row_id).collect();
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let mut select = R::Entity::find().filter(column.is_in(ids)).filter(filter);
    let conn = ctx.repo_conn().await?;
    if let Some(lock) = shared_lock(conn.db().get_database_backend()) {
        select = select.lock(lock);
    }
    let rows = select.all(conn.db()).await?;
    Ok(rows.iter().filter_map(|m| row_id_of(m, column)).collect())
}

// Read with a shared lock like `selectable`.
pub(crate) async fn binding_values<R: GuardedRepo>(
    ctx: &Context,
    column: ColumnOf<R>,
    ids: &[RowId],
) -> Result<HashMap<RowId, RowId>, RepoError> {
    ctx.check_usable()?;
    let ids: Vec<Key<R>> = ids.iter().filter_map(Key::<R>::from_row_id).collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut select = R::Entity::find().filter(primary_column::<R>().is_in(ids));
    let conn = ctx.repo_conn().await?;
    if let Some(lock) = shared_lock(conn.db().get_database_backend()) {
        select = select.lock(lock);
    }
    let rows = select.all(conn.db()).await?;
    Ok(rows
        .iter()
        .filter_map(|m| Some((row_key::<R>(m)?.into_row_id(), row_id_of(m, column)?)))
        .collect())
}

// A locking read sees the latest rows even in an older MySQL snapshot. A single reference
// suffices. In particular no join to the target, finder or Policy can hide a reference.
pub(super) async fn restrict<R: GuardedRepo>(
    ctx: &Context,
    name: &str,
    fk: ColumnOf<R>,
    parent: &RowId,
    physical: bool,
) -> Result<(), RepoError> {
    let mut query = R::Entity::find().filter(fk.eq(Value::from(parent)));
    if !physical && let Some(alive) = not_soft_deleted::<R::Entity>(ctx)? {
        query = query.filter(alive);
    }
    if query
        .lock_exclusive()
        .one(ctx.repo_conn().await?.db())
        .await?
        .is_some()
    {
        return Err(RepoError::Restricted(name.to_string()));
    }
    Ok(())
}

fn not_soft_deleted<E: sea_orm::EntityTrait>(
    ctx: &Context,
) -> Result<Option<sea_orm::sea_query::SimpleExpr>, DbErr> {
    let spec = ctx.registry().spec_of::<E>();
    let active = active_column::<E>(&spec)?;
    if spec.lifecycle != crate::meta::Lifecycle::SoftDelete {
        return Ok(None);
    }
    Ok(active.map(|c| c.eq(true)))
}

//! Checks that a row may be chosen as the target of a foreign key, and bulk helpers that work
//! without the target's permissions.

use crate::dome::Dome;
use std::collections::{HashMap, HashSet};

use sea_orm::sea_query::SimpleExpr;
use sea_orm::{ColumnTrait, Condition, EntityTrait, QueryFilter, QuerySelect, Value};

use super::util::{ColumnOf, IN_LIST_MAX, can_view, primary_column, row_id_of, row_key};
use crate::context::Context;
use crate::key::{Key, RowId, RowKey};
use crate::meta::{active_filter, soft_delete_column};
use crate::repo::{Find, RepoError, all_shared};

/// Returns whether the row `id` can be chosen as a foreign-key target.
///
/// False without `can(View)` on `D`; otherwise the row must be within `row_access` and soft delete,
/// and active if `D` is Activatable. The row is read with a shared lock as strong as the database's
/// own foreign key check takes (`FOR KEY SHARE` on PostgreSQL, `FOR SHARE` on MySQL, none on
/// SQLite), so that MySQL sees a row committed after the first read of the transaction.
pub async fn selectable<D: Dome>(ctx: &Context, id: &RowId) -> Result<bool, RepoError> {
    selectable_by::<D, Key<D>>(ctx, primary_column::<D>(), id, None).await
}

/// A `value` that is not a `K` counts as not found.
pub(crate) async fn selectable_by<D: Dome, K: RowKey>(
    ctx: &Context,
    column: ColumnOf<D>,
    value: &RowId,
    extra: Option<Condition>,
) -> Result<bool, RepoError> {
    let Some(id) = K::from_row_id(value) else {
        return Ok(false);
    };
    let Some(mut find) = find_selectable::<D>(ctx, column.eq(id)).await? else {
        return Ok(false);
    };
    if let Some(extra) = extra {
        find = find.filter(extra);
    }
    Ok(!find.limit(1).all().await?.is_empty())
}

/// Returns those of `ids` that are `selectable`.
pub(crate) async fn selectable_among<D: Dome>(
    ctx: &Context,
    ids: &[RowId],
) -> Result<HashSet<RowId>, RepoError> {
    let ids: Vec<Key<D>> = ids.iter().filter_map(Key::<D>::from_row_id).collect();
    let mut found = HashSet::new();
    for ids in ids.chunks(IN_LIST_MAX) {
        let among = primary_column::<D>().is_in(ids.iter().cloned());
        let Some(find) = find_selectable::<D>(ctx, among).await? else {
            break;
        };
        let rows = find.all().await?;
        found.extend(
            rows.iter()
                .filter_map(row_key::<D>)
                .map(RowKey::into_row_id),
        );
    }
    Ok(found)
}

// The rows matching `condition` that `selectable` accepts; `None` without `can(View)`.
async fn find_selectable<D: Dome>(
    ctx: &Context,
    condition: SimpleExpr,
) -> Result<Option<Find<'_, D>>, RepoError> {
    if !can_view::<D>(ctx).await? {
        return Ok(None);
    }
    let mut find = ctx
        .repo::<D>()
        .find()
        .for_association()
        .filter(condition)
        .lock_shared();
    if let Some(active) = active_filter::<D::Entity>(ctx.registry().registered_meta::<D>()?) {
        find = find.filter(active);
    }
    Ok(Some(find))
}

/// Returns the `column` values among `ids` whose rows match the association condition.
///
/// Permissions and soft delete are deliberately skipped: the condition alone defines which rows are
/// related, so the targets an association operation accepts do not depend on the viewer. Read with
/// a shared lock like `selectable`.
pub(crate) async fn matching_by<D: Dome, K: RowKey>(
    ctx: &Context,
    column: ColumnOf<D>,
    ids: &[RowId],
    filter: Condition,
) -> Result<HashSet<RowId>, RepoError> {
    ctx.check_usable()?;
    let ids: Vec<K> = ids.iter().filter_map(K::from_row_id).collect();
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let select = D::Entity::find().filter(column.is_in(ids)).filter(filter);
    let rows = all_shared(ctx, select).await?;
    Ok(rows.iter().filter_map(|m| row_id_of(m, column)).collect())
}

// Read with a shared lock like `selectable`.
pub(crate) async fn binding_values<D: Dome>(
    ctx: &Context,
    column: ColumnOf<D>,
    ids: &[RowId],
) -> Result<HashMap<RowId, RowId>, RepoError> {
    ctx.check_usable()?;
    let ids: Vec<Key<D>> = ids.iter().filter_map(Key::<D>::from_row_id).collect();
    let mut values = HashMap::new();
    for ids in ids.chunks(IN_LIST_MAX) {
        let select = D::Entity::find().filter(primary_column::<D>().is_in(ids.iter().cloned()));
        let rows = all_shared(ctx, select).await?;
        values.extend(
            rows.iter()
                .filter_map(|m| Some((row_key::<D>(m)?.into_row_id(), row_id_of(m, column)?))),
        );
    }
    Ok(values)
}

// A locking read sees the latest rows even in an older MySQL snapshot. A single reference
// suffices. In particular no join to the target, finder or permission can hide a reference.
pub(super) async fn restrict<D: Dome>(
    ctx: &Context,
    name: &str,
    fk: ColumnOf<D>,
    parent: &RowId,
    physical: bool,
) -> Result<(), RepoError> {
    let mut query = D::Entity::find().filter(fk.eq(Value::from(parent)));
    if !physical && let Some(alive) = not_soft_deleted::<D>(ctx)? {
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

fn not_soft_deleted<D: Dome>(
    ctx: &Context,
) -> Result<Option<sea_orm::sea_query::SimpleExpr>, RepoError> {
    let meta = ctx.registry().registered_meta::<D>()?;
    Ok(soft_delete_column::<D::Entity>(meta)?.map(|c| c.eq(true)))
}

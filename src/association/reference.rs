//! Checks that a row may be chosen as the target of a foreign key, and reads the value that refers to
//! it.

use std::collections::{HashMap, HashSet};

use sea_orm::sea_query::IntoCondition;
use sea_orm::{ColumnTrait, Condition};

use crate::context::Context;
use crate::dome::Dome;
use crate::key::{ColumnKey, Key, RowId, RowKey};
use crate::policy::{Action, resolve};
use crate::repo::{Find, RepoError};
use crate::row::{ColumnOf, ModelOf, has_key, has_one_of, row_id_of, row_key};

/// Returns whether a row with `value` in `column` can be chosen as a foreign-key target.
///
/// False without `can(View)` on `D`; otherwise the row must be within `row_access` and soft delete.
/// A `value` that is not a `K` counts as not found.
pub(crate) async fn selectable_by<D: Dome, K: ColumnKey>(
    ctx: &Context,
    column: ColumnOf<D>,
    value: &RowId,
) -> Result<bool, RepoError> {
    let Some(id) = K::from_row_id(value) else {
        return Ok(false);
    };
    let Some(find) = find_selectable::<D>(ctx, column.eq(id)).await? else {
        return Ok(false);
    };
    Ok(find.first_model().await?.is_some())
}

/// Returns the row `id` if it can be chosen as in `selectable_by` and meets `condition`.
pub(crate) async fn selectable_row<D: Dome>(
    ctx: &Context,
    id: &RowId,
    condition: Option<Condition>,
) -> Result<Option<ModelOf<D>>, RepoError> {
    let Some(id) = Key::<D>::from_row_id(id) else {
        return Ok(None);
    };
    let chosen = has_key::<D>(id).add_option(condition);
    let Some(find) = find_selectable::<D>(ctx, chosen).await? else {
        return Ok(None);
    };
    find.first_model().await
}

/// Returns those of `ids` whose rows can be chosen as in `selectable_by`.
pub(crate) async fn selectable_among<D: Dome>(
    ctx: &Context,
    ids: &[RowId],
) -> Result<HashSet<RowId>, RepoError> {
    let ids: Vec<Key<D>> = ids.iter().filter_map(Key::<D>::from_row_id).collect();
    let mut found = HashSet::new();
    for among in has_one_of::<D>(&ids, ColumnTrait::into_expr) {
        let Some(find) = find_selectable::<D>(ctx, among).await? else {
            break;
        };
        let rows = find.models().await?;
        found.extend(
            rows.iter()
                .filter_map(row_key::<D>)
                .map(RowKey::into_row_id),
        );
    }
    Ok(found)
}

// The rows matching `condition` that can be chosen; `None` without `can(View)`.
async fn find_selectable<D: Dome>(
    ctx: &Context,
    condition: impl IntoCondition,
) -> Result<Option<Find<'_, D>>, RepoError> {
    if !can_view::<D>(ctx).await? {
        return Ok(None);
    }
    let find = ctx.repo::<D>().find().for_association().filter(condition);
    Ok(Some(find))
}

/// Returns the foreign key value that refers to each row of `ids`, in the same order: the id itself
/// without a `binding_key`, read from no table, else that column of the row. That is `None` if the
/// value is NULL or the row cannot be chosen as in `selectable_by`: what an operation answers about the
/// value of a hidden row would tell the caller that the row exists.
pub(crate) async fn foreign_key_values<D: Dome>(
    ctx: &Context,
    binding_key: Option<ColumnOf<D>>,
    ids: &[RowId],
) -> Result<Vec<Option<RowId>>, RepoError> {
    let Some(column) = binding_key else {
        return Ok(ids.iter().cloned().map(Some).collect());
    };
    let found = binding_values::<D>(ctx, column, ids).await?;
    Ok(ids.iter().map(|id| found.get(id).cloned()).collect())
}

async fn binding_values<D: Dome>(
    ctx: &Context,
    column: ColumnOf<D>,
    ids: &[RowId],
) -> Result<HashMap<RowId, RowId>, RepoError> {
    let ids: Vec<Key<D>> = ids.iter().filter_map(Key::<D>::from_row_id).collect();
    let mut values = HashMap::new();
    for among in has_one_of::<D>(&ids, ColumnTrait::into_expr) {
        let Some(find) = find_selectable::<D>(ctx, among).await? else {
            break;
        };
        let rows = find.models().await?;
        values.extend(
            rows.iter()
                .filter_map(|m| Some((row_key::<D>(m)?.into_row_id(), row_id_of(m, column)?))),
        );
    }
    Ok(values)
}

pub(super) async fn can_view<D: Dome>(ctx: &Context) -> Result<bool, RepoError> {
    match ctx.registry().dome::<D>() {
        Some(dome) => resolve::can(ctx, &*dome, Action::View).await,
        None => Ok(false),
    }
}

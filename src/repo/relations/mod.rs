//! Association operations on one parent row, from `Repo::has_many`, `has_one`,
//! `belongs_to` and `belongs_to_many`. Saving a row never writes its associations; the caller
//! picks each operation.
//!
//! A hasMany, hasOne or many-to-many operation needs only the parent's View: `can(View)`, and the
//! parent row within `row_access(View)`, soft delete and `before_find`. The parent's Edit
//! permission, save hooks and observers are not involved, and the parent is not written. The
//! children and join rows are written through their own Dome. A belongsTo operation updates the row
//! that holds the foreign key, like `Repo::update`.
//!
//! The declaration (`Usage`) and the columns given (`ManagedColumn`) are checked first, without the
//! DB. Then come `can` of the parent, or of the row that holds the foreign key, whether the
//! association is usable, and the read of that row. A foreign key given for a child or a join row that
//! refers to a column outside the primary key (`binding_key`) is checked only after the read of the
//! row it refers to, and the primary key given for the row of a hasOne or for a join row that exists
//! after the read of that row.
//!
//! An operation begins no transaction, so the rows written before an `Err` stay outside one. To
//! commit or roll back the rows of an operation, or of several, together, begin a transaction and
//! call them on its Repo:
//!
//! ```text
//! let tx = ctx.begin().await?;
//! let orders = tx.repo::<OrdersDome>();
//! orders.has_many(OrdersDome::ITEMS, 42).update(11, changes).await?;
//! orders.belongs_to_many(OrdersDome::TAGS, 42).sync(vec![5, 8]).await?;
//! tx.commit().await?;
//! ```

mod belongs_to;
mod children;
mod has_many;
mod has_one;
mod many_to_many;
mod parent;

pub use belongs_to::BelongsToHandle;
pub use has_many::HasManyHandle;
pub use has_one::HasOneHandle;
pub use many_to_many::ManyToManyHandle;

use std::collections::HashSet;

use sea_orm::sea_query::IntoCondition;
use sea_orm::{ColumnTrait, EntityTrait, IdenStatic, QueryFilter, Select};

use super::guard::DeletedRows;
use super::{Checked, Repo, RepoError};
use crate::association::{Association, registered_declaration};
use crate::context::Context;
use crate::dome::Dome;
use crate::key::{Key, RowId};
use crate::meta::not_deleted;
use crate::policy::Action;
use crate::row::{ColumnOf, ModelOf, key_values, row_key, same_column};

fn not_writable<D: Dome>(name: &str) -> RepoError {
    RepoError::usage(format!(
        "{}: association {name} has a filter or a finder and cannot be written",
        <D as Dome>::dome_name()
    ))
}

// Call it before the write begins, like `agree_with_id`: mistakes in the code are refused before
// anything else is checked.
fn writable<'c, D: Dome, A: Association>(ctx: &'c Context, name: &str) -> Result<&'c A, RepoError> {
    let registered = registered_declaration::<D, A>(ctx, name)?;
    if registered.written_keys().is_empty() {
        return Err(not_writable::<D>(name));
    }
    Ok(registered)
}

// Whether `column` can be set to NULL, as `Repo::patch` and the schema tell it.
fn takes_null<D: Dome>(ctx: &Context, column: ColumnOf<D>) -> Result<bool, RepoError> {
    let registry = ctx.registry();
    let field = registry.registered_meta::<D>()?.column(column.as_str());
    Ok(registry.samples::<D>()?.is_nullable(field))
}

// Checks the foreign key `column`, given for a child or a join row, if it refers to a primary key
// column of `T`: its value is then in `id`, known before that row is read. The value of another
// `binding` is checked once it is.
fn agree_with_id<M: Dome, T: Dome>(
    member: &mut Checked<M>,
    column: ColumnOf<M>,
    binding: ColumnOf<T>,
    id: &Key<T>,
) -> Result<(), RepoError> {
    let mut key = key_values::<T>(id.clone());
    match key.find(|(primary, _)| same_column(*primary, binding)) {
        Some((_, value)) => member.agree(column, &value),
        None => Ok(()),
    }
}

async fn read_parent<D: Dome>(
    repo: &Repo<'_, D>,
    association: &dyn Association,
    id: &Key<D>,
) -> Result<ModelOf<D>, RepoError> {
    let opened = repo
        .open(
            Action::View,
            Some(association),
            id.clone(),
            DeletedRows::Without,
        )
        .await?;
    Ok(opened.row)
}

// Fails with `Forbidden` if the caller does not see one of the rows `all`, read from the table
// itself, without telling which or how many are hidden. A row committed between the two reads is
// only among the ones seen, and is not a hidden one.
fn require_all_seen<K>(all: &HashSet<K>, seen: impl Fn(&K) -> bool) -> Result<(), RepoError> {
    if all.iter().all(seen) {
        Ok(())
    } else {
        Err(RepoError::Forbidden)
    }
}

// The rows that meet `condition` and are not soft-deleted, read from the table itself so that neither
// the `row_access` nor the `before_find` of `D` leaves one out.
fn table_rows<D: Dome>(
    ctx: &Context,
    condition: impl IntoCondition,
) -> Result<Select<D::Entity>, RepoError> {
    let kept = not_deleted::<D::Entity>(ctx.registry().registered_meta::<D>()?)?;
    let mut select = D::Entity::find().filter(condition);
    if let Some(kept) = kept {
        select = select.filter(kept);
    }
    Ok(select)
}

// The `table_rows` whose foreign key `fk` has the value of the parent.
fn rows_of_parent<C: Dome>(
    ctx: &Context,
    fk: ColumnOf<C>,
    parent: &RowId,
) -> Result<Select<C::Entity>, RepoError> {
    table_rows::<C>(ctx, fk.eq(parent.column_value()))
}

// The keys of all `rows_of_parent`.
async fn keys_of_parent<C: Dome>(
    ctx: &Context,
    fk: ColumnOf<C>,
    parent: &RowId,
) -> Result<HashSet<Key<C>>, RepoError> {
    let rows = rows_of_parent::<C>(ctx, fk, parent)?
        .all(&ctx.repo_conn()?)
        .await?;
    Ok(rows.iter().filter_map(row_key::<C>).collect())
}

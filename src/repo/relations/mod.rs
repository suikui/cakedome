//! Association operations on one parent row, from `Repo::has_many`, `has_one`,
//! `belongs_to` and `belongs_to_many`. Saving a row never writes its associations; the caller
//! picks each operation.
//!
//! A hasMany, hasOne or many-to-many operation runs in its own transaction, or joins the one it is
//! called in. It needs only the parent's View: `can(View)`, and the parent row within
//! `row_access(View)`, soft delete and `before_find`. The parent's Edit permission, save hooks and
//! observers are not involved, and the parent is not written. The children and join rows are
//! written through their own Dome. A belongsTo operation updates the row that holds the foreign
//! key, like `Repo::update`.
//!
//! The declaration (`Usage`) and the columns given (`ManagedColumn`) are checked before the
//! transaction begins. Then come `can` of the parent, or of the row that holds the foreign key,
//! whether the association is usable, and the read of that row.
//!
//! To run several operations as one, or to change the parent as well, begin a transaction and
//! call them on its Dome:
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

use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, EntityTrait, IdenStatic, QueryFilter, Select, Value,
};

use super::guard::{DeletedRows, registered_dome};
use super::{Checked, Repo, RepoError};
use crate::association::{Association, registered_declaration};
use crate::context::Context;
use crate::dome::Dome;
use crate::key::{Key, RowId};
use crate::marshal::WriteMode;
use crate::meta::not_deleted;
use crate::policy::Action;
use crate::row::{ActiveModelOf, ColumnOf, ModelOf};

fn not_writable<D: Dome>(name: &str) -> RepoError {
    RepoError::usage(format!(
        "{}: association {name} has a filter or a finder and cannot be written",
        <D as Dome>::dome_name()
    ))
}

// Call it before the write begins, like `checked_member`: a mistake then leaves the transaction
// around it usable.
fn writable<'c, D: Dome, A: Association>(ctx: &'c Context, name: &str) -> Result<&'c A, RepoError> {
    registered_dome::<D>(ctx)?;
    let registered = registered_declaration::<D, A>(ctx, name)?;
    let info = Association::info(registered);
    if info.filtered || info.finder {
        return Err(not_writable::<D>(name));
    }
    Ok(registered)
}

// The input for a child or a join row, whose columns `keys` the operation sets.
fn checked_member<M: Dome>(
    ctx: &Context,
    keys: &[ColumnOf<M>],
    am: ActiveModelOf<M>,
    mode: WriteMode,
) -> Result<Checked<M>, RepoError> {
    for key in keys {
        if matches!(am.get(*key), ActiveValue::Set(_)) {
            return Err(RepoError::ManagedColumn(key.as_str().to_string()));
        }
    }
    Checked::new(ctx, am, mode)
}

async fn read_parent<D: Dome>(
    repo: &Repo<'_, D>,
    association: &dyn Association,
    id: &Key<D>,
) -> Result<ModelOf<D>, RepoError> {
    let (_, parent) = repo
        .open(
            Action::View,
            Some(association),
            id.clone(),
            DeletedRows::Without,
        )
        .await?;
    Ok(parent)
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

fn rows_of_parent<C: Dome>(
    ctx: &Context,
    fk: ColumnOf<C>,
    parent: &RowId,
) -> Result<Select<C::Entity>, RepoError> {
    let kept = not_deleted::<C::Entity>(ctx.registry().registered_meta::<C>()?)?;
    let mut select = C::Entity::find().filter(fk.eq(Value::from(parent)));
    if let Some(kept) = kept {
        select = select.filter(kept);
    }
    Ok(select)
}

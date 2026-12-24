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

use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, Select, Value};

use super::RepoError;
use crate::association::{Association, registered_declaration};
use crate::context::Context;
use crate::dome::Dome;
use crate::key::RowId;
use crate::meta::not_deleted;
use crate::row::ColumnOf;

fn not_writable<D: Dome>(name: &str) -> RepoError {
    RepoError::custom(format!(
        "{}: association {name} has a filter or a finder and cannot be written",
        <D as Dome>::dome_name()
    ))
}

async fn writable<'c, D: Dome, A: Association>(
    ctx: &'c Context,
    name: &str,
) -> Result<&'c A, RepoError> {
    let registered = registered_declaration::<D, A>(ctx, name)?;
    let info = Association::info(registered);
    if info.filtered || info.finder {
        return Err(not_writable::<D>(name));
    }
    if !Association::usable(registered, ctx).await? {
        return Err(RepoError::Forbidden);
    }
    Ok(registered)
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

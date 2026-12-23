//! Association operations on one parent row, from `Repo::has_many`, `has_one`,
//! `belongs_to` and `belongs_to_many`. Saving a row never writes its associations; the caller
//! picks each operation.
//!
//! A hasMany, hasOne or many-to-many operation runs in its own transaction, or joins the one it is
//! called in. It needs only the parent's View: `can(View)`, and the parent row within
//! `row_access(View)`, soft delete and `before_find`, locked as an UPDATE of it locks it so that it
//! is not deleted meanwhile. The parent's Edit permission, save hooks and observers are not
//! involved, and the parent is not written. The children and join rows are written through their
//! own Dome. A belongsTo operation updates the row that holds the foreign key, like
//! `Repo::update`.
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
mod has_many;
mod has_one;
mod many_to_many;

pub use belongs_to::BelongsToHandle;
pub use has_many::HasManyHandle;
pub use has_one::HasOneHandle;
pub use many_to_many::ManyToManyHandle;

use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QuerySelect, Select, Value};

use super::guard::authorize;
use super::{Repo, RepoError, update_lock};
use crate::association::util::ColumnOf;
use crate::association::{Association, RelationInfo, resolve};
use crate::context::Context;
use crate::dome::{Dome, DomeEntity};
use crate::key::{Key, RowId};
use crate::meta::not_deleted;
use crate::policy::Action;

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    // Checks and locks the parent row of one association operation.
    async fn read_parent(&self, id: Key<D>) -> Result<E::Model, RepoError> {
        let ctx = self.context();
        let guard = authorize::<D>(ctx, Action::View).await?;
        let condition = self.row_condition(&guard, Action::View, true).await?;
        let mut select = E::find_by_id(id).filter(condition);
        let conn = ctx.repo_conn().await?;
        if let Some(lock) = update_lock(conn.get_database_backend()) {
            select = select.lock(lock);
        }
        select.one(&conn).await?.ok_or(RepoError::NotFound)
    }
}

fn not_writable<D: Dome>(name: &str) -> RepoError {
    RepoError::custom(format!(
        "{}: association {name} has a filter or a finder and cannot be written",
        <D as Dome>::dome_name()
    ))
}

async fn writable<'c, D: Dome, A: Association>(
    ctx: &'c Context,
    name: &str,
) -> Result<(&'c A, RelationInfo), RepoError> {
    let registered = resolve::<D, A>(ctx, name)?;
    let info = Association::info(registered);
    if info.filtered || info.finder {
        return Err(not_writable::<D>(name));
    }
    if !Association::usable(registered, ctx).await? {
        return Err(RepoError::Forbidden);
    }
    Ok((registered, info))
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

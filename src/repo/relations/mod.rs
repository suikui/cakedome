//! Association operations on one parent row, from `RepoHandle::has_many`, `has_one`,
//! `belongs_to` and `belongs_to_many`. Saving a row never writes its associations; the caller
//! picks each operation.
//!
//! A hasMany, hasOne or many-to-many operation runs in its own transaction (a savepoint inside
//! one). It needs only the parent's View: `can(View)`, and the parent row within
//! `row_access(View)`, soft delete and `before_find`, locked with `SELECT … FOR UPDATE`. The
//! parent's Edit permission, save hooks and observers are not involved, and the parent is not
//! written. The children and join rows are written through their own Repo. A belongsTo operation
//! updates the row that holds the foreign key, like `RepoHandle::update`.
//!
//! To run several operations as one, or to change the parent as well, begin a transaction and
//! call them on its Repo:
//!
//! ```text
//! let tx = ctx.begin().await?;
//! let orders = tx.repo::<OrdersRepo>();
//! orders.has_many(OrdersRepo::ITEMS, 42).update(11, changes).await?;
//! orders.belongs_to_many(OrdersRepo::TAGS, 42).sync(vec![5, 8]).await?;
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

use sea_orm::{ColumnTrait, DbErr, EntityTrait, QueryFilter, QuerySelect, Select, Value};

use super::guard::{authorize, base_condition, registered};
use super::{Repo, RepoEntity, RepoError, RepoHandle};
use crate::association::util::ColumnOf;
use crate::association::{Association, RelationInfo, resolve};
use crate::context::{Context, Transaction};
use crate::key::{Key, RowId};
use crate::marshal::FieldErrors;
use crate::meta::soft_delete_column;
use crate::policy::Action;

impl<'c, R, E> RepoHandle<'c, R>
where
    R: Repo<Entity = E>,
    E: RepoEntity,
{
    // Opens the transaction of one association operation and locks the parent `id` in it. A
    // failed check rolls the transaction back.
    async fn lock_parent(&self, id: Key<R>) -> Result<(Transaction, E::Model), RepoError> {
        registered::<R>(self.context())?;
        let tx = self.context().begin_write().await?;
        let parent = self.with_context(&tx).read_parent(id).await;
        match parent {
            Ok(parent) => Ok((tx, parent)),
            Err(e) => tx.finish(Err(e)).await,
        }
    }

    async fn read_parent(&self, id: Key<R>) -> Result<E::Model, RepoError> {
        let ctx = self.context();
        let guard = authorize::<R>(ctx, Action::View).await?;
        let scope = base_condition(ctx, &guard, Action::View).await?;
        let found = self
            .before_find_condition(ctx, &guard.repo, Action::View)
            .await?;
        E::find_by_id(id)
            .filter(scope)
            .filter(found)
            .lock_exclusive()
            .one(ctx.repo_conn().await?.db())
            .await?
            .ok_or(RepoError::NotFound)
    }
}

fn not_writable<R: Repo>(name: &str) -> RepoError {
    RepoError::Db(DbErr::Custom(format!(
        "{}: association {name} has a filter or a finder and cannot be written",
        <R as Repo>::repo_name()
    )))
}

async fn writable<'c, R: Repo, D: Association>(
    ctx: &'c Context,
    name: &str,
) -> Result<(&'c D, RelationInfo), RepoError> {
    let registered = resolve::<R, D>(ctx, name)?;
    let info = Association::info(registered);
    if info.filtered || info.finder {
        return Err(not_writable::<R>(name));
    }
    if !Association::usable(registered, ctx).await? {
        return Err(RepoError::Forbidden);
    }
    Ok((registered, info))
}

fn set_changed(repo: &str, name: &str, what: &str) -> RepoError {
    RepoError::Db(DbErr::Custom(format!("{repo}: association {name}: {what}")))
}

fn rows_of_parent<C: Repo>(
    ctx: &Context,
    fk: ColumnOf<C>,
    parent: &RowId,
) -> Result<Select<C::Entity>, RepoError> {
    let soft = soft_delete_column::<C::Entity>(ctx.registry().registered_meta::<C>()?)?;
    let mut select = C::Entity::find().filter(fk.eq(Value::from(parent)));
    if let Some(flag) = soft {
        select = select.filter(flag.eq(true));
    }
    Ok(select.lock_exclusive())
}

fn validation(errors: FieldErrors) -> Result<(), RepoError> {
    if errors.is_empty() {
        Ok(())
    } else {
        Err(RepoError::Validation(errors))
    }
}

//! hasMany operations: `insert`, `update`, `delete` and `nullify` of one child, and `delete_all`.
//! Children left out of an operation are kept as they are.

use std::collections::{HashMap, HashSet};

use sea_orm::{ActiveModelTrait, ActiveValue, ColumnTrait, EntityTrait, IdenStatic, Value};

use super::{rows_of_parent, writable};
use crate::association::util::{
    ActiveModelOf, ColumnOf, ModelOf, check_key, left_the_association, require_parent, row_id_of,
};
use crate::association::{Arity, HasManyOf, HasOf, primary_column, row_key};
use crate::context::Context;
use crate::dome::{Dome, DomeEntity};
use crate::key::{Key, RowId, RowKey};
use crate::marshal::FieldErrors;
use crate::repo::{Repo, RepoError};

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    /// Returns the hasMany operations of `association` on the row `parent_id`.
    ///
    /// Each operation runs in its own transaction and rolls back on `Err`. Inside a transaction it
    /// joins it, and after an `Err` that transaction can only be rolled back (see
    /// `Context::begin`). It first checks the parent's `can(View)` (`Forbidden`) and locks the parent
    /// row within `row_access(View)`, soft delete and `before_find` (`NotFound` if missing) as an
    /// UPDATE of it does (`FOR NO KEY UPDATE` on PostgreSQL, `FOR UPDATE` on MySQL). The parent's
    /// Edit permission, save hooks and observers are not involved and the parent is not written; to
    /// change it as well, call `update`, `save_if` or `touch` in the same transaction. Values passed
    /// with `option` reach the read of the parent.
    ///
    /// The lock holds until the transaction ends. An operation on the same parent and a delete of
    /// the parent wait for it. SQLite has no row lock, but there too they wait for another
    /// connection that is writing, except in a transaction from `Context::begin`: a write that
    /// races another connection then fails with `Db` (`database is locked`).
    ///
    /// A child or join row saved directly, such as with `Repo::save`, does not wait for it. Put a
    /// unique index on the foreign key of a hasOne and on the two keys of a many-to-many: the
    /// second of two rows saved at the same time is then `Duplicate`.
    ///
    /// On MySQL, an operation in a transaction that has already read something sees the children
    /// and join rows as they were at that first read, unless the transaction is READ COMMITTED.
    /// There, two transactions that each `save` a child and then run an operation on the same
    /// parent can also deadlock. Read the parent with `lock_exclusive` first to avoid that.
    ///
    /// ```text
    /// let tx = ctx.begin().await?;
    /// let orders = tx.repo::<OrdersDome>();
    /// orders.has_many(OrdersDome::ITEMS, 42).update(11, changes).await?;
    /// orders.belongs_to_many(OrdersDome::TAGS, 42).sync(vec![5, 8]).await?;
    /// tx.commit().await?;
    /// ```
    pub fn has_many<C: Dome, K: RowKey>(
        &self,
        association: HasManyOf<D, C, K>,
        parent_id: Key<D>,
    ) -> HasManyHandle<'c, D, C, K> {
        HasManyHandle {
            handle: self.with_context(self.context()),
            association,
            parent_id,
        }
    }
}

/// The hasMany operations of one association on one parent row, from `Repo::has_many`.
///
/// The declaration must match the registered one and have no `filter` or `finder`: such a
/// declaration is read-only, and every operation returns a `Db` error before writing. The
/// association must be `usable` (`Forbidden`). Children are read and written through the child
/// Dome, so its permissions, validation, hooks and observers apply; the foreign key is set from
/// the parent and a `Set` one is a `ManagedColumn`.
///
/// Current children have the parent's value in the foreign key, are not soft-deleted and are within
/// the child Dome's `row_access(View)` and `before_find`. A child of another parent is
/// `NotFound`.
pub struct HasManyHandle<'c, D: Dome, C: Dome, K: RowKey> {
    handle: Repo<'c, D>,
    association: HasManyOf<D, C, K>,
    parent_id: Key<D>,
}

impl<'c, D, E, C, K> HasManyHandle<'c, D, C, K>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
    C: Dome,
    K: RowKey,
{
    /// Inserts one child with the parent's value in the foreign key and returns it.
    ///
    /// A NULL parent `binding_key` value is `invalid` under `name`. Validation error keys of the
    /// child have no prefix.
    pub async fn insert(
        &self,
        am: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        self.run(async |children| children.insert(am).await).await
    }

    /// Updates the current child `id` and returns it.
    ///
    /// Every column set in `changes` is checked against the child Dome's column permissions, even
    /// one equal to the current row (`Forbidden`). Then values equal to the current row are left
    /// out: if none differ, nothing is written, no hook or observer runs and the current row is
    /// returned.
    ///
    /// A `Set` foreign key, or a primary key other than `id`, is a `ManagedColumn`. A child that is
    /// not current is `NotFound`. Validation error keys have no prefix.
    pub async fn update(
        &self,
        id: Key<C>,
        changes: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        self.run(async |children| children.update(id, changes).await)
            .await
    }

    /// Deletes the current child `id` like the child Dome's `Repo::delete`, soft or hard as its
    /// lifecycle says. Any other id is `NotFound`.
    pub async fn delete(&self, id: Key<C>) -> Result<(), RepoError> {
        self.run(async |children| children.delete(id).await).await
    }

    /// Deletes every current child in primary key order, each like `delete`.
    ///
    /// A child hidden by the child Dome's `row_access(View)` or `before_find` makes it `Forbidden`
    /// before anything is deleted. The children are those of the start: if a hook of an earlier
    /// child or another transaction moves a later one away from the parent, it is a `Db` error, and
    /// if it deletes one, it is `NotFound`. Children they add are kept.
    pub async fn delete_all(&self) -> Result<(), RepoError> {
        self.run(async |children| children.delete_all().await).await
    }

    /// Sets the foreign key of the current child `id` to NULL through the child Dome's
    /// `Repo::update` and keeps the row, so its Edit permission and column permissions apply. Any
    /// other id is `NotFound`.
    ///
    /// A foreign key that is not nullable is `required` under `name`; the child is not deleted
    /// instead. If `before_save` sets the foreign key to another value or leaves it `NotSet`, the
    /// save goes on and its result is the app's responsibility.
    pub async fn nullify(&self, id: Key<C>) -> Result<(), RepoError> {
        self.run(async |children| children.release(id).await).await
    }

    async fn run<R>(
        &self,
        op: impl AsyncFnOnce(Children<'_, C>) -> Result<R, RepoError>,
    ) -> Result<R, RepoError> {
        run_on_children(&self.handle, self.association, &self.parent_id, op).await
    }
}

// Runs `op` on the registered declaration of a hasMany or hasOne in the transaction that locks the
// parent.
pub(super) async fn run_on_children<D: Dome, C: Dome, K: RowKey, A: Arity, R>(
    handle: &Repo<'_, D>,
    association: HasOf<D, C, K, A>,
    parent_id: &Key<D>,
    op: impl AsyncFnOnce(Children<'_, C>) -> Result<R, RepoError>,
) -> Result<R, RepoError> {
    handle
        .write(async |repo| {
            let parent = repo.read_parent(parent_id.clone()).await?;
            op(Children::open(repo.context(), association, &parent).await?).await
        })
        .await
}

// The registered declaration of a hasMany or hasOne, with the parent's value of its binding
// column.
pub(super) struct Children<'a, C: Dome> {
    pub(super) ctx: &'a Context,
    pub(super) dome: &'static str,
    pub(super) name: &'static str,
    binding: &'static str,
    fk: ColumnOf<C>,
    pub(super) pk: ColumnOf<C>,
    pub(super) parent: Option<RowId>,
}

impl<'a, C: Dome> Children<'a, C> {
    pub(super) async fn open<D: Dome, K: RowKey, A: Arity>(
        ctx: &'a Context,
        association: HasOf<D, C, K, A>,
        parent: &ModelOf<D>,
    ) -> Result<Self, RepoError> {
        let name = association.name();
        let (registered, _) = writable::<D, HasOf<D, C, K, A>>(ctx, name).await?;
        Ok(Self {
            ctx,
            dome: <D as Dome>::dome_name(),
            name,
            binding: registered.binding_column().as_str(),
            fk: registered.foreign_key(),
            pk: primary_column::<C>(),
            parent: row_id_of(parent, registered.binding_column()),
        })
    }

    pub(super) fn handle(&self) -> Repo<'a, C> {
        self.ctx.repo::<C>()
    }

    pub(super) fn require_parent(
        &self,
        has_input: bool,
        errors: &mut FieldErrors,
    ) -> Option<RowId> {
        require_parent(
            self.ctx.registry().messages(),
            self.parent.clone(),
            self.name,
            self.binding,
            has_input,
            errors,
        )
    }

    async fn insert(&self, am: ActiveModelOf<C>) -> Result<ModelOf<C>, RepoError> {
        let mut errors = FieldErrors::default();
        let Some(parent) = self.require_parent(true, &mut errors) else {
            return Err(RepoError::Validation(errors));
        };
        self.check_foreign_key(&am)?;
        self.add(&parent, am).await
    }

    pub(super) async fn update(
        &self,
        id: Key<C>,
        mut changes: ActiveModelOf<C>,
    ) -> Result<ModelOf<C>, RepoError> {
        self.check_foreign_key(&changes)?;
        let key: Value = id.clone().into();
        check_key::<C>(&changes, &key)?;
        if self.current_one(&id).await?.is_none() {
            return Err(RepoError::NotFound);
        }
        changes.try_set(self.pk, key)?;
        self.handle().update_child_row(changes).await
    }

    pub(super) async fn delete(&self, id: Key<C>) -> Result<(), RepoError> {
        if self.current_one(&id).await?.is_none() {
            return Err(RepoError::NotFound);
        }
        self.handle().remove_without_transaction(id, false).await
    }

    async fn delete_all(&self) -> Result<(), RepoError> {
        let Some(parent) = self.parent.clone() else {
            return Ok(());
        };
        let mut ids: Vec<Key<C>> = self.whole_set(&parent).await?.into_keys().collect();
        if ids.is_empty() {
            return Ok(());
        }
        ids.sort();
        let child = self.handle();
        let member = [(self.fk, parent)];
        for id in ids {
            child
                .remove_member_without_transaction(id, &member, || {
                    left_the_association(self.dome, self.name)
                })
                .await?;
        }
        Ok(())
    }

    pub(super) async fn release(&self, id: Key<C>) -> Result<(), RepoError> {
        if self.current_one(&id).await?.is_none() {
            return Err(RepoError::NotFound);
        }
        self.nullify(id).await
    }

    pub(super) fn check_foreign_key(&self, am: &ActiveModelOf<C>) -> Result<(), RepoError> {
        if matches!(am.get(self.fk), ActiveValue::Set(_)) {
            return Err(RepoError::ManagedColumn(self.fk.as_str().to_string()));
        }
        Ok(())
    }

    // Inserts `am` as a child of `parent`, even if its primary key is set.
    pub(super) async fn add(
        &self,
        parent: &RowId,
        mut am: ActiveModelOf<C>,
    ) -> Result<ModelOf<C>, RepoError> {
        am.try_set(self.fk, Value::from(parent))?;
        self.handle().save_row(am, None, true).await
    }

    // The children within the child Dome's `row_access(View)` and `before_find`. `only` narrows
    // them to the given keys and locks them, as they are about to be written. A list is not
    // locked: where MySQL finds no row it locks the gap, and the first children of two parents
    // would deadlock.
    pub(super) async fn current(
        &self,
        parent: &RowId,
        only: Option<&[Key<C>]>,
    ) -> Result<HashMap<Key<C>, ModelOf<C>>, RepoError> {
        let mut find = self
            .handle()
            .find()
            .for_association()
            .filter(self.fk.eq(Value::from(parent)));
        if let Some(ids) = only {
            find = find
                .filter(self.pk.is_in(ids.iter().cloned()))
                .lock_exclusive();
        }
        Ok(find
            .all()
            .await?
            .into_iter()
            .filter_map(|model| Some((row_key::<C>(&model)?, model)))
            .collect())
    }

    async fn current_one(&self, id: &Key<C>) -> Result<Option<ModelOf<C>>, RepoError> {
        let Some(parent) = &self.parent else {
            return Ok(None);
        };
        Ok(self
            .current(parent, Some(std::slice::from_ref(id)))
            .await?
            .remove(id))
    }

    // Every child of the parent, read from the table itself so that neither the child Dome's
    // `row_access` nor its `before_find` leaves one out.
    pub(super) async fn all(&self, parent: &RowId) -> Result<HashSet<Key<C>>, RepoError> {
        let rows = rows_of_parent::<C>(self.ctx, self.fk, parent)?
            .all(&self.ctx.repo_conn().await?)
            .await?;
        Ok(rows.iter().filter_map(row_key::<C>).collect())
    }

    // The current children, if every child of the parent is one. Otherwise `Forbidden`, without
    // telling which or how many are hidden. A child committed between the two reads is only among
    // the current ones, and is not a hidden one.
    async fn whole_set(&self, parent: &RowId) -> Result<HashMap<Key<C>, ModelOf<C>>, RepoError> {
        let all = self.all(parent).await?;
        let current = self.current(parent, None).await?;
        if !all.iter().all(|id| current.contains_key(id)) {
            return Err(RepoError::Forbidden);
        }
        Ok(current)
    }

    async fn nullify(&self, id: Key<C>) -> Result<(), RepoError> {
        if !self.fk.def().is_null() {
            return Err(RepoError::invalid(
                self.ctx.registry().messages(),
                self.name,
                "required",
            ));
        }
        let parent = self.parent.as_ref().ok_or(RepoError::NotFound)?;
        let mut am = <ActiveModelOf<C> as ActiveModelTrait>::default();
        am.try_set(self.pk, id.into())?;
        am.try_set(self.fk, Value::from(parent).as_null())?;
        self.handle().save_row(am, None, false).await?;
        Ok(())
    }
}

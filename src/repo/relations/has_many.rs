//! hasMany operations: `insert`, `update`, `delete` and `nullify` of one child, and `delete_all`.
//! Children left out of an operation are kept as they are.

use std::collections::{HashMap, HashSet};

use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, EntityTrait, IdenStatic, ModelTrait, QueryFilter,
    Value,
};

use super::{rows_of_parent, set_changed, writable};
use crate::association::util::{
    ColumnOf, ModelOf, left_the_association, require_parent, row_id_of, strip_same_values,
};
use crate::association::{Arity, HasManyOf, HasOf, primary_column, row_key};
use crate::context::Context;
use crate::dome::Dome;
use crate::key::{Key, RowId, RowKey};
use crate::marshal::FieldErrors;
use crate::repo::{Repo, RepoEntity, RepoError};

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: RepoEntity,
{
    /// Returns the hasMany operations of `association` on the row `parent_id`.
    ///
    /// Each operation runs in its own transaction (a savepoint inside one) and rolls back on
    /// `Err`. It first checks the parent's `can(View)` (`Forbidden`, or `Unauthenticated` if not
    /// logged in) and locks the parent row within `row_access(View)`, soft delete and
    /// `before_find` with `SELECT … FOR UPDATE` (`NotFound` if missing). The parent's Edit
    /// permission, save hooks and observers are not involved and the parent is not written; to
    /// change it as well, call `update`, `save_if` or `touch` in the same transaction. Values
    /// passed with `option` reach the read of the parent.
    ///
    /// On MySQL and PostgreSQL an operation on the same parent waits for the transaction of the
    /// first to end. SQLite has no row lock: a write that races another connection fails with `Db`
    /// (`database is locked`).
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
    E: RepoEntity,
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
        let (tx, parent) = self.handle.lock_parent(self.parent_id.clone()).await?;
        let result = async {
            Children::open(&tx, self.association, &parent)
                .await?
                .insert(am)
                .await
        }
        .await;
        tx.finish(result).await
    }

    /// Updates the current child `id` and returns it, writing only values that differ from the
    /// current row (no write and the current row if none do).
    ///
    /// A `Set` foreign key, or a primary key other than `id`, is a `ManagedColumn`. A child that is
    /// not current is `NotFound`. Validation error keys have no prefix.
    pub async fn update(
        &self,
        id: Key<C>,
        changes: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let (tx, parent) = self.handle.lock_parent(self.parent_id.clone()).await?;
        let result = async {
            Children::open(&tx, self.association, &parent)
                .await?
                .update(id, changes)
                .await
        }
        .await;
        tx.finish(result).await
    }

    /// Deletes the current child `id` like the child Dome's `Repo::delete`, soft or hard as its
    /// lifecycle says. Any other id is `NotFound`.
    pub async fn delete(&self, id: Key<C>) -> Result<(), RepoError> {
        let (tx, parent) = self.handle.lock_parent(self.parent_id.clone()).await?;
        let result = async {
            Children::open(&tx, self.association, &parent)
                .await?
                .delete(id)
                .await
        }
        .await;
        tx.finish(result).await
    }

    /// Deletes every current child in primary key order, each like `delete`.
    ///
    /// A child hidden by the child Dome's `row_access(View)` or `before_find` makes it `Forbidden`
    /// before anything is deleted. If delete hooks add or move children, it is a `Db` error.
    pub async fn delete_all(&self) -> Result<(), RepoError> {
        let (tx, parent) = self.handle.lock_parent(self.parent_id.clone()).await?;
        let result = async {
            Children::open(&tx, self.association, &parent)
                .await?
                .delete_all()
                .await
        }
        .await;
        tx.finish(result).await
    }

    /// Sets the foreign key of the current child `id` to NULL through the child Dome's
    /// `Repo::update` and keeps the row, so its Edit permission and column permissions apply. Any
    /// other id is `NotFound`.
    ///
    /// A foreign key that is not nullable is `required` under `name`; the child is not deleted
    /// instead. If a hook keeps the foreign key, it is a `Db` error.
    pub async fn nullify(&self, id: Key<C>) -> Result<(), RepoError> {
        let (tx, parent) = self.handle.lock_parent(self.parent_id.clone()).await?;
        let result = async {
            Children::open(&tx, self.association, &parent)
                .await?
                .release(id)
                .await
        }
        .await;
        tx.finish(result).await
    }
}

// The registered declaration of a hasMany or hasOne, with the parent's value of its binding
// column.
pub(super) struct Children<'a, C: Dome> {
    pub(super) ctx: &'a Context,
    pub(super) dome: &'static str,
    pub(super) name: &'static str,
    binding_key: Option<&'static str>,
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
        let (registered, info) = writable::<D, HasOf<D, C, K, A>>(ctx, name).await?;
        Ok(Self {
            ctx,
            dome: <D as Dome>::dome_name(),
            name,
            binding_key: info.binding_key,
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
            self.binding_key,
            has_input,
            errors,
        )
    }

    async fn insert(
        &self,
        am: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let mut errors = FieldErrors::default();
        let Some(parent) = self.require_parent(true, &mut errors) else {
            return Err(RepoError::Validation(errors));
        };
        self.check_foreign_key(&am)?;
        self.add(&parent, am).await
    }

    async fn update(
        &self,
        id: Key<C>,
        mut changes: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        self.check_foreign_key(&changes)?;
        let key: Value = id.clone().into();
        if changes
            .get(self.pk)
            .into_value()
            .is_some_and(|value| value != key)
        {
            return Err(RepoError::ManagedColumn(self.pk.as_str().to_string()));
        }
        let now = self.current_one(&id).await?.ok_or(RepoError::NotFound)?;
        changes.try_set(self.pk, key)?;
        strip_same_values::<C>(&mut changes, &now);
        self.save_child(changes, &now).await
    }

    async fn delete(&self, id: Key<C>) -> Result<(), RepoError> {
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
        for id in ids {
            self.check_still_child(&parent, &id).await?;
            child.remove_without_transaction(id, false).await?;
        }
        // Delete hooks may have added or moved children.
        if !self.all(&parent).await?.is_empty() {
            return Err(set_changed(
                self.dome,
                self.name,
                "the rows changed while being deleted",
            ));
        }
        Ok(())
    }

    async fn release(&self, id: Key<C>) -> Result<(), RepoError> {
        if self.current_one(&id).await?.is_none() {
            return Err(RepoError::NotFound);
        }
        self.nullify(id).await
    }

    pub(super) fn check_foreign_key(
        &self,
        am: &<C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<(), RepoError> {
        if matches!(am.get(self.fk), ActiveValue::Set(_)) {
            return Err(RepoError::ManagedColumn(self.fk.as_str().to_string()));
        }
        Ok(())
    }

    // Inserts `am` as a child of `parent`, even if its primary key is set.
    pub(super) async fn add(
        &self,
        parent: &RowId,
        mut am: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let value = Value::from(parent);
        am.try_set(self.fk, value.clone())?;
        self.handle()
            .save_fixed_row(am, true, &[(self.fk, value)])
            .await
    }

    // Updates the current child `now`, keeping it a child of the parent.
    pub(super) async fn save_child(
        &self,
        changes: <C::Entity as EntityTrait>::ActiveModel,
        now: &ModelOf<C>,
    ) -> Result<ModelOf<C>, RepoError> {
        let fixed = [(self.fk, now.get(self.fk))];
        self.handle().save_fixed_row(changes, false, &fixed).await
    }

    // Read as the current children of a save, but locked, so that MySQL does not take them from
    // an older snapshot. `only` narrows them to the given keys.
    pub(super) async fn current(
        &self,
        parent: &RowId,
        only: Option<&[Key<C>]>,
    ) -> Result<HashMap<Key<C>, ModelOf<C>>, RepoError> {
        let mut find = self
            .handle()
            .find()
            .for_association()
            .filter(self.fk.eq(Value::from(parent)))
            .lock_exclusive();
        if let Some(ids) = only {
            find = find.filter(self.pk.is_in(ids.iter().cloned()));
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
    // `row_access` nor its `before_find` leaves one out. Locked like `current`.
    pub(super) async fn all(&self, parent: &RowId) -> Result<HashSet<Key<C>>, RepoError> {
        let rows = rows_of_parent::<C>(self.ctx, self.fk, parent)?
            .all(self.ctx.repo_conn().await?.db())
            .await?;
        Ok(rows.iter().filter_map(row_key::<C>).collect())
    }

    // Rows are written one by one from a list read first, and a hook of an earlier row may have
    // moved `id` to another parent: it must not be written then.
    async fn check_still_child(&self, parent: &RowId, id: &Key<C>) -> Result<(), RepoError> {
        let key: Value = id.clone().into();
        let found = rows_of_parent::<C>(self.ctx, self.fk, parent)?
            .filter(self.pk.eq(key))
            .one(self.ctx.repo_conn().await?.db())
            .await?;
        if found.is_none() {
            return Err(left_the_association(self.dome, self.name));
        }
        Ok(())
    }

    // The current children, if they are every child of the parent. Otherwise `Forbidden`, without
    // telling which or how many are hidden.
    async fn whole_set(&self, parent: &RowId) -> Result<HashMap<Key<C>, ModelOf<C>>, RepoError> {
        let all = self.all(parent).await?;
        let current = self.current(parent, None).await?;
        if all.len() != current.len() || !current.keys().all(|id| all.contains(id)) {
            return Err(RepoError::Forbidden);
        }
        Ok(current)
    }

    pub(super) async fn nullify(&self, id: Key<C>) -> Result<(), RepoError> {
        if !self.fk.def().is_null() {
            let mut errors = FieldErrors::default();
            errors.add(
                self.name,
                "required",
                &self.ctx.registry().messages().text("required", &[]),
            );
            return Err(RepoError::Validation(errors));
        }
        let parent = self.parent.as_ref().ok_or(RepoError::NotFound)?;
        self.check_still_child(parent, &id).await?;
        let mut am = <<C::Entity as EntityTrait>::ActiveModel as ActiveModelTrait>::default();
        am.try_set(self.pk, id.into())?;
        am.try_set(self.fk, Value::from(parent).as_null())?;
        let row = self.handle().save_row(am, None, false).await?;
        if row_id_of(&row, self.fk).is_some() {
            return Err(set_changed(
                self.dome,
                self.name,
                "the foreign key was not cleared",
            ));
        }
        Ok(())
    }
}

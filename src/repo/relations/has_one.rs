//! hasOne operations: `insert`, `update`, `delete` and `nullify` of the one current row.

use sea_orm::{ActiveModelTrait, DbErr, EntityTrait, IdenStatic, Value};

use super::has_many::Children;
use super::validation;
use crate::association::util::{ModelOf, strip_same_values};
use crate::association::{HasOneOf, row_key};
use crate::dome::Dome;
use crate::key::{Key, RowId, RowKey};
use crate::marshal::FieldErrors;
use crate::repo::{Repo, RepoEntity, RepoError};

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: RepoEntity,
{
    /// Returns the hasOne operations of `association` on the row `parent_id`.
    ///
    /// Each operation checks and locks the parent like those of `has_many`, in its own transaction
    /// (a savepoint inside one): the parent needs only `can(View)` and `row_access(View)`, and is
    /// not written.
    pub fn has_one<C: Dome, K: RowKey>(
        &self,
        association: HasOneOf<D, C, K>,
        parent_id: Key<D>,
    ) -> HasOneHandle<'c, D, C, K> {
        HasOneHandle {
            handle: self.with_context(self.context()),
            association,
            parent_id,
        }
    }
}

/// The hasOne operations of one association on one parent row, from `Repo::has_one`.
///
/// The declaration must match the registered one and have no `filter` or `finder`: such a
/// declaration is read-only, and every operation returns a `Db` error before writing. The
/// association must be `usable` (`Forbidden`). The row is read and written through the child
/// Dome, so its permissions, validation, hooks and observers apply; the foreign key is set from
/// the parent and a `Set` one is a `ManagedColumn`. Validation errors of the row are under
/// `name`.
///
/// Every operation first tells the current row: the row with the parent's value in the foreign
/// key that is not soft-deleted, read from the table itself. More than one such row is a `Db`
/// error. A row hidden by the child Dome's `row_access(View)` or `before_find` makes the operation
/// `Forbidden`.
pub struct HasOneHandle<'c, D: Dome, C: Dome, K: RowKey> {
    handle: Repo<'c, D>,
    association: HasOneOf<D, C, K>,
    parent_id: Key<D>,
}

impl<'c, D, E, C, K> HasOneHandle<'c, D, C, K>
where
    D: Dome<Entity = E>,
    E: RepoEntity,
    C: Dome,
    K: RowKey,
{
    /// Inserts the row with the parent's value in the foreign key and returns it.
    ///
    /// A current row is `duplicate` under `name`, and a NULL parent `binding_key` value is
    /// `invalid` under `name`.
    pub async fn insert(
        &self,
        am: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let (tx, parent) = self.handle.lock_parent(self.parent_id.clone()).await?;
        let result = async {
            Children::open(&tx, self.association, &parent)
                .await?
                .insert_one(am)
                .await
        }
        .await;
        tx.finish(result).await
    }

    /// Updates the current row and returns it, writing only values that differ from it (no write
    /// and the current row if none do).
    ///
    /// Without a current row it is `NotFound`; a primary key other than the current row's is a
    /// `ManagedColumn`.
    pub async fn update(
        &self,
        changes: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let (tx, parent) = self.handle.lock_parent(self.parent_id.clone()).await?;
        let result = async {
            Children::open(&tx, self.association, &parent)
                .await?
                .update_one(changes)
                .await
        }
        .await;
        tx.finish(result).await
    }

    /// Deletes the current row like the child Dome's `Repo::delete`, soft or hard as its lifecycle
    /// says. Without a current row it is `NotFound`.
    pub async fn delete(&self) -> Result<(), RepoError> {
        let (tx, parent) = self.handle.lock_parent(self.parent_id.clone()).await?;
        let result = async {
            let children = Children::open(&tx, self.association, &parent).await?;
            let id = children.require_current().await?;
            children
                .handle()
                .remove_without_transaction(id, false)
                .await
        }
        .await;
        tx.finish(result).await
    }

    /// Sets the foreign key of the current row to NULL through the child Dome's `Repo::update` and
    /// keeps the row, so its Edit permission and column permissions apply. Without a current row
    /// it is `NotFound`.
    ///
    /// A foreign key that is not nullable is `required` under `name`; the row is not deleted
    /// instead. If a hook keeps the foreign key, it is a `Db` error.
    pub async fn nullify(&self) -> Result<(), RepoError> {
        let (tx, parent) = self.handle.lock_parent(self.parent_id.clone()).await?;
        let result = async {
            let children = Children::open(&tx, self.association, &parent).await?;
            let id = children.require_current().await?;
            children.nullify(id).await
        }
        .await;
        tx.finish(result).await
    }
}

impl<C: Dome> Children<'_, C> {
    // The one current row of a hasOne. It must be every row the association has, so a hidden row
    // is `Forbidden` without telling whether one is hidden.
    async fn the_one(&self, parent: &RowId) -> Result<Option<ModelOf<C>>, RepoError> {
        let all = self.all(parent).await?;
        if all.len() > 1 {
            return Err(RepoError::Db(DbErr::Custom(format!(
                "{}: association {} has more than one row for the parent",
                self.dome, self.name
            ))));
        }
        let current = self.current(parent, None).await?;
        if current.len() != all.len() || !current.keys().all(|id| all.contains(id)) {
            return Err(RepoError::Forbidden);
        }
        Ok(current.into_values().next())
    }

    async fn require_current(&self) -> Result<Key<C>, RepoError> {
        let parent = self.parent.clone().ok_or(RepoError::NotFound)?;
        let now = self.the_one(&parent).await?.ok_or(RepoError::NotFound)?;
        let id = row_key::<C>(&now)
            .ok_or_else(|| DbErr::Custom("the current row has no id".to_string()))?;
        Ok(id)
    }

    async fn insert_one(
        &self,
        am: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        self.check_foreign_key(&am)?;
        let mut errors = FieldErrors::default();
        let Some(parent) = self.require_parent(true, &mut errors) else {
            return Err(RepoError::Validation(errors));
        };
        if self.the_one(&parent).await?.is_some() {
            let messages = self.ctx.registry().messages();
            errors.add(self.name, "duplicate", &messages.text("duplicate", &[]));
            validation(errors)?;
        }
        let result = self.add(&parent, am).await;
        self.under_name(result)
    }

    async fn update_one(
        &self,
        mut changes: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        self.check_foreign_key(&changes)?;
        let Some(parent) = self.parent.clone() else {
            return Err(RepoError::NotFound);
        };
        let now = self.the_one(&parent).await?.ok_or(RepoError::NotFound)?;
        let id = row_key::<C>(&now)
            .ok_or_else(|| DbErr::Custom("the current row has no id".to_string()))?;
        let key: Value = id.into();
        if changes
            .get(self.pk)
            .into_value()
            .is_some_and(|value| value != key)
        {
            return Err(RepoError::ManagedColumn(self.pk.as_str().to_string()));
        }
        changes.try_set(self.pk, key)?;
        strip_same_values::<C>(&mut changes, &now);
        let result = self.save_child(changes, &now).await;
        self.under_name(result)
    }

    fn under_name<T>(&self, result: Result<T, RepoError>) -> Result<T, RepoError> {
        result.map_err(|e| match e {
            RepoError::Validation(errors) => {
                let mut named = FieldErrors::default();
                named.merge_prefixed(self.name, errors);
                RepoError::Validation(named)
            }
            e => e,
        })
    }
}

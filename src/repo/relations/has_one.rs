//! hasOne operations on the parent of a `RelationEdit`: `current`, `insert`, `update`, `set`,
//! `delete` and `nullify` of the one current row.

use std::collections::HashMap;

use sea_orm::sea_query::IntoCondition;
use sea_orm::{ActiveModelTrait, Condition, DbErr, EntityTrait, IdenStatic, Value};

use super::has_many::{Child, Children, ErrorPath};
use super::{RelationEdit, validation};
use crate::association::util::ModelOf;
use crate::association::{HasOneOf, row_key};
use crate::key::{Key, RowId, RowKey};
use crate::marshal::FieldErrors;
use crate::repo::{GuardedRepo, RepoEntity, RepoError, RepoHandle};

impl<'c, R, E> RepoHandle<'c, R>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
{
    /// Returns the hasOne operations of `association` on the row `parent_id`.
    ///
    /// Each operation runs in its own edit: `edit_relations(parent_id)`, the operation of
    /// `HasOneEdit`, then `finish`, or a rollback and the operation's error. The handle can run any
    /// number of operations; `unchecked` and `option` carry over to the edits.
    pub fn has_one<C: GuardedRepo, K: RowKey>(
        &self,
        association: HasOneOf<R, C, K>,
        parent_id: Key<R>,
    ) -> HasOneHandle<'c, R, C, K> {
        HasOneHandle {
            handle: self.with_context(self.context()),
            association,
            parent_id,
            condition: None,
        }
    }
}

/// The hasOne operations of one association on the parent of a `RelationEdit`.
///
/// The declaration must match the registered one and have no `filter` or `finder`: such a
/// declaration is read-only, and every operation returns a `Db` error before writing. Without
/// `unchecked`, the association must be `usable` (`Forbidden`). The row is read and written
/// through the child Repo, so its Policy, validation, hooks and observers apply; the foreign key
/// is set from the parent and a `Set` one is a `ManagedColumn`. Validation errors of the row are
/// under `name`. Any `Err` makes the edit's `finish` fail.
///
/// Every operation first tells the current row: the row with the parent's value in the foreign
/// key that is not soft-deleted, read from the table itself. More than one such row is a `Db`
/// error. A row hidden by the child Repo's View scope or `before_find` makes the operation
/// `Forbidden`, also `unchecked`. In an edit from `insert_relations` only `current`, `insert` and
/// `set` that adds the row are allowed (`Forbidden` otherwise).
pub struct HasOneEdit<'e, R: GuardedRepo, C: GuardedRepo, K: RowKey> {
    edit: &'e mut RelationEdit<R>,
    association: HasOneOf<R, C, K>,
}

impl<'e, R, E, C, K> HasOneEdit<'e, R, C, K>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
    C: GuardedRepo,
    K: RowKey,
{
    pub(super) fn new(edit: &'e mut RelationEdit<R>, association: HasOneOf<R, C, K>) -> Self {
        Self { edit, association }
    }

    /// Returns the current row, or `None` if there is none. Writes nothing.
    pub async fn current(&mut self) -> Result<Option<ModelOf<C>>, RepoError> {
        let result = self.current_row().await;
        self.edit.record(result)
    }

    /// Inserts the row with the parent's value in the foreign key and returns it.
    ///
    /// A current row is `duplicate` under `name`, and a NULL parent `binding_key` value is
    /// `invalid` under `name`.
    pub async fn insert(
        &mut self,
        am: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let result = self.insert_row(am).await;
        self.edit.record(result)
    }

    /// Updates the current row and returns it, writing only values that differ from it (no write
    /// and the current row if none do).
    ///
    /// Without a current row it is `NotFound`; a primary key other than the current row's is a
    /// `ManagedColumn`.
    pub async fn update(
        &mut self,
        changes: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let result = self.update_row(changes).await;
        self.edit.record(result)
    }

    /// Updates the current row with the `Set` columns of `am` like `update`, or inserts `am` like
    /// `insert` if there is no current row, and returns the row.
    ///
    /// With a primary key, `am` must be the current row (`NotFound` otherwise) and is updated.
    pub async fn set(
        &mut self,
        am: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let result = self.set_row(am).await;
        self.edit.record(result)
    }

    /// Deletes the current row like the child Repo's `delete`, soft or hard as its lifecycle says.
    /// Without a current row it is `NotFound`.
    pub async fn delete(&mut self) -> Result<(), RepoError> {
        let result = self.delete_row().await;
        self.edit.record(result)
    }

    /// Sets the foreign key of the current row to NULL through the child Repo's update and keeps
    /// the row, so its Edit policy and column permissions apply. Without a current row it is
    /// `NotFound`.
    ///
    /// A foreign key that is not nullable is `required` under `name`; the row is not deleted
    /// instead. If a hook keeps the foreign key, it is a `Db` error.
    pub async fn nullify(&mut self) -> Result<(), RepoError> {
        let result = self.clear_key().await;
        self.edit.record(result)
    }

    async fn current_row(&mut self) -> Result<Option<ModelOf<C>>, RepoError> {
        let edit = &*self.edit;
        let children =
            Children::open(&edit.tx, edit.unchecked, self.association, &edit.parent).await?;
        match children.parent.clone() {
            Some(parent) => children.the_one(&parent).await,
            None => Ok(None),
        }
    }

    async fn insert_row(
        &mut self,
        am: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let edit = &mut *self.edit;
        let children =
            Children::open(&edit.tx, edit.unchecked, self.association, &edit.parent).await?;
        children.check_foreign_key(&am)?;
        let mut errors = FieldErrors::default();
        let Some(parent) = children.require_parent(true, &mut errors) else {
            return Err(RepoError::Validation(errors));
        };
        if children.the_one(&parent).await?.is_some() {
            let messages = children.ctx.registry().messages();
            errors.add(children.name, "duplicate", &messages.text("duplicate", &[]));
            validation(errors)?;
        }
        children.add(&parent, am, &mut edit.changed).await
    }

    async fn update_row(
        &mut self,
        changes: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let edit = &mut *self.edit;
        let children =
            Children::open(&edit.tx, edit.unchecked, self.association, &edit.parent).await?;
        if edit.new {
            return Err(RepoError::Forbidden);
        }
        children.check_foreign_key(&changes)?;
        let Some(parent) = children.parent.clone() else {
            return Err(RepoError::NotFound);
        };
        let now = children
            .the_one(&parent)
            .await?
            .ok_or(RepoError::NotFound)?;
        children
            .change(&parent, now, changes, &mut edit.changed)
            .await
    }

    async fn set_row(
        &mut self,
        am: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let edit = &mut *self.edit;
        let children =
            Children::open(&edit.tx, edit.unchecked, self.association, &edit.parent).await?;
        children.check_foreign_key(&am)?;
        let keyed = am.get(children.pk).into_value().is_some();
        let mut errors = FieldErrors::default();
        let Some(parent) = children.require_parent(!keyed, &mut errors) else {
            validation(errors)?;
            return Err(RepoError::NotFound);
        };
        match children.the_one(&parent).await? {
            Some(now) => {
                if edit.new {
                    return Err(RepoError::Forbidden);
                }
                if keyed && !children.is_key_of(&am, &now) {
                    return Err(RepoError::NotFound);
                }
                children.change(&parent, now, am, &mut edit.changed).await
            }
            None if keyed => Err(RepoError::NotFound),
            None => children.add(&parent, am, &mut edit.changed).await,
        }
    }

    async fn delete_row(&mut self) -> Result<(), RepoError> {
        let edit = &mut *self.edit;
        let children =
            Children::open(&edit.tx, edit.unchecked, self.association, &edit.parent).await?;
        if edit.new {
            return Err(RepoError::Forbidden);
        }
        let (_, id) = children.require_current().await?;
        children
            .handle()
            .remove_without_transaction(id, false)
            .await?;
        edit.changed = true;
        Ok(())
    }

    async fn clear_key(&mut self) -> Result<(), RepoError> {
        let edit = &mut *self.edit;
        let children =
            Children::open(&edit.tx, edit.unchecked, self.association, &edit.parent).await?;
        if edit.new {
            return Err(RepoError::Forbidden);
        }
        let (_, id) = children.require_current().await?;
        children.nullify(id).await?;
        edit.changed = true;
        Ok(())
    }
}

impl<C: GuardedRepo> Children<'_, C> {
    // The one current row of a hasOne. It must be every row the association has, so a hidden row
    // is `Forbidden` without telling whether one is hidden.
    async fn the_one(&self, parent: &RowId) -> Result<Option<ModelOf<C>>, RepoError> {
        let all = self.all(parent).await?;
        if all.len() > 1 {
            return Err(RepoError::Db(DbErr::Custom(format!(
                "{}: association {} has more than one row for the parent",
                self.repo, self.name
            ))));
        }
        let current = self.current(parent, None).await?;
        if current.len() != all.len() || !current.keys().all(|id| all.contains(id)) {
            return Err(RepoError::Forbidden);
        }
        Ok(current.into_values().next())
    }

    async fn require_current(&self) -> Result<(RowId, Key<C>), RepoError> {
        let parent = self.parent.clone().ok_or(RepoError::NotFound)?;
        let now = self.the_one(&parent).await?.ok_or(RepoError::NotFound)?;
        let id = row_key::<C>(&now)
            .ok_or_else(|| DbErr::Custom("the current row has no id".to_string()))?;
        Ok((parent, id))
    }

    fn is_key_of(&self, am: &<C::Entity as EntityTrait>::ActiveModel, now: &ModelOf<C>) -> bool {
        row_key::<C>(now).is_some_and(|id| am.get(self.pk).into_value() == Some(id.into()))
    }

    async fn add(
        &self,
        parent: &RowId,
        am: <C::Entity as EntityTrait>::ActiveModel,
        changed: &mut bool,
    ) -> Result<ModelOf<C>, RepoError> {
        let saved = self
            .write(
                parent,
                &HashMap::new(),
                vec![Child::Insert(am)],
                ErrorPath::Name,
                changed,
            )
            .await?;
        Self::only(saved)
    }

    async fn change(
        &self,
        parent: &RowId,
        now: ModelOf<C>,
        changes: <C::Entity as EntityTrait>::ActiveModel,
        changed: &mut bool,
    ) -> Result<ModelOf<C>, RepoError> {
        let id = row_key::<C>(&now)
            .ok_or_else(|| DbErr::Custom("the current row has no id".to_string()))?;
        let key: Value = id.clone().into();
        if changes
            .get(self.pk)
            .into_value()
            .is_some_and(|value| value != key)
        {
            return Err(RepoError::ManagedColumn(self.pk.as_str().to_string()));
        }
        let current = HashMap::from([(id.clone(), now)]);
        let saved = self
            .write(
                parent,
                &current,
                vec![Child::Update(id, changes)],
                ErrorPath::Name,
                changed,
            )
            .await?;
        Self::only(saved)
    }

    fn only(mut saved: Vec<(Key<C>, ModelOf<C>)>) -> Result<ModelOf<C>, RepoError> {
        saved
            .pop()
            .map(|(_, model)| model)
            .ok_or_else(|| DbErr::Custom("the row was not saved".to_string()).into())
    }
}

/// The hasOne operations of one association on one parent row, from `RepoHandle::has_one`. Each
/// operation opens and finishes its own edit; see `HasOneEdit` for what it does.
pub struct HasOneHandle<'c, R: GuardedRepo, C: GuardedRepo, K: RowKey> {
    handle: RepoHandle<'c, R>,
    association: HasOneOf<R, C, K>,
    parent_id: Key<R>,
    condition: Option<Condition>,
}

impl<'c, R, E, C, K> HasOneHandle<'c, R, C, K>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
    C: GuardedRepo,
    K: RowKey,
{
    /// Makes each operation open its edit with `edit_relations_if`, so it fails with `Conflict`
    /// unless the parent meets `condition` when the operation starts.
    pub fn only_if(mut self, condition: impl IntoCondition) -> Self {
        self.condition = Some(condition.into_condition());
        self
    }

    /// Runs `HasOneEdit::current` in its own edit.
    pub async fn current(&self) -> Result<Option<ModelOf<C>>, RepoError> {
        let mut edit = self.open().await?;
        let result = edit.has_one(self.association).current().await;
        edit.conclude(result).await
    }

    /// Runs `HasOneEdit::insert` in its own edit.
    pub async fn insert(
        &self,
        am: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let mut edit = self.open().await?;
        let result = edit.has_one(self.association).insert(am).await;
        edit.conclude(result).await
    }

    /// Runs `HasOneEdit::update` in its own edit.
    pub async fn update(
        &self,
        changes: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let mut edit = self.open().await?;
        let result = edit.has_one(self.association).update(changes).await;
        edit.conclude(result).await
    }

    /// Runs `HasOneEdit::set` in its own edit.
    pub async fn set(
        &self,
        am: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let mut edit = self.open().await?;
        let result = edit.has_one(self.association).set(am).await;
        edit.conclude(result).await
    }

    /// Runs `HasOneEdit::delete` in its own edit.
    pub async fn delete(&self) -> Result<(), RepoError> {
        let mut edit = self.open().await?;
        let result = edit.has_one(self.association).delete().await;
        edit.conclude(result).await
    }

    /// Runs `HasOneEdit::nullify` in its own edit.
    pub async fn nullify(&self) -> Result<(), RepoError> {
        let mut edit = self.open().await?;
        let result = edit.has_one(self.association).nullify().await;
        edit.conclude(result).await
    }

    async fn open(&self) -> Result<RelationEdit<R>, RepoError> {
        match &self.condition {
            Some(condition) => {
                self.handle
                    .edit_relations_if(self.parent_id.clone(), condition.clone())
                    .await
            }
            None => self.handle.edit_relations(self.parent_id.clone()).await,
        }
    }
}

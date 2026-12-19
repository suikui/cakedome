//! hasMany operations on the parent of a `RelationEdit`: `insert`, `append`, `update`, `delete`,
//! `nullify`, and the whole-set `delete_all` and `reorder`. Children left out of an operation are
//! kept as they are.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, DbErr, EntityTrait, IdenStatic, QueryFilter,
    QuerySelect, Select, Value,
};

use super::{Positions, RelationEdit, in_given_order, not_writable, validation};
use crate::association::util::{
    ColumnOf, ModelOf, handle_of, left_the_association, require_parent, row_id_of,
    strip_same_values,
};
use crate::association::{
    Arity, Association, HasManyOf, HasOf, RelationCondition, primary_column, resolve, row_key,
};
use crate::context::Context;
use crate::key::{Key, RowId, RowKey};
use crate::marshal::FieldErrors;
use crate::meta::{Lifecycle, active_column};
use crate::repo::{GuardedRepo, Repo, RepoEntity, RepoError, RepoHandle};

/// A child row for hasMany operations: a new row, or an existing child's key and changes.
pub enum Child<C: GuardedRepo> {
    /// A new child. It is inserted even if its primary key is set.
    Insert(<C::Entity as EntityTrait>::ActiveModel),
    /// Changes to a current child of the parent, by its primary key. The key in the changes can be
    /// omitted or match it (`ManagedColumn` otherwise).
    Update(Key<C>, <C::Entity as EntityTrait>::ActiveModel),
}

impl<'c, R, E> RepoHandle<'c, R>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
{
    /// Returns the hasMany operations of `association` on the row `parent_id`.
    ///
    /// Each operation runs in its own edit: `edit_relations(parent_id, ..)`, the operation of
    /// `HasManyEdit`, then `finish`, or a rollback and the operation's error. The handle can run
    /// any number of operations; `unchecked` and `option` carry over to the edits.
    pub fn has_many<C: GuardedRepo, K: RowKey>(
        &self,
        association: HasManyOf<R, C, K>,
        parent_id: Key<R>,
    ) -> HasManyHandle<'c, R, C, K> {
        HasManyHandle {
            handle: self.with_context(self.context()),
            association,
            parent_id,
            expected: None,
        }
    }
}

/// The hasMany operations of one association on the parent of a `RelationEdit`.
///
/// The declaration must match the registered one and have no `filter` or `finder`: such a
/// declaration is read-only, and every operation returns a `Db` error before writing. Without
/// `unchecked`, the association must be `usable` (`Forbidden`). Children are read and written
/// through the child Repo, so its Policy, validation, hooks and observers apply; the foreign key
/// is set from the parent and a `Set` one is a `ManagedColumn`. Any `Err` makes the edit's
/// `finish` fail.
///
/// Current children have the parent's value in the foreign key, are not soft-deleted and are
/// within the child Repo's View scope and `before_find`. In an edit from `insert_relations` only
/// `insert` and `append` without updates are allowed (`Forbidden` otherwise).
pub struct HasManyEdit<'e, R: GuardedRepo, C: GuardedRepo, K: RowKey> {
    edit: &'e mut RelationEdit<R>,
    association: HasManyOf<R, C, K>,
}

impl<'e, R, E, C, K> HasManyEdit<'e, R, C, K>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
    C: GuardedRepo,
    K: RowKey,
{
    pub(super) fn new(edit: &'e mut RelationEdit<R>, association: HasManyOf<R, C, K>) -> Self {
        Self { edit, association }
    }

    /// Inserts one child, like `append` with one `Child::Insert`, and returns it. Validation error
    /// keys have no `name.index` prefix.
    pub async fn insert(
        &mut self,
        am: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let result = match self.write(vec![Child::Insert(am)], ErrorPath::Row).await {
            Ok(mut saved) => saved
                .pop()
                .map(|(_, model)| model)
                .ok_or_else(|| DbErr::Custom("the child was not saved".to_string()).into()),
            Err(e) => Err(e),
        };
        self.edit.record(result)
    }

    /// Inserts and updates children in order and returns their primary keys in that order; other
    /// children are kept.
    ///
    /// Before writing: a NULL parent `binding_key` value is `invalid` under `name`, and an updated
    /// key that is repeated (`duplicate`) or not a current child (`not_found`) is an error under
    /// `name.index.id`. In an edit from `insert_relations` an update is `Forbidden`. An update
    /// writes only values that differ from the current row. Validation errors of the rows are
    /// collected under `name.index`. If a hook moves a child to update out of the association
    /// before it is written, it is a `Db` error.
    pub async fn append(&mut self, rows: Vec<Child<C>>) -> Result<Vec<Key<C>>, RepoError> {
        let result = self
            .write(rows, ErrorPath::Index)
            .await
            .map(|saved| saved.into_iter().map(|(id, _)| id).collect());
        self.edit.record(result)
    }

    /// Updates the current child `id` and returns it, writing only values that differ from the
    /// current row (no write and the current row if none do).
    ///
    /// A `Set` foreign key, or a primary key other than `id`, is a `ManagedColumn`. A child that is
    /// not current is `NotFound`. Validation error keys have no prefix.
    pub async fn update(
        &mut self,
        id: Key<C>,
        changes: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let result = self.update_child(id, changes).await;
        self.edit.record(result)
    }

    /// Deletes the current child `id` like the child Repo's `delete`, soft or hard as its
    /// lifecycle says. Any other id is `NotFound`.
    pub async fn delete(&mut self, id: Key<C>) -> Result<(), RepoError> {
        let result = self.delete_child(id).await;
        self.edit.record(result)
    }

    /// Deletes every current child in primary key order, each like `delete`.
    ///
    /// A child hidden by the child Repo's View scope or `before_find` makes it `Forbidden` before
    /// anything is deleted, also `unchecked`. If delete hooks add or move children, it is a `Db`
    /// error.
    pub async fn delete_all(&mut self) -> Result<(), RepoError> {
        let result = self.delete_every_child().await;
        self.edit.record(result)
    }

    /// Sets the foreign key of the current child `id` to NULL through the child Repo's update and
    /// keeps the row, so its Edit policy and column permissions apply. Any other id is `NotFound`.
    ///
    /// A foreign key that is not nullable is `required` under `name`; the child is not deleted
    /// instead. If a hook keeps the foreign key, it is a `Db` error.
    pub async fn nullify(&mut self, id: Key<C>) -> Result<(), RepoError> {
        let result = self.clear_key(id).await;
        self.edit.record(result)
    }

    /// Numbers the children from 1 in the order of `ids`, in the order column of the child Repo
    /// (`RepoConfig::order_column`). The children themselves do not change.
    ///
    /// `ids` must name every child exactly once: a repeated id is `duplicate` and an id that is not
    /// a current child (another parent's, missing or soft-deleted) is `not_found`, under
    /// `name.index`; if they are all valid, a child left out is `incomplete` under `name`. Like
    /// `delete_all`, a hidden child makes it `Forbidden`. A child Repo without an order column is a
    /// `Db` error, and in an edit from `insert_relations` it is `Forbidden`.
    ///
    /// Only children whose number changes are written, in the order of `ids`, through the child
    /// Repo as an update of the order column, with its Policy, column permissions, validation,
    /// hooks and observers. Each of them must be within the child Repo's Edit scope and
    /// `before_find` (`Forbidden` otherwise, before anything is written). They are first moved
    /// past the positions in use with a bare UPDATE, so that a unique index on the parent and the
    /// position does not stop them; hooks and observers see the row as it was before. If hooks
    /// leave a row at another number or move it away, it is a `Db` error. Without a change it
    /// writes nothing.
    pub async fn reorder(&mut self, ids: Vec<Key<C>>) -> Result<(), RepoError> {
        let result = self.reorder_children(ids).await;
        self.edit.record(result)
    }

    async fn write(
        &mut self,
        rows: Vec<Child<C>>,
        path: ErrorPath,
    ) -> Result<Vec<(Key<C>, ModelOf<C>)>, RepoError> {
        let edit = &mut *self.edit;
        let children =
            Children::open(&edit.tx, edit.unchecked, self.association, &edit.parent).await?;
        let mut errors = FieldErrors::default();
        let Some(parent) = children.require_parent(!rows.is_empty(), &mut errors) else {
            return validation(errors).map(|()| Vec::new());
        };
        children.check_columns(&rows)?;
        let repeated = children.repeated_updates(&rows, &mut errors);
        let updates = rows.iter().any(|row| matches!(row, Child::Update(..)));
        if edit.new && updates {
            return Err(RepoError::Forbidden);
        }
        let current = if updates {
            children.current(&parent, None).await?
        } else {
            HashMap::new()
        };
        children.missing_updates(&rows, &repeated, &current, &mut errors);
        validation(errors)?;
        children
            .write(&parent, &current, rows, path, &mut edit.changed)
            .await
    }

    async fn update_child(
        &mut self,
        id: Key<C>,
        mut changes: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let edit = &mut *self.edit;
        let children =
            Children::open(&edit.tx, edit.unchecked, self.association, &edit.parent).await?;
        if edit.new {
            return Err(RepoError::Forbidden);
        }
        children.check_changes(&id, &changes)?;
        let now = children
            .current_one(&id)
            .await?
            .ok_or(RepoError::NotFound)?;
        changes.try_set(children.pk, id.into())?;
        strip_same_values::<C>(&mut changes, &now);
        let (model, written) = children.handle().save_row_written(changes, false).await?;
        edit.changed |= written;
        Ok(model)
    }

    async fn delete_child(&mut self, id: Key<C>) -> Result<(), RepoError> {
        let edit = &mut *self.edit;
        let children =
            Children::open(&edit.tx, edit.unchecked, self.association, &edit.parent).await?;
        if edit.new {
            return Err(RepoError::Forbidden);
        }
        if children.current_one(&id).await?.is_none() {
            return Err(RepoError::NotFound);
        }
        children
            .handle()
            .remove_without_transaction(id, false)
            .await?;
        edit.changed = true;
        Ok(())
    }

    async fn delete_every_child(&mut self) -> Result<(), RepoError> {
        let edit = &mut *self.edit;
        let children =
            Children::open(&edit.tx, edit.unchecked, self.association, &edit.parent).await?;
        if edit.new {
            return Err(RepoError::Forbidden);
        }
        let Some(parent) = children.parent.clone() else {
            return Ok(());
        };
        let mut ids: Vec<Key<C>> = children.whole_set(&parent).await?.into_keys().collect();
        if ids.is_empty() {
            return Ok(());
        }
        ids.sort();
        let child = children.handle();
        for id in ids {
            children.check_still_child(&parent, &id).await?;
            child.remove_without_transaction(id, false).await?;
            edit.changed = true;
        }
        // Delete hooks may have added or moved children.
        if !children.all(&parent).await?.is_empty() {
            return Err(children.set_changed("the rows changed while being deleted"));
        }
        Ok(())
    }

    async fn clear_key(&mut self, id: Key<C>) -> Result<(), RepoError> {
        let edit = &mut *self.edit;
        let children =
            Children::open(&edit.tx, edit.unchecked, self.association, &edit.parent).await?;
        if edit.new {
            return Err(RepoError::Forbidden);
        }
        if children.current_one(&id).await?.is_none() {
            return Err(RepoError::NotFound);
        }

        children.nullify(id).await?;
        edit.changed = true;
        Ok(())
    }
    async fn reorder_children(&mut self, ids: Vec<Key<C>>) -> Result<(), RepoError> {
        let edit = &mut *self.edit;
        let children =
            Children::open(&edit.tx, edit.unchecked, self.association, &edit.parent).await?;
        let positions = Positions::<C>::open(
            children.ctx,
            edit.unchecked,
            children.repo,
            children.name,
            children.fk,
        )?;
        if edit.new {
            return Err(RepoError::Forbidden);
        }
        let mut errors = FieldErrors::default();
        let Some(parent) = children.require_parent(!ids.is_empty(), &mut errors) else {
            return validation(errors);
        };
        let current = children.whole_set(&parent).await?;
        let given = ids.into_iter().map(|id| (id.clone(), Some(id))).collect();
        let rows = in_given_order(
            children.ctx.registry().messages(),
            children.name,
            given,
            current,
        )?;
        positions.renumber(&parent, rows, &mut edit.changed).await
    }
}

// Where `Children::write` puts the validation errors of a row.
#[derive(Clone, Copy)]
pub(super) enum ErrorPath {
    // The row's own keys.
    Row,
    // Under `name`.
    Name,
    // Under `name.index`.
    Index,
}

// The registered declaration of a hasMany or hasOne, with the parent's value of its binding
// column.
pub(super) struct Children<'a, C: GuardedRepo> {
    pub(super) ctx: &'a Context,
    unchecked: bool,
    pub(super) repo: &'static str,
    pub(super) name: &'static str,
    binding_key: Option<&'static str>,
    fk: ColumnOf<C>,
    pub(super) pk: ColumnOf<C>,
    filter: RelationCondition,
    pub(super) parent: Option<RowId>,
}

impl<'a, C: GuardedRepo> Children<'a, C> {
    pub(super) async fn open<R: GuardedRepo, K: RowKey, A: Arity>(
        ctx: &'a Context,
        unchecked: bool,
        association: HasOf<R, C, K, A>,
        parent: &ModelOf<R>,
    ) -> Result<Self, RepoError> {
        let name = association.name();
        let registered = resolve::<R, HasOf<R, C, K, A>>(ctx, name)?;
        let info = Association::info(registered);
        if info.filtered || info.finder {
            return Err(not_writable::<R>(name));
        }
        if !unchecked && !Association::usable(registered, ctx).await? {
            return Err(RepoError::Forbidden);
        }
        Ok(Self {
            ctx,
            unchecked,
            repo: <R as Repo>::repo_name(),
            name,
            binding_key: info.binding_key,
            fk: registered.foreign_key(),
            pk: primary_column::<C>(),
            filter: registered.relation_condition(),
            parent: row_id_of(parent, registered.binding_column()),
        })
    }

    pub(super) fn handle(&self) -> RepoHandle<'a, C> {
        handle_of::<C>(self.ctx, self.unchecked)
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

    fn set_changed(&self, what: &str) -> RepoError {
        RepoError::Db(DbErr::Custom(format!(
            "{}: association {}: {what}",
            self.repo, self.name
        )))
    }

    fn check_columns(&self, rows: &[Child<C>]) -> Result<(), RepoError> {
        for row in rows {
            match row {
                Child::Insert(am) => self.check_foreign_key(am)?,
                Child::Update(id, am) => self.check_changes(id, am)?,
            }
        }
        Ok(())
    }

    fn check_changes(
        &self,
        id: &Key<C>,
        am: &<C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<(), RepoError> {
        self.check_foreign_key(am)?;
        let key: Value = id.clone().into();
        if am
            .get(self.pk)
            .into_value()
            .is_some_and(|value| value != key)
        {
            return Err(RepoError::ManagedColumn(self.pk.as_str().to_string()));
        }
        Ok(())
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

    // Adds `duplicate` under `name.index.id` for an update key seen before, and returns which rows
    // repeat one.
    fn repeated_updates(&self, rows: &[Child<C>], errors: &mut FieldErrors) -> Vec<bool> {
        let messages = self.ctx.registry().messages();
        let mut seen: HashSet<&Key<C>> = HashSet::new();
        let repeated: Vec<bool> = rows
            .iter()
            .map(|row| matches!(row, Child::Update(id, _) if !seen.insert(id)))
            .collect();
        for (index, _) in repeated.iter().enumerate().filter(|(_, r)| **r) {
            errors.add(
                &format!("{}.{index}.id", self.name),
                "duplicate",
                &messages.text("duplicate", &[]),
            );
        }
        repeated
    }

    fn missing_updates(
        &self,
        rows: &[Child<C>],
        repeated: &[bool],
        current: &HashMap<Key<C>, ModelOf<C>>,
        errors: &mut FieldErrors,
    ) {
        let messages = self.ctx.registry().messages();
        for (index, row) in rows.iter().enumerate() {
            if let Child::Update(id, _) = row
                && !repeated[index]
                && !current.contains_key(id)
            {
                errors.add(
                    &format!("{}.{index}.id", self.name),
                    "not_found",
                    &messages.text("not_found", &[]),
                );
            }
        }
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
        if let Some(condition) = self.filter.condition(self.ctx).await? {
            find = find.filter(condition);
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

    // Every child of the parent, read from the table itself so that neither the child Repo's
    // scope nor its `before_find` leaves one out. Locked like `current`.
    pub(super) async fn all(&self, parent: &RowId) -> Result<HashSet<Key<C>>, RepoError> {
        let rows = self
            .every_child(parent)
            .await?
            .all(self.ctx.repo_conn().await?.db())
            .await?;
        Ok(rows.iter().filter_map(row_key::<C>).collect())
    }

    async fn every_child(&self, parent: &RowId) -> Result<Select<C::Entity>, RepoError> {
        let spec = self.ctx.registry().spec_of::<C::Entity>();
        let mut select = <C::Entity as EntityTrait>::find().filter(self.fk.eq(Value::from(parent)));
        if spec.lifecycle == Lifecycle::SoftDelete
            && let Some(active) = active_column::<C::Entity>(&spec)?
        {
            select = select.filter(active.eq(true));
        }
        if let Some(condition) = self.filter.condition(self.ctx).await? {
            select = select.filter(condition);
        }
        Ok(select.lock_exclusive())
    }

    // Rows are written one by one from a list read first, and a hook of an earlier row may have
    // moved `id` to another parent: it must not be written then.
    async fn check_still_child(&self, parent: &RowId, id: &Key<C>) -> Result<(), RepoError> {
        let key: Value = id.clone().into();
        let found = self
            .every_child(parent)
            .await?
            .filter(self.pk.eq(key))
            .one(self.ctx.repo_conn().await?.db())
            .await?;
        if found.is_none() {
            return Err(left_the_association(self.repo, self.name));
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

    // Writes the rows in order. Validation errors of a row are collected as `path` says and the
    // other rows are still written; other errors return at once.
    pub(super) async fn write(
        &self,
        parent: &RowId,
        current: &HashMap<Key<C>, ModelOf<C>>,
        rows: Vec<Child<C>>,
        path: ErrorPath,
        changed: &mut bool,
    ) -> Result<Vec<(Key<C>, ModelOf<C>)>, RepoError> {
        let child = self.handle();
        let mut errors = FieldErrors::default();
        let mut saved = Vec::with_capacity(rows.len());
        for (index, row) in rows.into_iter().enumerate() {
            let result = match row {
                Child::Insert(mut am) => {
                    am.try_set(self.fk, Value::from(parent))?;
                    child.save_row_written(am, true).await
                }
                Child::Update(id, mut am) => {
                    self.check_still_child(parent, &id).await?;
                    am.try_set(self.pk, id.clone().into())?;
                    if let Some(now) = current.get(&id) {
                        strip_same_values::<C>(&mut am, now);
                    }
                    child.save_row_written(am, false).await
                }
            };
            match result {
                Ok((model, written)) => {
                    *changed |= written;
                    let id = row_key::<C>(&model)
                        .ok_or_else(|| DbErr::Custom("the saved child has no id".to_string()))?;
                    saved.push((id, model));
                }
                Err(RepoError::Validation(e)) => match path {
                    ErrorPath::Row => errors.merge(e),
                    ErrorPath::Name => errors.merge_prefixed(self.name, e),
                    ErrorPath::Index => {
                        errors.merge_prefixed(&format!("{}.{index}", self.name), e);
                    }
                },
                Err(e) => return Err(e),
            }
        }
        validation(errors).map(|()| saved)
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
        let (row, _) = self.handle().save_row_written(am, false).await?;
        if row_id_of(&row, self.fk).is_some() {
            return Err(self.set_changed("the foreign key was not cleared"));
        }
        Ok(())
    }
}

/// The hasMany operations of one association on one parent row, from `RepoHandle::has_many`.
/// Each operation opens and finishes its own edit; see `HasManyEdit` for what it does.
pub struct HasManyHandle<'c, R: GuardedRepo, C: GuardedRepo, K: RowKey> {
    handle: RepoHandle<'c, R>,
    association: HasManyOf<R, C, K>,
    parent_id: Key<R>,
    expected: Option<DateTime<Utc>>,
}

impl<'c, R, E, C, K> HasManyHandle<'c, R, C, K>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
    C: GuardedRepo,
    K: RowKey,
{
    /// Makes each operation fail with `Conflict` if the parent's `modified` differs from
    /// `expected`, as `edit_relations` does.
    pub fn if_unmodified(mut self, expected: DateTime<Utc>) -> Self {
        self.expected = Some(expected);
        self
    }

    /// Runs `HasManyEdit::insert` in its own edit.
    pub async fn insert(
        &self,
        am: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let mut edit = self.open().await?;
        let result = edit.has_many(self.association).insert(am).await;
        edit.conclude(result).await
    }

    /// Runs `HasManyEdit::append` in its own edit.
    pub async fn append(&self, rows: Vec<Child<C>>) -> Result<Vec<Key<C>>, RepoError> {
        let mut edit = self.open().await?;
        let result = edit.has_many(self.association).append(rows).await;
        edit.conclude(result).await
    }

    /// Runs `HasManyEdit::update` in its own edit.
    pub async fn update(
        &self,
        id: Key<C>,
        changes: <C::Entity as EntityTrait>::ActiveModel,
    ) -> Result<ModelOf<C>, RepoError> {
        let mut edit = self.open().await?;
        let result = edit.has_many(self.association).update(id, changes).await;
        edit.conclude(result).await
    }

    /// Runs `HasManyEdit::delete` in its own edit.
    pub async fn delete(&self, id: Key<C>) -> Result<(), RepoError> {
        let mut edit = self.open().await?;
        let result = edit.has_many(self.association).delete(id).await;
        edit.conclude(result).await
    }

    /// Runs `HasManyEdit::delete_all` in its own edit.
    pub async fn delete_all(&self) -> Result<(), RepoError> {
        let mut edit = self.open().await?;
        let result = edit.has_many(self.association).delete_all().await;
        edit.conclude(result).await
    }

    /// Runs `HasManyEdit::nullify` in its own edit.
    pub async fn nullify(&self, id: Key<C>) -> Result<(), RepoError> {
        let mut edit = self.open().await?;
        let result = edit.has_many(self.association).nullify(id).await;
        edit.conclude(result).await
    }
    /// Runs `HasManyEdit::reorder` in its own edit.
    pub async fn reorder(&self, ids: Vec<Key<C>>) -> Result<(), RepoError> {
        let mut edit = self.open().await?;
        let result = edit.has_many(self.association).reorder(ids).await;
        edit.conclude(result).await
    }

    async fn open(&self) -> Result<RelationEdit<R>, RepoError> {
        self.handle
            .edit_relations(self.parent_id.clone(), self.expected)
            .await
    }
}

//! Explicit association operations on one parent. Saving a row never writes its associations;
//! the caller picks each operation.
//!
//! `RepoHandle::edit_relations`, `edit_relations_if` and `insert_relations` open a
//! `RelationEdit`, which holds the parent for the hasMany, hasOne, belongsTo and many-to-many
//! operations and touches it once at `finish` when only its children or links changed.
//! `RepoHandle::has_many` and the like run one operation in its own edit.
//! `RepoHandle::begin_delete` opens a `RelationDelete`, which releases the rows that refer to a
//! parent before deleting it.

mod belongs_to;
mod delete;
pub use delete::{DeleteLinks, DeleteMany, DeleteOne, RelationDelete};
mod has_many;
mod has_one;
mod many_to_many;

pub use belongs_to::{BelongsToEdit, BelongsToHandle};
pub use has_many::{Child, HasManyEdit, HasManyHandle};
pub use has_one::{HasOneEdit, HasOneHandle};
pub use many_to_many::{ManyToManyEdit, ManyToManyHandle};

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::Hash;

use sea_orm::sea_query::{Expr, IntoCondition};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, DbErr, EntityTrait, IdenStatic, IntoActiveModel,
    Iterable, ModelTrait, QueryFilter, QuerySelect, Select, Value,
};

use super::guard::{authorize, base_condition, registered};
use super::{FindOptions, GuardedRepo, Repo, RepoEntity, RepoError, RepoHandle};
use crate::association::util::{ColumnOf, ModelOf, handle_of};
use crate::association::{
    Association, BelongsToOf, HasManyOf, HasOneOf, ManyToManyOf, RelationInfo, primary_column,
    resolve, row_key,
};
use crate::context::{Context, Transaction};
use crate::key::{Key, RowId, RowKey};
use crate::marshal::FieldErrors;
use crate::messages::Messages;
use crate::meta::{column_named, soft_delete_column};
use crate::policy::Action;

impl<'c, R, E> RepoHandle<'c, R>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
{
    /// Opens an edit of the associations of the existing row `id` and returns it with the row.
    ///
    /// Opens a transaction (a savepoint inside one), then checks `can(Edit)`, reads the row under
    /// `scope(Edit)` and `before_find` with `SELECT … FOR UPDATE` (`NotFound` if missing), and
    /// checks `can_edit` with an ActiveModel holding only the primary key (`Forbidden`).
    /// `unchecked` skips the Policy checks. A failed check rolls the edit back.
    ///
    /// On MySQL and PostgreSQL a second edit of the same row waits for the first to commit. SQLite
    /// has no row lock: a write that races another connection fails with `Db` (`database is
    /// locked`).
    ///
    /// ```text
    /// let tx = ctx.begin().await?;
    /// let mut order = tx.repo::<OrdersRepo>().edit_relations(order_id).await?;
    /// let ids = order.has_many(OrdersRepo::ITEMS).append(rows).await?;
    /// order.belongs_to_many(OrdersRepo::TAGS).attach(tag_ids).await?;
    /// let saved = order.finish().await?;
    /// tx.commit().await?;
    /// ```
    pub async fn edit_relations(&self, id: Key<R>) -> Result<RelationEdit<R>, RepoError> {
        self.open_relations(id, None).await
    }

    /// Opens an edit like `edit_relations`, only if the row meets `condition`.
    ///
    /// After the checks of `edit_relations`, the locked row is checked once against `condition`
    /// in the same transaction; if it does not hold, the edit is rolled back with `Conflict`.
    /// Permission, scope and `NotFound` errors come first. `unchecked` keeps the condition.
    ///
    /// ```text
    /// let mut order = tx
    ///     .repo::<OrdersRepo>()
    ///     .edit_relations_if(order_id, orders::Column::Modified.eq(read_at))
    ///     .await?;
    /// ```
    pub async fn edit_relations_if(
        &self,
        id: Key<R>,
        condition: impl IntoCondition,
    ) -> Result<RelationEdit<R>, RepoError> {
        self.open_relations(id, Some(condition.into_condition()))
            .await
    }

    async fn open_relations(
        &self,
        id: Key<R>,
        condition: Option<Condition>,
    ) -> Result<RelationEdit<R>, RepoError> {
        registered::<R>(self.context())?;
        let tx = self.context().begin_write().await?;
        let result = self.with_context(&tx).lock_parent(id, condition).await;
        match result {
            Ok(parent) => Ok(RelationEdit::new(tx, parent, self, false)),
            Err(e) => tx.finish(Err(e)).await,
        }
    }

    /// Inserts the row `am` like `insert` and opens an edit of its associations.
    ///
    /// Until `finish`, children and links can be added without `can(Edit)` on the new row, but no
    /// existing child can be updated (`Forbidden`). After `finish`, editing the row needs
    /// `can(Edit)` as usual, also in the same transaction.
    pub async fn insert_relations(&self, am: E::ActiveModel) -> Result<RelationEdit<R>, RepoError> {
        registered::<R>(self.context())?;
        let tx = self.context().begin_write().await?;
        let result = self.with_context(&tx).save_row_written(am, true).await;
        match result {
            Ok((parent, _)) => Ok(RelationEdit::new(tx, parent, self, true)),
            Err(e) => tx.finish(Err(e)).await,
        }
    }

    async fn lock_parent(
        &self,
        id: Key<R>,
        condition: Option<Condition>,
    ) -> Result<E::Model, RepoError> {
        let ctx = self.context();
        let guard = authorize::<R>(ctx, Action::Edit, self.is_unchecked()).await?;
        let scope = base_condition(ctx, &guard, Action::Edit).await?;
        let found = self
            .before_find_condition(ctx, &guard.repo, Action::Edit)
            .await?;
        let before = E::find_by_id(id.clone())
            .filter(scope)
            .filter(found)
            .lock_exclusive()
            .one(ctx.repo_conn().await?.db())
            .await?
            .ok_or(RepoError::NotFound)?;
        let pk = primary_column::<R>();
        let mut am = before.clone().into_active_model();
        for column in E::Column::iter() {
            if column.as_str() != pk.as_str() {
                am.not_set(column);
            }
        }
        if !guard.can_edit(ctx, &before, &am).await? {
            return Err(RepoError::Forbidden);
        }
        if let Some(condition) = condition {
            self.check_condition(id, condition).await?;
        }
        Ok(before)
    }
}

/// An edit of the associations of one parent row, opened by `RepoHandle::edit_relations`,
/// `edit_relations_if` or `insert_relations`.
///
/// It holds a transaction (a savepoint inside one) in which the parent is locked. Change children
/// and links with `has_many`, `has_one` and `belongs_to_many`, the parent's own columns with
/// `update` and `belongs_to`, then call `finish`. Dropping the edit without `finish` rolls it back.
///
/// Read and write during the edit through `context()`. The edit holds the lock of the Context it
/// was opened on, so an operation awaited on that Context does not finish until the edit is
/// finished or dropped; await it afterwards. Hooks receive the edit's Context, so they do not
/// wait.
pub struct RelationEdit<R: GuardedRepo> {
    tx: Transaction,
    parent: <R::Entity as EntityTrait>::Model,
    unchecked: bool,
    options: FindOptions,
    // Inserted by this edit, so new rows need no Edit on it and existing rows cannot be taken.
    new: bool,
    written: bool,
    changed: bool,
    failed: bool,
}

impl<R, E> RelationEdit<R>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
{
    fn new(tx: Transaction, parent: E::Model, handle: &RepoHandle<'_, R>, new: bool) -> Self {
        Self {
            tx,
            parent,
            unchecked: handle.is_unchecked(),
            options: handle.find_options().clone(),
            new,
            written: new,
            changed: false,
            failed: false,
        }
    }

    /// Returns the latest parent row: as read, or as written by `update`.
    pub fn parent(&self) -> &E::Model {
        &self.parent
    }

    /// Returns the Context of the edit's transaction, for reads and writes during the edit.
    pub fn context(&self) -> &Context {
        &self.tx
    }

    /// Updates the parent's own columns like `RepoHandle::update`, inside the edit, and returns the
    /// row. Writing the parent replaces the touch at `finish`.
    pub async fn update(&mut self, changes: E::ActiveModel) -> Result<E::Model, RepoError> {
        let result = self.update_parent(changes).await;
        self.record(result)
    }

    /// Returns the hasMany operations of `association` on the parent.
    pub fn has_many<C: GuardedRepo, K: RowKey>(
        &mut self,
        association: HasManyOf<R, C, K>,
    ) -> HasManyEdit<'_, R, C, K> {
        HasManyEdit::new(self, association)
    }

    /// Returns the hasOne operations of `association` on the parent.
    pub fn has_one<C: GuardedRepo, K: RowKey>(
        &mut self,
        association: HasOneOf<R, C, K>,
    ) -> HasOneEdit<'_, R, C, K> {
        HasOneEdit::new(self, association)
    }

    /// Returns the belongsTo operations of `association` on the parent.
    pub fn belongs_to<T: GuardedRepo, K: RowKey>(
        &mut self,
        association: BelongsToOf<R, T, K>,
    ) -> BelongsToEdit<'_, R, T, K> {
        BelongsToEdit::new(self, association)
    }

    /// Returns the many-to-many operations of `association` on the parent.
    pub fn belongs_to_many<J: GuardedRepo, T: GuardedRepo, K: RowKey, TK: RowKey>(
        &mut self,
        association: ManyToManyOf<R, J, T, K, TK>,
    ) -> ManyToManyEdit<'_, R, J, T, K, TK> {
        ManyToManyEdit::new(self, association)
    }

    /// Commits the edit and returns the parent row.
    ///
    /// If any operation of the edit returned `Err`, it rolls back and returns a `Db` error. If only
    /// children or links changed, it first advances the parent's `modified` like
    /// `RepoHandle::touch`, without the parent's save hooks and observers; without changes it
    /// writes nothing. Commit hooks run after the outermost commit.
    pub async fn finish(self) -> Result<E::Model, RepoError> {
        let RelationEdit {
            tx,
            mut parent,
            unchecked,
            options,
            written,
            changed,
            failed,
            ..
        } = self;
        if failed {
            return tx
                .finish(Err(DbErr::Custom(
                    "an association operation of this edit failed, so the edit was rolled back"
                        .to_string(),
                )
                .into()))
                .await;
        }
        if changed && !written {
            let touched = match row_key::<R>(&parent) {
                Some(id) => handle_on::<R>(&tx, unchecked, &options).touch(id).await,
                None => Err(DbErr::Custom("the parent row has no id".to_string()).into()),
            };
            match touched {
                Ok(model) => parent = model,
                Err(e) => return tx.finish(Err(e)).await,
            }
        }
        tx.commit().await?;
        Ok(parent)
    }

    async fn update_parent(&mut self, mut changes: E::ActiveModel) -> Result<E::Model, RepoError> {
        let pk = primary_column::<R>();
        let key: Value = self.parent.get(pk);
        match changes.get(pk).into_value() {
            Some(value) if value != key => {
                return Err(RepoError::ManagedColumn(pk.as_str().to_string()));
            }
            None => changes.try_set(pk, key)?,
            Some(_) => {}
        }
        let (model, written) = self.handle().save_row_written(changes, false).await?;
        self.written |= written;
        self.parent = model.clone();
        Ok(model)
    }

    fn handle(&self) -> RepoHandle<'_, R> {
        handle_on::<R>(&self.tx, self.unchecked, &self.options)
    }

    fn record<T>(&mut self, result: Result<T, RepoError>) -> Result<T, RepoError> {
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    // Ends a single-operation edit: `finish` after `Ok`, a rollback after `Err`.
    async fn conclude<T>(self, result: Result<T, RepoError>) -> Result<T, RepoError> {
        match result {
            Ok(value) => self.finish().await.map(|_| value),
            Err(e) => self.tx.finish(Err(e)).await,
        }
    }
}

impl<R: GuardedRepo> fmt::Debug for RelationEdit<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelationEdit")
            .field("repo", &<R as Repo>::repo_name())
            .field("parent", &self.parent)
            .field("new", &self.new)
            .field("written", &self.written)
            .field("changed", &self.changed)
            .field("failed", &self.failed)
            .finish_non_exhaustive()
    }
}

fn handle_on<'t, R: GuardedRepo>(
    ctx: &'t Context,
    unchecked: bool,
    options: &FindOptions,
) -> RepoHandle<'t, R> {
    let handle = ctx.repo::<R>().with_find_options(options.clone());
    if unchecked {
        handle.unchecked()
    } else {
        handle
    }
}

fn not_writable<R: GuardedRepo>(name: &str) -> RepoError {
    RepoError::Db(DbErr::Custom(format!(
        "{}: association {name} has a filter or a finder and cannot be written",
        <R as Repo>::repo_name()
    )))
}

async fn writable<'c, R: GuardedRepo, D: Association>(
    ctx: &'c Context,
    unchecked: bool,
    name: &str,
) -> Result<(&'c D, RelationInfo), RepoError> {
    let registered = resolve::<R, D>(ctx, name)?;
    let info = Association::info(registered);
    if info.filtered || info.finder {
        return Err(not_writable::<R>(name));
    }
    if !unchecked && !Association::usable(registered, ctx).await? {
        return Err(RepoError::Forbidden);
    }
    Ok((registered, info))
}

fn set_changed(repo: &str, name: &str, what: &str) -> RepoError {
    RepoError::Db(DbErr::Custom(format!("{repo}: association {name}: {what}")))
}

fn rows_of_parent<C: GuardedRepo>(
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

// Takes the rows of `set` in the order given, by `(input, key)`: a repeated input is `duplicate`
// and a key that is `None` or not in `set` is `not_found`, under `name.index`. Only when all are
// valid, rows of `set` left over are `incomplete` under `name`.
fn in_given_order<I: Eq + Hash, K: Eq + Hash, M>(
    messages: &Messages,
    name: &str,
    given: Vec<(I, Option<K>)>,
    mut set: HashMap<K, M>,
) -> Result<Vec<M>, RepoError> {
    let mut errors = FieldErrors::default();
    let mut seen: HashSet<I> = HashSet::new();
    let mut rows = Vec::with_capacity(given.len());
    for (index, (input, key)) in given.into_iter().enumerate() {
        let code = if !seen.insert(input) {
            "duplicate"
        } else if let Some(row) = key.and_then(|key| set.remove(&key)) {
            rows.push(row);
            continue;
        } else {
            "not_found"
        };
        errors.add(&format!("{name}.{index}"), code, &messages.text(code, &[]));
    }
    if errors.is_empty() && !set.is_empty() {
        errors.add(name, "incomplete", &messages.text("incomplete", &[]));
    }
    validation(errors).map(|()| rows)
}

// The order column of the child or join Repo of an association, numbered by `reorder`.
struct Positions<'a, C: GuardedRepo> {
    ctx: &'a Context,
    unchecked: bool,
    repo: &'static str,
    name: &'static str,
    column: ColumnOf<C>,
    parent_column: ColumnOf<C>,
}

impl<'a, C: GuardedRepo> Positions<'a, C> {
    fn open(
        ctx: &'a Context,
        unchecked: bool,
        repo: &'static str,
        name: &'static str,
        parent_column: ColumnOf<C>,
    ) -> Result<Self, RepoError> {
        let column = ctx
            .registry()
            .registered_meta::<C>()?
            .order_column
            .and_then(column_named::<C::Entity>)
            .ok_or_else(|| {
                RepoError::Db(DbErr::Custom(format!(
                    "{repo}: association {name} has no order column, so its rows cannot be reordered"
                )))
            })?;
        Ok(Self {
            ctx,
            unchecked,
            repo,
            name,
            column,
            parent_column,
        })
    }

    // Numbers `rows` from 1 in order and writes the rows whose number changes, in order.
    //
    // A unique index on (parent, position) would stop a swap, so those rows are first moved past
    // every position of the parent's rows, hidden ones included, with a bare UPDATE of the order
    // column. Then each is written through its Repo with the row as read before the move, so that
    // neither the Policy, the hooks nor the observers see the temporary position. The Repo's
    // update would check its Edit scope against the moved row, so every row to move is checked
    // against it before the move.
    async fn renumber(
        &self,
        parent: &RowId,
        rows: Vec<ModelOf<C>>,
        changed: &mut bool,
    ) -> Result<(), RepoError> {
        let mut wanted: HashMap<Key<C>, i32> = HashMap::with_capacity(rows.len());
        let mut moving = Vec::new();
        let mut moving_ids = Vec::new();
        for (index, row) in rows.into_iter().enumerate() {
            let position =
                <i32 as TryFrom<usize>>::try_from(index + 1).map_err(|_| self.no_room())?;
            let id = row_key::<C>(&row)
                .ok_or_else(|| DbErr::Custom("the row to reorder has no id".to_string()))?;
            wanted.insert(id.clone(), position);
            if row.get(self.column) != Value::from(position) {
                moving_ids.push(id);
                moving.push((row, position));
            }
        }
        if moving.is_empty() {
            return Ok(());
        }
        let handle = handle_of::<C>(self.ctx, self.unchecked);
        handle.lock_editable(moving_ids).await?;
        let used: Vec<Option<i32>> = <C::Entity as EntityTrait>::find()
            .select_only()
            .column(self.column)
            .filter(self.parent_column.eq(Value::from(parent)))
            .lock_exclusive()
            .into_tuple()
            .all(self.ctx.repo_conn().await?.db())
            .await?;
        // Below 0, the temporary positions could meet the final ones.
        let top = used.into_iter().flatten().max().unwrap_or(0).max(0);
        let aside: Vec<i32> = (1..=moving.len())
            .map(|rank| {
                <i32 as TryFrom<usize>>::try_from(rank)
                    .ok()
                    .and_then(|r| top.checked_add(r))
            })
            .collect::<Option<_>>()
            .ok_or_else(|| self.no_room())?;
        let pk = primary_column::<C>();
        for ((row, _), position) in moving.iter().zip(aside) {
            <C::Entity as EntityTrait>::update_many()
                .col_expr(self.column, Expr::value(position))
                .filter(pk.eq(row.get(pk)))
                .exec(self.ctx.repo_conn().await?.db())
                .await?;
        }
        *changed = true;
        for (row, position) in moving {
            let mut am = <<C::Entity as EntityTrait>::ActiveModel as ActiveModelTrait>::default();
            am.try_set(pk, row.get(pk))?;
            am.try_set(self.column, Value::from(position))?;
            handle.update_row_written_from(am, row).await?;
        }
        // Save hooks may have kept a row at its temporary position, or moved one.
        let now = <C::Entity as EntityTrait>::find()
            .filter(self.parent_column.eq(Value::from(parent)))
            .filter(pk.is_in(wanted.keys().cloned()))
            .lock_exclusive()
            .all(self.ctx.repo_conn().await?.db())
            .await?;
        let numbered = now.len() == wanted.len()
            && now.iter().all(|row| {
                row_key::<C>(row)
                    .and_then(|id| wanted.get(&id))
                    .is_some_and(|position| row.get(self.column) == Value::from(*position))
            });
        if !numbered {
            return Err(RepoError::Db(DbErr::Custom(format!(
                "{}: association {}: the positions changed while being reordered",
                self.repo, self.name
            ))));
        }
        Ok(())
    }

    fn no_room(&self) -> RepoError {
        RepoError::Db(DbErr::Custom(format!(
            "{}: association {}: the order column has no room to move the rows out of the way",
            self.repo, self.name
        )))
    }
}

//! The operations on the pairs of one parent row, and the writes of the join rows through the join
//! Dome.

use std::collections::HashSet;
use std::marker::PhantomData;

use sea_orm::{ActiveModelTrait, IdenStatic};

use super::targets::{Input, Write, distinct};
use crate::association::reference::foreign_key_values;
use crate::association::{BelongsToOf, ManyToManyOf, ReferenceCheck};
use crate::context::Context;
use crate::dome::Dome;
use crate::key::{ColumnKey, Key, RowId, RowKey};
use crate::marshal::WriteMode;
use crate::repo::relations::parent::ParentKey;
use crate::repo::relations::{keys_of_parent, require_all_seen};
use crate::repo::{Checked, KnownRefs, Repo, RepoError};
use crate::row::{ActiveModelOf, ColumnOf, ModelOf, is_primary, row_key, same_column};

// The registered declaration of a many-to-many, with the parent's value of its binding column.
pub(super) struct Links<'a, J: Dome, T: Dome, TK: ColumnKey> {
    pub(super) ctx: &'a Context,
    pub(super) parent: ParentKey<'a>,
    pub(super) parent_column: ColumnOf<J>,
    pub(super) target_column: ColumnOf<J>,
    pub(super) target_binding_key: Option<ColumnOf<T>>,
    // The column of `target_binding_key`, or the primary key.
    pub(super) target_binding: ColumnOf<T>,
    // The belongsTo of the join row to the parent and to the target, if it is the same declaration
    // from the other side.
    parent_ref: Option<&'a dyn ReferenceCheck>,
    target_ref: Option<&'a dyn ReferenceCheck>,
    _key: PhantomData<fn() -> TK>,
}

impl<'a, J: Dome, T: Dome, TK: ColumnKey> Links<'a, J, T, TK> {
    pub(super) fn of<D: Dome, K: ColumnKey>(
        ctx: &'a Context,
        registered: &ManyToManyOf<D, J, T, K, TK>,
        parent: &ModelOf<D>,
    ) -> Self {
        let binding = registered.binding_column();
        let parent_column = registered.foreign_key();
        let target_column = registered.target_foreign_key();
        let target_binding = registered.target_binding_column();
        Self {
            ctx,
            parent: ParentKey::of::<D>(ctx, registered.name(), parent, binding),
            parent_column,
            target_column,
            target_binding_key: registered.target_binding_key,
            target_binding,
            parent_ref: reference_to::<J, D, K>(ctx, parent_column, binding),
            target_ref: reference_to::<J, T, TK>(ctx, target_column, target_binding),
            _key: PhantomData,
        }
    }

    pub(super) fn join(&self) -> Repo<'a, J> {
        self.ctx.repo::<J>()
    }

    pub(super) async fn attach(&self, inputs: Vec<Input<J>>) -> Result<(), RepoError> {
        if inputs.is_empty() {
            return Ok(());
        }
        let parent = self.parent.require()?;
        let targets = self.targets(&parent, inputs).await?;
        let pairs = self.pairs(&parent, None).await?;
        let given: HashSet<&RowId> = targets
            .iter()
            .filter(|target| target.has_changes())
            .filter_map(|target| target.value.as_ref())
            .collect();
        let changing: HashSet<RowId> = pairs
            .iter()
            .filter_map(|pair| self.target_of(pair))
            .filter(|value| given.contains(value))
            .collect();
        let hidden = &changing - &self.visible_targets(&changing).await?;
        let writes = self.decide(targets, &pairs, &hidden).await?;
        self.write(&parent, writes).await
    }

    pub(super) async fn detach<K: RowKey>(&self, ids: Vec<K>) -> Result<(), RepoError> {
        if ids.is_empty() {
            return Ok(());
        }
        let parent = self.parent.require()?;
        // Two targets can have the same `binding_key` value.
        let mut seen = HashSet::new();
        let values: Vec<RowId> = self
            .targets(&parent, distinct(ids))
            .await?
            .into_iter()
            .filter_map(|target| target.value)
            .filter(|value| seen.insert(value.clone()))
            .collect();
        if values.is_empty() {
            return Ok(());
        }
        let pairs = self.current(&parent, Some(values.as_slice())).await?;
        for value in values {
            for id in self.keys_of(&pairs, &value) {
                self.remove_pair(id, &parent, Some(value.clone())).await?;
            }
        }
        Ok(())
    }

    // Concerns the join rows themselves, independent of the targets.
    pub(super) async fn detach_all(&self) -> Result<(), RepoError> {
        let Some(parent) = self.parent.value.as_ref() else {
            return Ok(());
        };
        let all = keys_of_parent::<J>(self.ctx, self.parent_column, parent).await?;
        let visible: HashSet<Key<J>> = self
            .pairs(parent, None)
            .await?
            .iter()
            .filter_map(row_key::<J>)
            .collect();
        require_all_seen(&all, |id| visible.contains(id))?;
        let mut ids: Vec<Key<J>> = all.into_iter().collect();
        ids.sort();
        for id in ids {
            self.remove_pair(id, parent, None).await?;
        }
        Ok(())
    }

    pub(super) async fn sync(&self, inputs: Vec<Input<J>>) -> Result<(), RepoError> {
        if inputs.is_empty() && self.parent.value.is_none() {
            return Ok(());
        }
        let parent = self.parent.require()?;
        let current = self.whole_set(&parent).await?;
        let targets = self.targets(&parent, inputs).await?;
        let wanted: HashSet<RowId> = targets
            .iter()
            .filter_map(|target| target.value.clone())
            .collect();
        // The caller sees the target of every current pair.
        let writes = self.decide(targets, &current, &HashSet::new()).await?;
        let mut left_out: Vec<(Key<J>, RowId)> = current
            .iter()
            .filter_map(|pair| Some((row_key::<J>(pair)?, self.target_of(pair)?)))
            .filter(|(_, value)| !wanted.contains(value))
            .collect();
        left_out.sort();
        for (id, value) in left_out {
            self.remove_pair(id, &parent, Some(value)).await?;
        }
        self.write(&parent, writes).await
    }

    pub(super) async fn update_join<K: RowKey>(
        &self,
        target: K,
        mut changes: Checked<J>,
    ) -> Result<ModelOf<J>, RepoError> {
        let parent = self.parent.value.as_ref().ok_or(RepoError::NotFound)?;
        let ids = [target.into_row_id()];
        let value = foreign_key_values::<T>(self.ctx, self.target_binding_key, &ids)
            .await?
            .pop()
            .flatten()
            .ok_or(RepoError::NotFound)?;
        let id = self
            .current(parent, Some(std::slice::from_ref(&value)))
            .await?
            .iter()
            .filter_map(row_key::<J>)
            .min()
            .ok_or(RepoError::NotFound)?;
        changes.agree(self.parent_column, &parent.column_value())?;
        changes.agree(self.target_column, &value.column_value())?;
        changes.check_key(&id)?;
        let member = [
            (self.parent_column, parent.clone()),
            (self.target_column, value),
        ];
        self.join()
            .update_member(id, changes, &member, || RepoError::NotFound)
            .await
    }

    // Join rows are deleted one by one from a list read first, and a hook of an earlier row may
    // have moved the join row `id` away from the parent or, if `target` is given, that target.
    async fn remove_pair(
        &self,
        id: Key<J>,
        parent: &RowId,
        target: Option<RowId>,
    ) -> Result<(), RepoError> {
        let mut member = vec![(self.parent_column, parent.clone())];
        member.extend(target.map(|value| (self.target_column, value)));
        self.join()
            .remove_member(id, &member, || self.parent.left())
            .await
    }

    // The references of the join rows to add that their saves need not check: the parent, checked
    // here once, and the targets. `decide` checked those by their primary key, so a value of another
    // column, read before that, may have changed since.
    async fn checked_refs(
        &self,
        parent: &RowId,
        writes: &[(usize, Write<J>)],
    ) -> Result<KnownRefs, RepoError> {
        let mut checked = KnownRefs::new();
        let adding: Vec<&RowId> = writes
            .iter()
            .filter_map(|(_, write)| match write {
                Write::Add(value, _) => Some(value),
                Write::Update(..) => None,
            })
            .collect();
        if adding.is_empty() {
            return Ok(checked);
        }
        if let Some(check) = self.parent_ref
            && check.check_exists(self.ctx, parent).await?
        {
            checked.insert((check.name(), parent.clone()));
        }
        if let Some(check) = self.target_ref
            && is_primary::<T>(self.target_binding)
        {
            checked.extend(
                adding
                    .into_iter()
                    .map(|value| (check.name(), value.clone())),
            );
        }
        Ok(checked)
    }

    // Adds or updates the join rows in order. Validation errors of a row are collected with the index
    // of its input and its column, and the other rows are still written; other errors return at once.
    // Once a statement in a hook has failed the transaction, the other rows would only add an error
    // that hides those collected.
    async fn write(&self, parent: &RowId, writes: Vec<(usize, Write<J>)>) -> Result<(), RepoError> {
        let checked = self.checked_refs(parent, &writes).await?;
        let join = self.join();
        let mut errors = self.input_errors();
        // A hook can refuse a row without telling an error.
        let mut refused = false;
        for (index, write) in writes {
            let written = match write {
                Write::Add(value, given) => {
                    let mut am = match given {
                        Some(am) => am,
                        None => {
                            let none = <ActiveModelOf<J> as ActiveModelTrait>::default();
                            Checked::new(self.ctx, none, WriteMode::Add)?
                        }
                    };
                    am.set_key(self.parent_column, parent.column_value())?;
                    am.set_key(self.target_column, value.column_value())?;
                    join.insert_row(am, &checked).await
                }
                // A hook of an earlier row may have moved the pair.
                Write::Update(id, value, changes) => {
                    let member = [
                        (self.parent_column, parent.clone()),
                        (self.target_column, value),
                    ];
                    let left = || self.parent.left();
                    join.update_member(id, changes, &member, left).await
                }
            };
            match written {
                Ok(_) => continue,
                Err(RepoError::Validation(e)) => errors.add_row(index, e),
                Err(RepoError::IndexedValidation { errors: nested, .. }) => {
                    errors.add_nested(index, nested);
                }
                Err(e) => return Err(e),
            }
            refused = true;
            if self.ctx.check_usable().is_err() {
                break;
            }
        }
        if refused {
            return Err(errors.into_error());
        }
        Ok(())
    }
}

// The belongsTo that a save of the join row checks for `foreign_key`, if it is to `binding` of `T`.
// One to another Dome of the same table may let the caller view other rows and is left to the save
// of each row.
fn reference_to<J: Dome, T: Dome, K: ColumnKey>(
    ctx: &Context,
    foreign_key: ColumnOf<J>,
    binding: ColumnOf<T>,
) -> Option<&dyn ReferenceCheck> {
    let check = ctx
        .registry()
        .meta_of::<J::Entity>()?
        .checked_reference(foreign_key.as_str())?;
    let belongs_to = check.as_any().downcast_ref::<BelongsToOf<J, T, K>>()?;
    same_column(belongs_to.binding_column(), binding).then_some(belongs_to)
}

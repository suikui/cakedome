//! The children of one parent row, read and written through the child Dome: what the hasMany and
//! hasOne operations share.

use std::collections::{HashMap, HashSet};

use sea_orm::{ActiveModelTrait, ColumnTrait};

use super::parent::ParentKey;
use super::{agree_with_id, keys_of_parent, read_parent, require_all_seen, takes_null, writable};
use crate::association::{Arity, HasOf};
use crate::context::Context;
use crate::dome::Dome;
use crate::key::{ColumnKey, Key, RowId};
use crate::marshal::WriteMode;
use crate::repo::{Checked, KnownRefs, Repo, RepoError};
use crate::row::{ActiveModelOf, ColumnOf, ModelOf, has_key, row_key};

// Reads the parent and runs `op` on the registered declaration of a hasMany or hasOne, as one write.
pub(super) async fn run_on_children<D: Dome, C: Dome, K: ColumnKey, A: Arity, R>(
    repo: &Repo<'_, D>,
    association: HasOf<D, C, K, A>,
    parent_id: &Key<D>,
    op: impl AsyncFnOnce(Children<'_, C>) -> Result<R, RepoError>,
) -> Result<R, RepoError> {
    let registered = writable::<D, HasOf<D, C, K, A>>(repo.context(), association.name())?;
    repo.write(async |repo| {
        let parent = read_parent(&repo, registered, parent_id).await?;
        op(Children::of(repo.context(), registered, &parent)).await
    })
    .await
}

// The input for a child, whose foreign key can only be that of the parent.
pub(super) fn checked_child<D: Dome, C: Dome, K: ColumnKey, A: Arity>(
    repo: &Repo<'_, D>,
    association: HasOf<D, C, K, A>,
    parent_id: &Key<D>,
    am: ActiveModelOf<C>,
    mode: WriteMode,
) -> Result<Checked<C>, RepoError> {
    let ctx = repo.context();
    let registered = writable::<D, HasOf<D, C, K, A>>(ctx, association.name())?;
    let mut child = Checked::new(ctx, am, mode)?;
    let binding = registered.binding_column();
    agree_with_id::<C, D>(&mut child, registered.foreign_key(), binding, parent_id)?;
    Ok(child)
}

// The registered declaration of a hasMany or hasOne, with the parent's value of its binding
// column.
pub(super) struct Children<'a, C: Dome> {
    ctx: &'a Context,
    pub(super) parent: ParentKey<'a>,
    fk: ColumnOf<C>,
}

impl<'a, C: Dome> Children<'a, C> {
    fn of<D: Dome, K: ColumnKey, A: Arity>(
        ctx: &'a Context,
        registered: &HasOf<D, C, K, A>,
        parent: &ModelOf<D>,
    ) -> Self {
        let binding = registered.binding_column();
        Self {
            ctx,
            parent: ParentKey::of::<D>(ctx, registered.name(), parent, binding),
            fk: registered.foreign_key(),
        }
    }

    fn repo(&self) -> Repo<'a, C> {
        self.ctx.repo::<C>()
    }

    pub(super) async fn insert(&self, am: Checked<C>) -> Result<ModelOf<C>, RepoError> {
        self.add(&self.parent.require()?, am).await
    }

    pub(super) async fn update(
        &self,
        id: Key<C>,
        mut changes: Checked<C>,
    ) -> Result<ModelOf<C>, RepoError> {
        let parent = self.require_child(&id).await?;
        changes.agree(self.fk, &parent.column_value())?;
        self.repo()
            .update_member(id, changes, &self.member(parent), || RepoError::NotFound)
            .await
    }

    pub(super) async fn delete(&self, id: Key<C>) -> Result<(), RepoError> {
        let parent = self.require_child(&id).await?;
        self.repo()
            .remove_member(id, &self.member(parent), || RepoError::NotFound)
            .await
    }

    pub(super) async fn delete_all(&self) -> Result<(), RepoError> {
        let Some(parent) = self.parent.value.clone() else {
            return Ok(());
        };
        let mut ids: Vec<Key<C>> = self.whole_set(&parent).await?.into_keys().collect();
        if ids.is_empty() {
            return Ok(());
        }
        ids.sort();
        let child = self.repo();
        let member = self.member(&parent);
        for id in ids {
            child
                .remove_member(id, &member, || self.parent.left())
                .await?;
        }
        Ok(())
    }

    pub(super) async fn nullify(&self, id: Key<C>) -> Result<(), RepoError> {
        let parent = self.require_child(&id).await?;
        if !takes_null::<C>(self.ctx, self.fk)? {
            return Err(self.parent.error("required"));
        }
        let mut am = <ActiveModelOf<C> as ActiveModelTrait>::default();
        am.try_set(self.fk, parent.column_value().as_null())?;
        let am = Checked::new(self.ctx, am, WriteMode::Edit)?;
        self.repo()
            .update_member(id, am, &self.member(parent), || RepoError::NotFound)
            .await?;
        Ok(())
    }

    // Inserts `am` as a child of `parent`, even if its primary key is set.
    pub(super) async fn add(
        &self,
        parent: &RowId,
        mut am: Checked<C>,
    ) -> Result<ModelOf<C>, RepoError> {
        let parent = parent.column_value();
        am.agree(self.fk, &parent)?;
        am.set_key(self.fk, parent)?;
        self.repo().insert_row(am, &KnownRefs::default()).await
    }

    // The children within the child Dome's `row_access(View)` and `before_find`. `only` narrows
    // them to the given key.
    pub(super) async fn current(
        &self,
        parent: &RowId,
        only: Option<&Key<C>>,
    ) -> Result<HashMap<Key<C>, ModelOf<C>>, RepoError> {
        let mut find = self
            .repo()
            .find()
            .for_association()
            .filter(self.fk.eq(parent.column_value()));
        if let Some(id) = only {
            find = find.filter(has_key::<C>(id.clone()));
        }
        Ok(find
            .models()
            .await?
            .into_iter()
            .filter_map(|model| Some((row_key::<C>(&model)?, model)))
            .collect())
    }

    // What a child of `parent` has in its foreign key.
    fn member(&self, parent: &RowId) -> [(ColumnOf<C>, RowId); 1] {
        [(self.fk, parent.clone())]
    }

    // The parent's value, or `NotFound` unless `id` is a current child. A hook can still move the
    // child when it is read again to be written, so the write compares its foreign key once more.
    async fn require_child(&self, id: &Key<C>) -> Result<&RowId, RepoError> {
        let parent = self.parent.value.as_ref().ok_or(RepoError::NotFound)?;
        let found = self.current(parent, Some(id)).await?;
        if !found.contains_key(id) {
            return Err(RepoError::NotFound);
        }
        Ok(parent)
    }

    // Every child of the parent, read from the table itself so that neither the child Dome's
    // `row_access` nor its `before_find` leaves one out.
    pub(super) async fn all(&self, parent: &RowId) -> Result<HashSet<Key<C>>, RepoError> {
        keys_of_parent::<C>(self.ctx, self.fk, parent).await
    }

    // The current children, if every child of the parent is one.
    async fn whole_set(&self, parent: &RowId) -> Result<HashMap<Key<C>, ModelOf<C>>, RepoError> {
        let all = self.all(parent).await?;
        let current = self.current(parent, None).await?;
        require_all_seen(&all, |id| current.contains_key(id))?;
        Ok(current)
    }
}

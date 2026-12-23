//! The children of one parent row, read and written through the child Dome: what the hasMany and
//! hasOne operations share.

use std::collections::{HashMap, HashSet};

use sea_orm::{ActiveModelTrait, ActiveValue, ColumnTrait, IdenStatic, Value};

use super::parent::ParentKey;
use super::{rows_of_parent, writable};
use crate::association::{Arity, HasOf};
use crate::context::Context;
use crate::dome::Dome;
use crate::key::{Key, RowId, RowKey};
use crate::repo::{KnownRefs, Removal, Repo, RepoError, UpdateOptions};
use crate::row::{ActiveModelOf, ColumnOf, ModelOf, check_key, primary_column, row_key};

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
    ctx: &'a Context,
    pub(super) parent: ParentKey<'a>,
    fk: ColumnOf<C>,
    pk: ColumnOf<C>,
}

impl<'a, C: Dome> Children<'a, C> {
    async fn open<D: Dome, K: RowKey, A: Arity>(
        ctx: &'a Context,
        association: HasOf<D, C, K, A>,
        parent: &ModelOf<D>,
    ) -> Result<Self, RepoError> {
        let name = association.name();
        let registered = writable::<D, HasOf<D, C, K, A>>(ctx, name).await?;
        Ok(Self {
            ctx,
            parent: ParentKey::of::<D>(ctx, name, parent, registered.binding_column()),
            fk: registered.foreign_key(),
            pk: primary_column::<C>(),
        })
    }

    fn handle(&self) -> Repo<'a, C> {
        self.ctx.repo::<C>()
    }

    pub(super) async fn insert(&self, am: ActiveModelOf<C>) -> Result<ModelOf<C>, RepoError> {
        let parent = self.parent.require()?;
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
        self.require_child(&id).await?;
        changes.try_set(self.pk, key)?;
        self.handle()
            .update_row(changes, UpdateOptions::skip_unchanged())
            .await
    }

    pub(super) async fn delete(&self, id: Key<C>) -> Result<(), RepoError> {
        self.require_child(&id).await?;
        self.handle().remove_row(id, Removal::Delete).await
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
        let child = self.handle();
        let member = [(self.fk, parent)];
        for id in ids {
            child
                .remove_member(id, &member, || self.parent.left())
                .await?;
        }
        Ok(())
    }

    pub(super) async fn release(&self, id: Key<C>) -> Result<(), RepoError> {
        self.require_child(&id).await?;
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
        self.handle().insert_row(am, &KnownRefs::default()).await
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

    // Locks the current child `id`, or returns `NotFound`.
    async fn require_child(&self, id: &Key<C>) -> Result<(), RepoError> {
        let parent = self.parent.value.as_ref().ok_or(RepoError::NotFound)?;
        let found = self.current(parent, Some(std::slice::from_ref(id))).await?;
        if !found.contains_key(id) {
            return Err(RepoError::NotFound);
        }
        Ok(())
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
            return Err(self.parent.error("required"));
        }
        let parent = self.parent.value.as_ref().ok_or(RepoError::NotFound)?;
        let mut am = <ActiveModelOf<C> as ActiveModelTrait>::default();
        am.try_set(self.pk, id.into())?;
        am.try_set(self.fk, Value::from(parent).as_null())?;
        self.handle()
            .update_row(am, UpdateOptions::default())
            .await?;
        Ok(())
    }
}

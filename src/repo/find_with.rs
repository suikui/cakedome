//! `FindWith`, a `Find` with associations contained and aggregates added: `all` reads the rows, then
//! loads and attaches the rest.

use crate::repo::GuardedRepo;
use std::any::TypeId;
use std::sync::Arc;

use sea_orm::sea_query::IntoCondition;

use super::aggregate::Aggregate;
use super::contain::{Containable, ErasedContain, Slot, load_all, validate_all};
use super::contain_by_name::default_contains;
use super::{Find, Loaded, RepoEntity, RepoError};
use crate::association::Association;
use crate::association::{Arity, HasManyOf, HasOf, Loadable, handle_of, registered};
use crate::key::RowKey;

/// A `Find` with associations contained; `all` reads the rows and the associations.
pub struct FindWith<'c, R: GuardedRepo> {
    pub(super) find: Find<'c, R>,
    contains: Vec<Arc<dyn ErasedContain<R>>>,
    defaults: bool,
    aggregates: Vec<Aggregate<R>>,
}

impl<'c, R, E> FindWith<'c, R>
where
    R: GuardedRepo<Entity = E>,
    E: RepoEntity,
{
    pub(super) fn new(find: Find<'c, R>) -> Self {
        Self {
            find,
            contains: Vec::new(),
            defaults: false,
            aggregates: Vec::new(),
        }
    }

    /// Adds the associations of `default_contain`, silently dropping levels the caller cannot view
    /// (not dropped when `unchecked`). `all` fails with `RepoError::Db` if a name is also contained
    /// explicitly.
    pub fn contain_default(mut self) -> Self {
        self.defaults = true;
        self
    }

    /// Adds an association to contain.
    pub fn contain<A: Containable<R>>(mut self, association: A) -> Self {
        self.contains.push(Arc::new(Slot(association)));
        self
    }

    /// Same as `Find::has`.
    pub fn has<A: Loadable<R> + Association>(mut self, association: A) -> Self {
        self.find = self.find.has(association);
        self
    }

    /// Same as `Find::has_where`.
    pub fn has_where<A: Loadable<R> + Association>(
        mut self,
        association: A,
        condition: impl IntoCondition,
    ) -> Self {
        self.find = self.find.has_where(association, condition);
        self
    }

    /// Same as `Find::doesnt_have`.
    pub fn doesnt_have<A: Loadable<R> + Association>(mut self, association: A) -> Self {
        self.find = self.find.doesnt_have(association);
        self
    }

    /// Same as `Find::with_count`.
    pub fn with_count<T: GuardedRepo, K: RowKey>(self, association: HasManyOf<R, T, K>) -> Self {
        self.aggregate(association, true)
    }

    /// Same as `Find::with_exists`.
    pub fn with_exists<T: GuardedRepo, K: RowKey, C: Arity>(
        self,
        association: HasOf<R, T, K, C>,
    ) -> Self {
        self.aggregate(association, false)
    }

    fn aggregate<T: GuardedRepo, K: RowKey, C: Arity>(
        mut self,
        association: HasOf<R, T, K, C>,
        count: bool,
    ) -> Self {
        let name = association.name();
        let declaration = TypeId::of::<HasOf<R, T, K, C>>();
        let index = match self
            .aggregates
            .iter()
            .position(|a| a.name == name && a.declaration == declaration)
        {
            Some(index) => index,
            None => {
                match registered::<R, HasOf<R, T, K, C>>(self.find.ctx, name) {
                    Ok(association) => self.find.aggregated.push(association),
                    Err(error) => {
                        self.find.relation_error.get_or_insert(error);
                    }
                }
                self.aggregates.push(Aggregate {
                    name,
                    declaration,
                    aggregate: Arc::new(association),
                    count: false,
                    exists: false,
                });
                self.aggregates.len() - 1
            }
        };
        let aggregate = &mut self.aggregates[index];
        if count {
            aggregate.count = true;
        } else {
            aggregate.exists = true;
        }
        self
    }

    /// Reads the rows `size` at a time in ascending primary key order, through `Chunks::next_page`.
    ///
    /// Each page is read like `all` (checks, `contain` and aggregates included) with
    /// `primary key > the last key read`, the primary key order and `LIMIT size` added: keyset
    /// paging, so deleting rows already read does not shift the next page. The order `before_find`
    /// adds is not used; its conditions are.
    ///
    /// Returns `RepoError::Db` if `size` is 0 or `order_by`, `limit` or `offset` is set, and the
    /// error of a wrong declaration given to `has`, `with_count` and the like.
    ///
    /// ```text
    /// let mut chunks = ctx.repo::<OrdersRepo>()
    ///     .find()
    ///     .contain(OrdersRepo::ITEMS)
    ///     .chunk_by_id(100)?;
    /// while let Some(page) = chunks.next_page().await? {
    ///     for order in &page {
    ///         // ...
    ///     }
    /// }
    /// ```
    pub fn chunk_by_id(self, size: u64) -> Result<super::Chunks<'c, R>, RepoError> {
        super::Chunks::new(self, size)
    }

    /// Copies the query for a page of `Chunks`.
    pub(super) fn duplicate(&self) -> Self {
        Self {
            find: self.find.duplicate(),
            contains: self.contains.clone(),
            defaults: self.defaults,
            aggregates: self.aggregates.clone(),
        }
    }

    /// Reads the rows (with the checks of `Find::all`) and attaches each contained association and
    /// the aggregates of `with_count` and `with_exists`.
    pub async fn all(self) -> Result<Vec<Loaded<E::Model>>, RepoError> {
        let ctx = self.find.ctx;
        let unchecked = self.find.unchecked;
        let mut contains = self.contains;
        if self.defaults {
            contains.extend(default_contains::<R>(ctx, unchecked).await?);
        }
        validate_all(&contains)?;
        let rows = self.find.all().await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let handle = handle_of::<R>(ctx, unchecked);
        let mut rows = load_all(
            &handle,
            &contains,
            rows.into_iter().map(Loaded::new).collect(),
        )
        .await?;
        for aggregate in &self.aggregates {
            let counts = aggregate.aggregate.counts(ctx, unchecked, &rows).await?;
            for (row, count) in rows.iter_mut().zip(counts) {
                let key = (aggregate.name, aggregate.declaration);
                if aggregate.count {
                    row.set_count(key, count);
                }
                if aggregate.exists {
                    row.set_exists(key, count > 0);
                }
            }
        }
        Ok(rows)
    }
}

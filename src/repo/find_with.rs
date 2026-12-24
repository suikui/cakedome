//! `FindWith`, a `Find` with associations contained and aggregates added: `all` reads the rows, then
//! loads and attaches the rest.

use std::any::TypeId;
use std::sync::Arc;

use super::aggregate::Aggregate;
use super::contain::{Containable, ErasedContain, check_all, load_all, validate_all};
use super::default_contain::default_contains;
use super::{Chunks, Find, Loaded, Plain, RepoError};
use crate::association::sealed::Sealed;
use crate::association::{Arity, HasManyOf, HasOf, registered_association};
use crate::dome::{Dome, DomeEntity};
use crate::key::RowKey;

/// A `Find` after `contain`, `contain_default`, `with_count` or `with_exists`; `all` reads the rows
/// and the associations.
pub type FindWith<'c, D> = Find<'c, D, Contained<D>>;

/// `Find::all` returns `Loaded` rows, with the associations and the aggregates.
pub struct Contained<D: Dome> {
    contains: Vec<Arc<dyn ErasedContain<D>>>,
    defaults: bool,
    aggregates: Vec<Aggregate<D>>,
}

impl<D: Dome> Clone for Contained<D> {
    fn clone(&self) -> Self {
        Self {
            contains: self.contains.clone(),
            defaults: self.defaults,
            aggregates: self.aggregates.clone(),
        }
    }
}

/// `Plain` or `Contained`. `pub` for the methods of `Find`; the module is private. Sealed: cannot be
/// implemented outside cakedome.
pub trait IntoContained<D: Dome>: Sealed {
    #[doc(hidden)]
    fn into_contained(self) -> Contained<D>;
}

impl Sealed for Plain {}

impl<D: Dome> IntoContained<D> for Plain {
    fn into_contained(self) -> Contained<D> {
        Contained {
            contains: Vec::new(),
            defaults: false,
            aggregates: Vec::new(),
        }
    }
}

impl<D: Dome> Sealed for Contained<D> {}

impl<D: Dome> IntoContained<D> for Contained<D> {
    fn into_contained(self) -> Self {
        self
    }
}

impl<'c, D, E, R> Find<'c, D, R>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
    R: IntoContained<D>,
{
    fn contained(self) -> FindWith<'c, D> {
        Find {
            query: self.query,
            error: self.error,
            read: self.read.into_contained(),
        }
    }

    /// Reads with `association` contained. Conditions, ordering, limits and the like can be set
    /// before or after this.
    ///
    /// Before reading any row, `all` fails with `Usage` if the declaration does not match the
    /// registry, and with `Forbidden` if the association is not usable (see `Dome::column_access`).
    /// The same goes for every association nested in it. `can(View)` of this Dome comes first.
    pub fn contain<A: Containable<D>>(self, association: A) -> FindWith<'c, D> {
        let mut find = self.contained();
        find.read.contains.push(association.into_contain());
        find
    }

    /// Reads with the associations of `Dome::default_contain` contained, silently dropping levels
    /// the caller cannot view; `contain` can add more.
    /// `all` fails with `RepoError::Usage` if a name is also contained explicitly.
    pub fn contain_default(self) -> FindWith<'c, D> {
        let mut find = self.contained();
        find.read.defaults = true;
        find
    }

    /// Reads with the number of rows of the hasMany `association` per row, for `Loaded::count`.
    ///
    /// Uses the association registered on this Dome under the same name and type (otherwise
    /// `RepoError::Usage`). Before reading any row, `all`, `count` and `subquery` fail with
    /// `Forbidden` if the association is not usable. The children are counted with their
    /// `row_access`, soft delete, `before_find` and the association `filter` and `finder`, in one
    /// statement per association for every 30,000 rows. A child belongs to a row when the DB finds
    /// their key columns equal, as in `has`.
    /// These statements are apart from that of the rows, so read inside `Context::begin_with` when
    /// both must see the same point in time.
    pub fn with_count<T: Dome, K: RowKey>(
        self,
        association: HasManyOf<D, T, K>,
    ) -> FindWith<'c, D> {
        self.contained().aggregate(association, true)
    }

    /// Reads whether each row has a row of the hasMany or hasOne `association`, for
    /// `Loaded::exists`. Checked and read like `with_count`; with both on one association, one
    /// statement serves the two.
    pub fn with_exists<T: Dome, K: RowKey, C: Arity>(
        self,
        association: HasOf<D, T, K, C>,
    ) -> FindWith<'c, D> {
        self.contained().aggregate(association, false)
    }

    /// Reads the rows `size` at a time in ascending primary key order, through `Chunks::next_page`.
    ///
    /// Each page is read like `all` (checks, `contain` and aggregates included) with
    /// `primary key > the last key read`, the primary key order and `LIMIT size` added: keyset
    /// paging, so deleting rows already read does not shift the next page. The order `before_find`
    /// adds is not used; its conditions are. The rows are `Loaded`, also without `contain`.
    ///
    /// Returns `RepoError::Usage` if `size` is 0 or `order_by`, `limit` or `offset` is set, and the
    /// error of a wrong declaration given to `has`, `with_count` and the like.
    ///
    /// ```text
    /// let mut chunks = ctx.repo::<OrdersDome>()
    ///     .find()
    ///     .contain(OrdersDome::ITEMS)
    ///     .chunk_by_id(100)?;
    /// while let Some(page) = chunks.next_page().await? {
    ///     for order in &page {
    ///         // ...
    ///     }
    /// }
    /// ```
    pub fn chunk_by_id(self, size: u64) -> Result<Chunks<'c, D>, RepoError> {
        Chunks::new(self.contained(), size)
    }
}

impl<'c, D, E> Find<'c, D, Contained<D>>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    fn aggregate<T: Dome, K: RowKey, C: Arity>(
        mut self,
        association: HasOf<D, T, K, C>,
        count: bool,
    ) -> Self {
        let name = association.name();
        let declaration = TypeId::of::<HasOf<D, T, K, C>>();
        let aggregates = &mut self.read.aggregates;
        let index = match aggregates
            .iter()
            .position(|a| a.name == name && a.declaration == declaration)
        {
            Some(index) => index,
            None => {
                match registered_association::<D, HasOf<D, T, K, C>>(self.query.ctx, name) {
                    Ok(association) => self.query.aggregated.push(association),
                    Err(error) => {
                        self.error.get_or_insert(error);
                    }
                }
                aggregates.push(Aggregate {
                    name,
                    declaration,
                    aggregate: Arc::new(association),
                    count: false,
                    exists: false,
                });
                aggregates.len() - 1
            }
        };
        let aggregate = &mut aggregates[index];
        if count {
            aggregate.count = true;
        } else {
            aggregate.exists = true;
        }
        self
    }

    /// Reads the rows (with the checks of `all` without `contain`) and attaches each contained
    /// association and the aggregates of `with_count` and `with_exists`.
    pub async fn all(self) -> Result<Vec<Loaded<E::Model>>, RepoError> {
        let Find { query, error, read } = self;
        let ctx = query.ctx;
        let mut find: Find<'c, D> = Find {
            query,
            error,
            read: Plain,
        };
        // Before the permission methods of the associated Domes run.
        find.authorize().await?;
        let mut contains = read.contains;
        if read.defaults {
            contains.extend(default_contains::<D>(ctx).await?);
        }
        validate_all(&contains)?;
        check_all(ctx, &contains).await?;
        let rows = find.all().await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let rows = rows.into_iter().map(Loaded::new).collect();
        let mut rows = load_all(ctx, &contains, rows).await?;
        for aggregate in &read.aggregates {
            let counts = aggregate.aggregate.counts(ctx, &rows).await?;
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

    /// Returns the first of the rows `all` would return, or `None` if there is none. Reads one row,
    /// as without `contain`, and the associations and aggregates of that row only.
    pub async fn first(self) -> Result<Option<Loaded<E::Model>>, RepoError> {
        Ok(self.limit(1).all().await?.pop())
    }
}

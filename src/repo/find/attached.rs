//! What a `Find` attaches to the rows it reads: the associations of `contain`, `contain_path` and
//! `contain_default` and the counts of `with_count` and `with_exists`.

use std::any::TypeId;
use std::sync::Arc;

use super::Find;
use crate::association::{Arity, HasManyOf, HasOf, registered_association};
use crate::context::Context;
use crate::dome::{Dome, DomeEntity};
use crate::key::ColumnKey;
use crate::repo::aggregate::Aggregate;
use crate::repo::contain::{Containable, ErasedContain};
use crate::repo::{Loaded, RepoError};
use crate::row::ModelOf;

pub(in crate::repo) struct Attached<D: Dome> {
    pub(super) contains: Vec<Arc<dyn ErasedContain<D>>>,
    /// The paths of `contain_path`, as given.
    pub(super) paths: Vec<String>,
    /// Whether to read the associations of `Dome::default_contain`.
    pub(super) defaults: bool,
    pub(super) aggregates: Vec<Aggregate<D>>,
}

impl<D: Dome> Attached<D> {
    pub(super) fn none() -> Self {
        Self {
            contains: Vec::new(),
            paths: Vec::new(),
            defaults: false,
            aggregates: Vec::new(),
        }
    }
}

impl<D: Dome> Clone for Attached<D> {
    fn clone(&self) -> Self {
        Self {
            contains: self.contains.clone(),
            paths: self.paths.clone(),
            defaults: self.defaults,
            aggregates: self.aggregates.clone(),
        }
    }
}

impl<D, E> Find<'_, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    /// Reads with `association` contained. Conditions, ordering, limits and the like can be set
    /// before or after this.
    ///
    /// Before reading any row, `all` fails with `Usage` if the declaration does not match the
    /// registry or the name is contained twice, and with `Forbidden` if the association is not
    /// usable (see `Dome::column_access`). The same goes for every association nested in it.
    /// `Usage` comes before `can(View)` of this Dome, and `Forbidden` for an association after it.
    pub fn contain<A: Containable<D>>(mut self, association: A) -> Self {
        self.attached.contains.push(association.into_contain());
        self
    }

    /// Reads with the associations that `path` names contained: names of declarations, joined with
    /// `.`. For names that are only known while the program runs, such as those a user chooses.
    ///
    /// ```text
    /// let rows = ctx.repo::<OrdersDome>()
    ///     .find()
    ///     .contain_path("customer")
    ///     .contain_path("items.product")
    ///     .all()
    ///     .await?;
    /// let items = rows[0].related(OrdersDome::ITEMS)?;
    /// ```
    ///
    /// `items.product` reads the items too. Paths with the same beginning, also those of
    /// `contain_default`, read what they share once.
    ///
    /// After `can(View)` of this Dome and the check that the associations given to `contain` are usable,
    /// and before reading any row, `all` fails with
    ///
    /// - `Usage` if the path starts with the name of an association given to `contain`, which may
    ///   have conditions of its own.
    /// - `UnknownPath` if a name is empty, is not that of an association there, or is that of one that is
    ///   not usable (see `Dome::column_access`), and if there are more than 10 names. `contain` gives
    ///   `Forbidden` for one that is not usable. Here the user may have chosen the name, and another
    ///   error would tell that it exists.
    ///
    /// **Keep a list of the names that a user may choose in the application.** Every parent has its own
    /// copy of the rows read, so within the 10 names, associations that refer to each other, such as
    /// `items.order.items.order`, can still use up the memory.
    pub fn contain_path(mut self, path: &str) -> Self {
        self.attached.paths.push(path.to_string());
        self
    }

    /// Reads with the associations of `Dome::default_contain` contained, silently dropping levels
    /// the caller cannot view; `contain` and `contain_path` can add more.
    /// `all` fails with `RepoError::Usage` if a name is also given to `contain`, even one the caller
    /// cannot view.
    pub fn contain_default(mut self) -> Self {
        self.attached.defaults = true;
        self
    }

    /// Reads with the number of rows of the hasMany `association` per row, for `Loaded::count` and,
    /// as `{name}_count`, `Repo::to_json`, which fails if something else has that name.
    ///
    /// Uses the association registered on this Dome under the same name and type (otherwise
    /// `RepoError::Usage`). Before reading any row, `all`, `count` and `subquery` fail with
    /// `Forbidden` if the association is not usable. The children are counted with their
    /// `row_access`, soft delete, `before_find` and the association `filter` and `finder`, in one
    /// statement per association for every 30,000 rows, or every 300 if the primary key has several
    /// columns. A child belongs to a row when the DB finds their key columns equal, as in `has`.
    /// These statements are apart from that of the rows, so read inside `Context::begin_with` when
    /// both must see the same point in time.
    pub fn with_count<T: Dome, K: ColumnKey>(self, association: HasManyOf<D, T, K>) -> Self {
        self.aggregate(association, true)
    }

    /// Reads whether each row has a row of the hasMany or hasOne `association`, for
    /// `Loaded::exists` and, as `{name}_exists`, `Repo::to_json`, which fails if something else has
    /// that name. Checked and read like `with_count`; with both on one association, one statement
    /// serves the two.
    pub fn with_exists<T: Dome, K: ColumnKey, C: Arity>(
        self,
        association: HasOf<D, T, K, C>,
    ) -> Self {
        self.aggregate(association, false)
    }

    fn aggregate<T: Dome, K: ColumnKey, C: Arity>(
        mut self,
        association: HasOf<D, T, K, C>,
        count: bool,
    ) -> Self {
        let name = association.name();
        let declaration = TypeId::of::<HasOf<D, T, K, C>>();
        let aggregates = &mut self.attached.aggregates;
        let index = match aggregates
            .iter()
            .position(|a| a.name == name && a.declaration == declaration)
        {
            Some(index) => index,
            None => {
                match registered_association::<D, HasOf<D, T, K, C>>(self.query.ctx, name) {
                    Ok(association) => self.query.used.push(association),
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
}

pub(super) async fn attach_aggregates<D: Dome>(
    ctx: &Context,
    aggregates: &[Aggregate<D>],
    rows: &mut [Loaded<ModelOf<D>>],
) -> Result<(), RepoError> {
    for aggregate in aggregates {
        let counts = aggregate.aggregate.counts(ctx, rows).await?;
        for (row, count) in rows.iter_mut().zip(counts) {
            if aggregate.count {
                row.set_count(aggregate.name, aggregate.declaration, count);
            }
            if aggregate.exists {
                row.set_exists(aggregate.name, aggregate.declaration, count > 0);
            }
        }
    }
    Ok(())
}

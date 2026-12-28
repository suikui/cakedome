//! `Chunks`: reading rows page by page in primary key order, created by `chunk_by_id`.

use sea_orm::{ColumnTrait, Condition};

use super::entry::key_of;
use super::{Find, Loaded, RepoError};
use crate::dome::Dome;
use crate::key::Key;
use crate::row::{ModelOf, key_values, primary_columns};

/// Pages of rows in ascending primary key order (keyset paging), created by `Find::chunk_by_id`.
///
/// Each page holds up to `size` rows and is read like `Find::all`: the same checks, `contain`
/// and aggregates. The order `before_find` adds is not used.
///
/// ```text
/// let mut chunks = ctx.repo::<OrdersDome>().find().chunk_by_id(100)?;
/// while let Some(page) = chunks.next_page().await? {
///     // ...
/// }
/// ```
pub struct Chunks<'c, D: Dome> {
    find: Find<'c, D>,
    size: u64,
    /// Primary key of the last row read.
    last: Option<Key<D>>,
    done: bool,
}

impl<'c, D: Dome> Chunks<'c, D> {
    pub(super) fn new(mut find: Find<'c, D>, size: u64) -> Result<Self, RepoError> {
        if size == 0 {
            return Err(RepoError::usage(
                "chunk_by_id: the page size must be greater than 0",
            ));
        }
        let query = &find.query;
        if !query.orders.is_empty() || query.limit.is_some() || query.offset.is_some() {
            return Err(RepoError::usage(
                "chunk_by_id: pages follow the primary key, so order_by, limit and offset cannot be set",
            ));
        }
        if let Some(error) = find.error.take() {
            return Err(error);
        }
        Ok(Self {
            find,
            size,
            last: None,
            done: false,
        })
    }

    // `new` has already returned the error, so there is none to copy.
    fn copy_find(&self) -> Find<'c, D> {
        Find {
            query: self.find.query.clone(),
            error: None,
            attached: self.find.attached.clone(),
        }
    }

    /// Reads the next page. Returns `None` once a page has no rows, and from then on without
    /// reading.
    pub async fn next_page(&mut self) -> Result<Option<Vec<Loaded<ModelOf<D>>>>, RepoError> {
        if self.done {
            return Ok(None);
        }
        let mut page = self.copy_find().limit(self.size);
        if let Some(last) = &self.last {
            page = page.filter(after::<D>(last.clone()));
        }
        for column in primary_columns::<D>() {
            page = page.order_by_asc(column);
        }
        page.query.drop_found_orders = true;
        let rows = page.all().await?;
        match rows.last() {
            Some(row) => {
                self.last = Some(key_of::<D>(row.model())?);
                Ok(Some(rows))
            }
            None => {
                self.done = true;
                Ok(None)
            }
        }
    }
}

/// The condition of the rows that follow the key `last` in ascending order: for two columns,
/// `a > 1 OR (a = 1 AND b > 2)`.
fn after<D: Dome>(last: Key<D>) -> Condition {
    let mut after = Condition::any();
    let mut same = Condition::all();
    for (column, value) in key_values::<D>(last) {
        after = after.add(same.clone().add(column.gt(value.clone())));
        same = same.add(column.eq(value));
    }
    after
}

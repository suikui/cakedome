//! `Chunks`: reading rows page by page in primary key order, created by `chunk_by_id`.

use sea_orm::{ColumnTrait, ModelTrait, Value};

use super::{Find, FindWith, Loaded, RepoError};
use crate::dome::Dome;
use crate::row::{ModelOf, primary_column};

/// Pages of rows in ascending primary key order (keyset paging), created by `Find::chunk_by_id`.
///
/// Each page holds up to `size` rows and is read like `FindWith::all`: the same checks, `contain`
/// and aggregates. The order `before_find` adds is not used.
///
/// ```text
/// let mut chunks = ctx.repo::<OrdersDome>().find().chunk_by_id(100)?;
/// while let Some(page) = chunks.next_page().await? {
///     // ...
/// }
/// ```
pub struct Chunks<'c, D: Dome> {
    find: FindWith<'c, D>,
    size: u64,
    /// Primary key of the last row read.
    last: Option<Value>,
    done: bool,
}

impl<'c, D: Dome> Chunks<'c, D> {
    pub(super) fn new(mut find: FindWith<'c, D>, size: u64) -> Result<Self, RepoError> {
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
    fn copy_find(&self) -> FindWith<'c, D> {
        Find {
            query: self.find.query.clone(),
            error: None,
            read: self.find.read.clone(),
        }
    }

    /// Reads the next page. Returns `None` once a page has no rows, and from then on without
    /// reading.
    pub async fn next_page(&mut self) -> Result<Option<Vec<Loaded<ModelOf<D>>>>, RepoError> {
        if self.done {
            return Ok(None);
        }
        let key = primary_column::<D>();
        let mut page = self.copy_find();
        if let Some(last) = &self.last {
            page = page.filter(key.gt(last.clone()));
        }
        page = page.order_by_asc(key).limit(self.size);
        page.query.drop_found_orders = true;
        let rows = page.all().await?;
        match rows.last() {
            Some(row) => {
                self.last = Some(row.model().get(key));
                Ok(Some(rows))
            }
            None => {
                self.done = true;
                Ok(None)
            }
        }
    }
}

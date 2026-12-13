//! `Chunks`: reading rows page by page in primary key order, created by `chunk_by_id`.

use sea_orm::{ColumnTrait, DbErr, ModelTrait, Value};

use super::{FindWith, GuardedRepo, Loaded, RepoError};
use crate::association::{ModelOf, primary_column};

/// Pages of rows in ascending primary key order (keyset paging), created by
/// `FindWith::chunk_by_id` or `Find::chunk_by_id`.
///
/// Each page holds up to `size` rows and is read like `FindWith::all`: the same checks, `contain`
/// and aggregates. The order `before_find` adds is not used.
///
/// ```text
/// let mut chunks = ctx.repo::<OrdersRepo>().find().chunk_by_id(100)?;
/// while let Some(page) = chunks.next_page().await? {
///     // ...
/// }
/// ```
pub struct Chunks<'c, R: GuardedRepo> {
    query: FindWith<'c, R>,
    size: u64,
    /// Primary key of the last row read.
    last: Option<Value>,
    done: bool,
}

impl<'c, R: GuardedRepo> Chunks<'c, R> {
    pub(super) fn new(mut query: FindWith<'c, R>, size: u64) -> Result<Self, RepoError> {
        if size == 0 {
            return Err(invalid("the page size must be greater than 0"));
        }
        let find = &mut query.find;
        if !find.orders.is_empty() || find.limit.is_some() || find.offset.is_some() {
            return Err(invalid(
                "pages follow the primary key, so order_by, limit and offset cannot be set",
            ));
        }
        if let Some(error) = find.relation_error.take() {
            return Err(error);
        }
        Ok(Self {
            query,
            size,
            last: None,
            done: false,
        })
    }

    /// Reads the next page. Returns `None` once a page has no rows, and from then on without
    /// reading.
    pub async fn next_page(&mut self) -> Result<Option<Vec<Loaded<ModelOf<R>>>>, RepoError> {
        if self.done {
            return Ok(None);
        }
        let key = primary_column::<R>();
        let mut page = self.query.duplicate();
        if let Some(last) = &self.last {
            page.find = page.find.filter(key.gt(last.clone()));
        }
        page.find = page.find.order_by_asc(key).limit(self.size);
        page.find.drop_found_orders = true;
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

fn invalid(reason: &str) -> RepoError {
    RepoError::Db(DbErr::Custom(format!("chunk_by_id: {reason}")))
}

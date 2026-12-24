//! Conversion of the column values of one row from JSON.

use sea_orm::ActiveModelTrait;
use serde_json::{Map, Value as Json};

use super::Repo;
use crate::dome::{Dome, DomeEntity};
use crate::key::Key;
use crate::marshal::{FieldErrors, WriteMode, try_from_json};
use crate::policy::Action;
use crate::repo::RepoError;
use crate::repo::guard::authorize;
use crate::row::primary_column;

impl<D, E> Repo<'_, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    /// Converts the column values of one row from JSON, without saving them. With `None` they are
    /// a new row, with `Some` a change of the row with that primary key, which is not read here.
    ///
    /// Save the result, changed in code if needed, with `insert` for a new row and with `update`
    /// for a change, or `save_if` to change the row only under a condition. Do not pass a new row to
    /// `save`: one with a string primary key already has its key here, so it would be taken for an
    /// update and overwrite a row that has the key, or be `NotFound` without one. `insert` returns a
    /// `unique` error for such a row.
    ///
    /// ```text
    /// let mut am = repo.patch(Some(id), &columns).await?;   // does not save
    /// am.note = Set(Some("added in code".into()));
    /// let saved = repo.update(id, am).await?;
    ///
    /// let am = repo.patch(None, &columns).await?;
    /// let added = repo.insert(am).await?;
    /// ```
    ///
    /// A key of `columns` is a column name and nothing else. An application whose requests wrap the
    /// columns or carry more beside them (associated rows, the expected update time) takes them
    /// apart first: associations have their own operations, and a condition goes to `save_if`. For a
    /// row that `has_many(..).insert` or `has_one(..).insert` saves, make the foreign key `read_only`
    /// in `Dome::column_access`: it is then neither required nor accepted here, and the operation sets
    /// it.
    ///
    /// Checks `can(Add)` or `can(Edit)`, then the column permissions, then converts the values. A
    /// change has its primary key `Set`. A column left out stays as it is on an update. On an
    /// insert it gets its default; without one it is an error (`required`) unless NULL is allowed.
    /// Two columns get neither: one the caller cannot enter, which is left to `before_save` or the
    /// DB, and the primary key, which may still come from `Dome::new_key`.
    ///
    /// Every column is checked, and the errors on the input are returned together as
    /// `RepoError::Validation`:
    ///
    /// - `unknown`: no such column or a hidden one, also the name of an association.
    /// - `read_only`: a column the caller cannot enter: one that is managed or not writable, a
    ///   virtual field, and the primary key, except a string one of a new row. `Repo::schema` tells
    ///   which ones can be entered.
    /// - `required`: null, or an empty string for a string column, where NULL is not allowed. Where
    ///   it is, the empty string becomes NULL.
    /// - `type`: a value of the wrong type, a NUL character in a string or anywhere in json, or a
    ///   decimal with more digits than `Decimal` holds (about 28).
    /// - `max_length`: a string longer than its column, or TEXT over 65,535 bytes.
    /// - `decimal_places`: a fraction longer than `scale`; `max_digits`: an integer part longer than
    ///   `precision - scale`. Nothing is rounded, and trailing zeros do not count.
    ///
    /// The types take these values:
    ///
    /// - Integers: a JSON integer in range. double: any JSON number.
    /// - decimal: `-?[0-9]+(\.[0-9]+)?` as a string or a number.
    /// - Dates: `YYYY-MM-DD`. Datetimes: RFC 3339 with an offset, converted to UTC and truncated to
    ///   microseconds, but not the leap second 60. The year of both, in UTC, is 1 to 9999.
    /// - UUID: a string of 36 characters with hyphens or 32 without, in any case.
    /// - json: an object or an array.
    pub async fn patch(
        &self,
        id: Option<Key<D>>,
        columns: &Map<String, Json>,
    ) -> Result<E::ActiveModel, RepoError> {
        let (mode, action) = match id {
            Some(_) => (WriteMode::Edit, Action::Edit),
            None => (WriteMode::Add, Action::Add),
        };
        authorize::<D>(self.ctx, action).await?;
        let registry = self.ctx.registry();
        let meta = registry.registered_meta::<D>()?;
        let access = self.column_access().await?;
        let messages = registry.messages();
        // Virtual fields are taken out so that `try_from_json` does not report them as unknown
        // columns.
        let mut columns = columns.clone();
        let mut refused = FieldErrors::default();
        for v in &meta.virtual_fields {
            if columns.remove(v.name).is_some() {
                let code = if access.can_read_named(v.name) {
                    "read_only"
                } else {
                    "unknown"
                };
                refused.add_code(messages, v.name, code);
            }
        }
        let mut input_fields = meta.fields.clone();
        for f in &mut input_fields {
            if !access.can_read_named(f.name) {
                f.hidden = true;
            }
        }
        let parsed = try_from_json::<E>(
            &input_fields,
            &columns,
            mode,
            |f| access.can_write_named(f.name),
            messages,
        )?;
        let mut am = match parsed {
            Ok(am) if refused.is_empty() => am,
            Ok(_) => return Err(RepoError::Validation(refused)),
            Err(mut errors) => {
                errors.merge(refused);
                return Err(RepoError::Validation(errors));
            }
        };
        if let Some(id) = id {
            am.try_set(primary_column::<D>(), id.into())?;
        }
        Ok(am)
    }
}

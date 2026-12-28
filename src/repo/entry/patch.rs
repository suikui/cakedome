//! Conversion of the column values of one row from JSON.

use sea_orm::ActiveModelTrait;
use serde_json::{Map, Value as Json};

use super::Repo;
use crate::dome::{Dome, DomeEntity};
use crate::key::Key;
use crate::marshal::{FieldErrors, Reader, WriteMode};
use crate::policy::Action;
use crate::repo::RepoError;
use crate::repo::guard::authorize;
use crate::row::key_values;

impl<D, E> Repo<'_, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    /// Converts the column values of one row from JSON, without saving them. With `None` they are
    /// a new row, with `Some` a change of the row with that primary key, which is not read here.
    ///
    /// Save the result, changed in code if needed, with `insert` for a new row and with `update`
    /// for a change, or `update_if` to change the row only under a condition.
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
    /// A key of `columns` is the key of a column in the JSON of a row and nothing else. An
    /// application whose requests wrap the columns or carry more beside them (associated rows, the
    /// expected update time) takes them apart first: associations have their own operations, and a
    /// condition goes to `update_if`. For a row that `has_many(..).insert` or `has_one(..).insert`
    /// saves, make the foreign key `read_only` in `Dome::column_access`: it is then neither
    /// required nor accepted here, and the operation sets it.
    ///
    /// Checks `can(Add)` or `can(Edit)`, then the column permissions, then converts the values. A
    /// change has its primary key `Set`. A column left out stays as it is on an update. On an
    /// insert it gets its default (`DomeConfig::default`); without one it is an error (`required`)
    /// unless NULL is allowed or the Entity gives it a DB default. Two columns get neither here: one
    /// the caller cannot enter, which stays `NotSet` for `insert` to fill with its default, or for
    /// `before_save` or the DB, and the primary key, which may still come from `Dome::new_key`.
    ///
    /// The `Deserialize` of the Model decides the keys (`#[serde(rename)]`) and the values that a
    /// column takes: an enum takes the names that serde gives the choices, a `Vec<u8>` an array of
    /// numbers, and `#[serde(deserialize_with = "..")]` changes them.
    ///
    /// Every column is checked, and the errors on the input are returned together as
    /// `RepoError::Validation`, by the keys of `columns`:
    ///
    /// - `unknown`: no such column or a hidden one, also the name of an association, or the name of
    ///   the column where serde gives it another key.
    /// - `read_only`: a column the caller cannot enter: one that is managed or not writable, one
    ///   that the `Deserialize` skips (`#[serde(skip)]`), a virtual field, and the primary key,
    ///   except in a new row a string one or one of several columns. `Repo::schema` tells which ones
    ///   can be entered.
    /// - `required`: null where the table or the Rust type allows no NULL. An empty string is a
    ///   value like any other; refuse it in `Dome::validate` where the row needs one.
    /// - `invalid_choice`: not the name of a choice of an enum, whose names are the `choices` in
    ///   the params. An enum inside a json value is `type` instead.
    /// - `type`: any other value that the `Deserialize` refuses. The message of serde is the
    ///   `detail` in the params, for the developer; `{detail}` puts it in the text of
    ///   `Registry::set_messages`.
    ///
    /// cakedome adds these checks of the values that no database stores as they are, or not every
    /// one:
    ///
    /// - `type`: a NUL character in a string or anywhere in json, a date or datetime whose year, in
    ///   UTC, is not 1 to 9999, the leap second 60, an `f32` or `f64` that is NaN or infinite, also
    ///   by being out of range, a decimal with more digits than `Decimal` holds (about 28) or with
    ///   more than 28 decimal places, counted with its exponent (`1.5e-28`), or json with arrays
    ///   and objects more than 100 levels deep, the most that MySQL stores. The array of a `Vec` is
    ///   one of these levels, unless the column is an array in the database, whose elements are
    ///   each a json value of their own. In json also an object with the key
    ///   `$serde_json::private::RawValue` or `$serde_json::private::Number`, which serde_json may
    ///   not read back from the database. In json with a Rust type of its own also a number too
    ///   large for an `f32` in it, which would be saved as null. In any column also a value that its
    ///   Rust type does not read back from what it writes, such as a string whose form only the
    ///   `FromStr` of a type with `DeriveValueType` checks. On MySQL also a datetime that a
    ///   `TIMESTAMP` does not hold, before 1970 or after January 19, 2038, in a column with the type
    ///   `Timestamp` in the Entity.
    /// - `max_length`: a string longer than its column (`String(StringLen::N(n))`,
    ///   `Char(Some(n))`), in characters, or a long text or bytes, in bytes: more than n in
    ///   `Binary(n)` and `VarBinary(StringLen::N(n))`, 65,535 in `Text`, `Blob` and `Binary(255)`
    ///   on MySQL, which is how sea-orm-cli writes a `BLOB`, and the limits of the MySQL types in
    ///   `custom("TINYTEXT")` and the like. A `String` column without a length in the Entity takes
    ///   any length here, and PostgreSQL and MySQL refuse a value that is too long when it is saved
    ///   (`Db`).
    /// - `decimal_places`: a fraction longer than the scale of `Decimal(Some((precision, scale)))` or
    ///   `Money(Some((precision, scale)))`; `max_digits`: an integer part longer than
    ///   `precision - scale`. Nothing is rounded, and trailing zeros do not count. Where the scale is
    ///   larger than the precision, as in a `NUMERIC(2, 4)` of PostgreSQL, a number under 1 that is
    ///   too large for the column, here from 0.01, is `type`. A json number with a fraction is exact
    ///   up to 15 digits, as the reader of the json makes an `f64` of it: a longer one can change
    ///   before it gets here, without an error. So can an integer over `u64::MAX` or under
    ///   `i64::MIN`. Send it as a string.
    ///
    /// The checks of a decimal and of a date or time are for the `Decimal` of rust_decimal and the
    /// types of chrono. A `BigDecimal` and the types of the `time` crate go to the database without a
    /// check of their digits or year.
    ///
    /// Two mistakes in a json type of your own are not found before SeaORM panics on the value: a
    /// value that the type reads but cannot write, such as an enum variant with
    /// `#[serde(skip_serializing)]`, and in a `Vec` of the type, one that it does not read back, if
    /// the column has a `deserialize_with` or the `Vec` is in a type with `DeriveValueType`. For
    /// the `Vec`, a type with `FromJsonQueryResult` around it makes the value a `type` error.
    /// SeaORM also panics on an element of an array column of PostgreSQL that its type does not
    /// read back.
    ///
    /// Three losses in such a type are not found at all: serde rounds a `Decimal` in it to about 28
    /// digits; an `Option<f32>` in it is saved as null for a number too large for it, if the number
    /// came under a `#[serde(alias)]` or its struct as an array; and a value that the type reads back
    /// as another one changes, such as a false that `skip_serializing_if` leaves out where the
    /// `default` is true.
    ///
    /// Times are cut to microseconds, a `DateTime<FixedOffset>` is converted to UTC, and a decimal
    /// of a column with digits loses its trailing zeros.
    ///
    /// An array has the error of one element, with the position of the element, from 0, as `index` in
    /// the params: the first that the Rust type does not read, or else the first that is over a
    /// limit, such as a length.
    ///
    /// Returns `Usage` for a Model that `Registry::verify` refuses.
    pub async fn patch(
        &self,
        id: Option<Key<D>>,
        columns: &Map<String, Json>,
    ) -> Result<E::ActiveModel, RepoError> {
        let (mode, action) = match id {
            Some(_) => (WriteMode::Edit, Action::Edit),
            None => (WriteMode::Add, Action::Add),
        };
        let registry = self.ctx.registry();
        let reader = Reader::of::<D>(registry, self.ctx.backend())?;
        authorize::<D>(self.ctx, action).await?;
        let access = self.column_access().await?;
        // Virtual fields are taken out so that the reader does not report them as unknown columns.
        let mut columns = columns.clone();
        let mut errors = FieldErrors::default();
        for v in &reader.meta.virtual_fields {
            if columns.remove(v.name).is_some() {
                let code = if access.can_read_named(v.name) {
                    "read_only"
                } else {
                    "unknown"
                };
                errors.add_code(registry.messages(), v.name, code);
            }
        }
        let mut am = reader.input::<E>(&columns, mode, &access, &mut errors)?;
        errors.into_result()?;
        if let Some(id) = id {
            for (column, value) in key_values::<D>(id) {
                am.try_set(column, value)?;
            }
        }
        Ok(am)
    }
}

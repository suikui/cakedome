# Changelog

All notable changes to this project are documented in this file. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.4.2] - 2027-01-03

### Added

- `PathFilter` is in the `prelude`.

### Changed

- **A query takes at most 100 conditions of `Find::filter_path`**, counted through `has`, `doesnt_have` and `nest` and
  over all its calls. One with more, which ran in 0.4.1 up to about a thousand side by side, is the new error
  `RepoError::TooManyConditions`. To look for one of many values, use one `column` with `is_in`.
- Registering an association whose name is empty or has a `.` in it panics. `contain_path`, `order_by_path` and
  `filter_path` could not reach one with a `.`. **An application that has one does not start until it is renamed**,
  which also changes the key of the association in the JSON of a row.

### Fixed

- A `PathFilter` of too many conditions, which a user may have sent, no longer ends the process: about 250 `nest` in
  each other or a thousand conditions side by side overflowed the stack.

## [0.4.1] - 2026-12-29

### Added

- `Find::contain_path` reads the association that a string names, such as `"items.product"`, for pages where the user
  chooses what a list shows. Paths that overlap are read once. A name that does not exist and an association that
  the user cannot use give the same error, the new `RepoError::UnknownPath`. So does a path of more than 10
  associations.
- `Find::order_by_path` orders the rows by the column that a string names, such as `"title"` or
  `"customer.billing.city"`, also more than one belongsTo or hasOne away. A column that the user cannot see is
  `UnknownPath`, as the order would tell its values.
- `Find::filter_path` takes a `PathFilter`, which joins conditions on columns and associations, given by name, with
  "and" and "or": the orders without an item or of a certain customer. A column that the user cannot see is
  `UnknownPath` here too.

### Fixed

- `clear` of a belongsTo and `nullify` of a hasMany or hasOne are a `required` error for a foreign key that the
  table lets be NULL and the Rust type does not (`#[sea_orm(nullable)] parent_id: i64`). They were a `Db` error.
  Neither wrote anything.
- On MySQL, a date of chrono whose year is negative or over 65535, in a condition or a save, is a `Db` error before it
  is sent. sqlx-mysql cannot send one, and left the connection waiting: a search for such a date took one connection
  of the pool each time, until no query ran, and a rollback did not return. This goes for `ctx.conn()` too. A
  `DateTimeWithTimeZone` is sent as text and never did this.

## [0.4.0] - 2026-12-28

cakedome is now a thin layer on SeaORM: it puts every read and write through the permissions and calls the hooks,
and leaves the rest to the application. It begins no transaction and locks no row on its own, and labels, warnings
before a save, users and permission strings are removed. The serde of the Model makes the JSON of a row.

**Read the next section first**: these changes give no compile error.

### Changed, and it still compiles

Every entry is breaking. The JSON of a row also changes once the Model has the derives of serde, which are now
required; see Changed.

- **cakedome begins no transaction on its own.** Before, every save, delete, `touch` and association operation
  ran in one, or in a savepoint inside a transaction, so that an error undid all that it had written. Now each
  statement outside a transaction takes effect at once. What was written before an error stays: the row when
  `after_save` or an observer fails, the rows that a hook saved, and the pairs that `sync` removed before it
  failed. Begin a transaction around such a save, and around operations on several rows. A `lock_exclusive` in
  a hook lasts until the save ends only in a transaction. The guide says when one is needed.
- Transactions do not nest: `begin` inside a transaction is an error instead of a savepoint. Before, a part
  that may fail could run in one. To go on after a refused save, call it on the transaction itself (see the
  next entry). Take `begin` out of hooks, and use one transaction after another to undo only a part.
- A transaction in which a statement failed, or was cancelled while it ran, can only be rolled back: every
  later read, write and `commit` on it is an error, on every database. This includes statements run directly
  through `Context::conn`, those whose error a hook ignored, and a save of a `Repo` whose row was written but
  cannot be read back. After an error without a failed statement, such as a validation error, `Conflict` or an
  `Err` of a hook, the transaction goes on, and `commit` keeps what was written before the error, also by the
  hooks of the save that was refused. Before, that save undid what it had written. Roll back unless you know
  what was written.
- cakedome no longer locks rows on its own. Before, `save_if`, `save_patch`, `delete`, `purge`,
  `belongs_to(..).select` and `clear` read the row with `SELECT … FOR UPDATE`, association operations locked
  the parent, and the rows a save refers to were read with a shared lock. They are now read without one, and
  operations on the same parent no longer wait for one another. **Where another transaction must not change a
  row between the check and the write, lock it first** with `Find::lock_exclusive`, in the transaction or in a
  hook, as shown in the guide. This includes an edit that changes only the children of a row and moves its
  `modified` with `touch`: `update_if` writes nothing then, and no longer holds back another such edit. On
  PostgreSQL the database role no longer needs `UPDATE` on the tables a save only refers to.
- The association operations no longer keep a hasOne or a pair single when two of them run at the same time.
  **Add a unique index** on the foreign key of a hasOne and on the two keys of a join table; the later row is
  then `Duplicate`. On MySQL a transaction that has already read something sees the parent and its rows as of
  that read, unless it is READ COMMITTED.
- **`delete` and `purge` no longer check for children or join rows.** An application that relied on the check
  still compiles, and its parents are now deleted while they are in use. Add a foreign key constraint for hard
  deletes, without `ON DELETE`, and count the children in `before_delete` where a soft delete has to be
  refused, as shown in the guide.
- **`update` and `update_if` leave out the values equal to the current row**, as `save_patch` and the
  association operations did. An update with only such values writes nothing, calls no hook, validation or
  observer and does not move `modified`. Call `touch(id)` to move only the update time.
- **`before_save` and `validate` of an update get the whole row**: a column whose value changes is `Set`, and
  every other one is `Unchanged` with its current value. Before, they got what the caller passed: a column
  left out was `NotSet`, one set to its current value was `Set`, and a model read earlier brought its old
  values. Read a value with `try_as_ref` and match `Set` only to ask whether the column changes. A `validate`
  that uses `try_as_ref` now also refuses a row whose old value breaks the rule when another column changes.
- **`unique` no longer counts soft-deleted rows**, so the code of a deleted order can be used again, as with
  the index the guide shows. To prevent that, put the unique index on every row; the save is then `Duplicate`.
  The primary key of a deleted row still counts.
- **`insert` fills the columns left `NotSet` with the defaults of `DomeConfig::default`**, also of a child or
  a join row, and `before_save` sees them. This includes a `hidden` column and one that `column_access` does
  not let the caller write. Before, only `patch` filled them, and only those the caller can write: an add by
  another user failed if the column allows no NULL. **Look at a `before_save` that sets a first value only
  where the column is `NotSet`**: it now finds the default. Set the value whatever the column holds, or remove
  the `default`.
- **`patch` keeps an empty string as it is.** Before, it became NULL in a string column that allows NULL and
  was a `required` error in one that does not, unlike in a save from code. A `DomeConfig::default` of an empty
  string now works too. Refuse an empty name in `Dome::validate`, and turn a blank field into null in the
  application where the column has to be NULL, such as an optional foreign key: an empty string there is now
  `invalid_ref`.
- **An id passed twice to `attach`, `detach` or `sync` counts once** and is no longer a `duplicate` error. An
  error of a repeated id has its first position, and `detach` returns no `IndexedValidation`. `duplicate` is
  left for the `insert` of a hasOne that has a row and for an id given twice to `attach_with` or `sync_with`,
  and its default message is now `This is a duplicate`.
- **The soft-delete column is in the JSON of a row, the schema and what observers get**, like any other
  column, so that the JSON tells the deleted rows of the new `with_deleted`. It is neither `insertable` nor
  `updatable`. Before, it was always left out. `DomeConfig::hidden` leaves it out, and `patch` then refuses it
  as `unknown` instead of `read_only`. Code that maps the `column_type` of each field of a schema now also
  gets the Boolean or datetime of this column.
- **`to_json` has the values of `with_count` and `with_exists`**, as `items_count` and `items_exists` for the
  association `items`. Before, they were only in `Loaded::count` and `exists`. If a column, an association or
  a virtual field has the same name, `to_json` of such rows is a `Usage` error. So is `to_json` of rows of
  which only some were read with them, as with `contain`.
- **The JSON of the rows of a hasMany or hasOne has their foreign key**, such as the `order_id` of an item, as
  when they are read by themselves. Hide it with `column_access` or `hidden`, or remove it in the application.
- `to_json` leaves out the primary key and the `modified` column when `column_access` hides them. Before, it
  always put them in the output. Without such a rule they are still there.
- **A mistake in the code of the application is `RepoError::Usage`** instead of `Db(DbErr::Custom(_))`: an
  association contained twice, a declaration that is not registered or is read-only, `related` of an
  association that was not contained, more than one row in a hasOne, and the like. `Db` is left for the errors
  of the database and for a transaction that already failed. `Context::begin` and `Transaction::commit` still
  return a `DbErr`.
- Every operation makes its checks in one order: mistakes in the code (`NotRegistered`, `Usage`,
  `ManagedColumn`), a failed transaction (`Db`), `can`, whether the associations it uses are usable, the row
  within `row_access` and `before_find`, the columns to write, then the condition of `update_if` or the target
  of `select`, the hooks and the validation. When two of them fail, the error can be another one than before.
  A wrong declaration in `contain` or `has_many` now comes before a denied `can` or a missing row, and a
  missing row before a target that `belongs_to(..).select` cannot take.
- `contain`, `load` and `load_where` of an association that the caller cannot use are `Forbidden` before any
  row is read, also for nested ones, and `Usage` for one that is not registered. Before, that depended on the
  data: without rows, links or foreign key values they succeeded. `contain` and `get_detail` check `can(View)`
  of the Dome they read before that of an association.
- `load` and `load_where` of a declaration with nested ones (`ITEMS.with(PRODUCT)`) are a `Usage` error. They
  return plain Models and ignored what was nested: use `contain` to read it, or leave out the `with`.
- `Loaded::related` returns `NotLoaded` for a declaration of the same name but another type, like `count` and
  `exists`. Before, a hasOne could read what a belongsTo had loaded.
- `Registry::verify` panics on a column whose key in JSON is `_joinData`, which the join row of a many-to-many
  overwrote. So it does for a Model with `#[serde(from)]` or `try_from`, where the values of one column can
  come from the others, and for a field that SeaORM and serde name differently, so that it was missing from
  the JSON: one with a `_` at an end or two in a row under a `rename_all` of `snake_case`, `kebab-case` or
  their upper case forms, and under most of them one that is not in snake case. Write
  `#[serde(rename = "_version")]` on it. The same goes for a column that is serialized with one of its `alias`es.
- `Registry::verify` panics on a `DomeConfig::default` for the primary key, a creation or update time or the
  soft-delete flag. Before, it was never used.
- `Registry::verify` panics on a `DomeConfig::default` that its column does not take. Before, every add was
  refused with an error for the user.
- `Registry::verify` panics when `created_column` and `modified_column` name the same column.
- An association named `_joinData` panics at registration, like a virtual field of that name: the JSON of a
  many-to-many target has its join row under this key.
- `Registry::verify` panics when two declarations that can write one foreign key refer to different columns,
  also when they are the hasMany of two parents. Before, the first belongsTo was the one a save checked. An
  association with a `filter` or `finder` only reads and is not compared.
- cakedome no longer checks at registration that the Rust type of a column fits its column type. SeaORM
  returns a `Db` error when it reads or saves one that does not.
- `RowId::from(5)` and `5.into()` with a number without a type are now `RowId::Int32`, which is not equal to
  the `RowId::Int` of an `i64` key. Write `RowId::from(5_i64)`, such as to compare it with `Change::id`.

### Added

- `Context::begin_immediate` begins a transaction that takes the write lock of SQLite at once
  (`BEGIN IMMEDIATE`), for transactions that read before they write. On the other databases it is
  the same as `begin`.
- `Find::with_deleted` and `Find::only_deleted` read the soft-deleted rows, within the same permissions
  and `before_find`, and `Repo::restore(id)` puts one back. It needs `Action::Delete`, checks the
  `unique` groups again, and runs the new hooks `Dome::before_restore` and `after_restore`. Before, a
  deleted row could only be brought back with SeaORM, past the permissions.
- `RepoError::App`, made with `RepoError::app(error)`, carries an error of the application's own from a hook,
  a permission method or an observer to the caller, who can get its type back.
- The conditions, ordering, limits and the other methods of `Find` can also be called after `contain`,
  `contain_default`, `with_count` and `with_exists`, with the same result as before them, as can `count`
  and `subquery`, which read no association.
- `Find::into_select` returns the rows a user may see as a `Select` of SeaORM, for sums, groups, a part of the columns
  and pages with a total, and `Repo::scope(action)` the condition of the rows a user may view, edit or delete, for
  `update_many`, `delete_many` and joined tables. The guide shows both, and what cakedome does not do for them.
- `attach_with` and `sync_with` of `belongs_to_many` link targets with values for the join row, such as the role of a
  member: `members.attach_with(vec![(user_id, project_members::ActiveModel { role: Set("leader".into()),
  ..Default::default() })])`. A pair that exists changes only in the columns given. An id given twice is a `duplicate`
  error. Before, a join table with a required column could only be filled by a hook, or with the join Dome's `insert`.
- `DomeConfig::soft_deleted_at(column)` soft-deletes rows with the time of the delete, for a nullable datetime
  column such as `deleted_at`, which is NULL in the rows in use. `Lifecycle` has the variant `SoftDeletedAt`.
- A primary key of 2 to 12 columns, such as that of `post_tags(post_id, tag_id)`. The key is a tuple in the order of
  the entity, as in SeaORM: `repo.get((post_id, tag_id))`. Such a table can also be the child or the join table of an
  association. An association that refers to one chooses a column of its key with `binding_key`, one that is unique
  by itself unless the association only reads. Before, a Dome for such an entity did not compile.
- `Find::first` reads the first row of what `all` would return, also after `contain`, as an `Option`.
- `Find::order_by_related` orders the rows by a column of a belongsTo or hasOne target, such as the orders
  by the name of their customer, also with `limit` and `offset`. Rows without a target that the user can
  read stay in the result and are ordered as NULL.
- `i32` primary keys, foreign keys and binding keys, as sea-orm-cli writes for `INT` and `SERIAL`, with
  `KeyKind::Integer` and `RowId::Int32`. The two columns an association joins must still have the same
  type, so an `i32` does not refer to an `i64`.
- Datetime columns without an offset (`NaiveDateTime`, such as `DATETIME` on MySQL and `TIMESTAMP` on
  PostgreSQL). Their JSON has no offset, and `patch` refuses a value with one.
  They can be the creation and update time columns, which then get the UTC time, and the type of a
  virtual field. A `Timestamp` column with `DateTime<Utc>` registers too, for `TIMESTAMP` on MySQL. On
  PostgreSQL a `TIMESTAMP` has to be a `NaiveDateTime`, or its reads and saves are a `Db` error.
- A column of any type that SeaORM reads and writes registers. Before, an unsigned integer, an `f32`, a `TIME`, bytes,
  an enum, an array, a `DateTime<FixedOffset>`, a string without a length, a decimal without digits, a column with a
  type of your own in JSON, an `INET` read as text and others made registration panic. Of these,
  - a `u32` and a `u64` can be a primary key, foreign key or binding key, as the `id()` of Laravel, with
    `KeyKind::Unsigned` and `BigUnsigned` and `RowId::Uint32` and `Uint`,
  - a `DateTime<FixedOffset>`, as sea-orm-cli writes for a `TIMESTAMPTZ`, can be the creation or update time,
  - a string without a length can be a key.
- `patch` limits the bytes of a `VARBINARY(n)`, a `BLOB` on MySQL and the types of MySQL that sea-orm-cli writes as
  `custom("MEDIUMTEXT")` or `custom("LONGBLOB")`. An error of `max_length` has the `unit` in its `params`.
- The field error `invalid_choice` of `patch`, for a value that is no variant of an enum, has the `choices` in its
  `params`, and a key in `messages::DEFAULTS`. The error of an element of an array has its position as `index`, and a
  `type` error the message of serde as `detail`.
- `FieldMeta::json_key`, the name of a column in JSON.
- `DomeConfig::json_example` gives a value that the `Deserialize` of a column takes, for a column that takes none of the
  samples of cakedome. `Registry::verify` names such a column.
- A virtual field has any type with `Serialize` that SeaORM takes as the value of a column, such as an enum.

### Fixed

- On MySQL, a request cancelled while `Context::begin`, `begin_immediate` or `begin_with` waited for the database
  left its connection in a transaction. The next save on that connection returned `Ok` and was lost, as
  nothing committed it. `begin` now goes on in a task of its own, which rolls back if nobody waits for it.
- An update of a row that another connection deleted after it was read was a `Db` error. It is now
  `NotFound`. If the row was soft-deleted, the update went through; it is now `NotFound` too, and a
  `Conflict` for `update_if`.
- An update whose hooks left no column to write returned the row without checking that it was still
  there to be updated: `update` returned a soft-deleted row, and `update_if` one that no longer met its
  condition. They are now `NotFound` and `Conflict`, as when there is a column to write. If the row is
  there, it is returned as before, but `after_save` and the observers are no longer called: an audit log
  got a change that never was.
- `patch` accepted a time before 1970 or after January 19, 2038 for a `TIMESTAMP` column of MySQL, and the
  save was a `Db` error. It is now a `type` error if the entity has `column_type = "Timestamp"`. Without it
  cakedome cannot tell the column from a `DATETIME`: the guide recommends `DATETIME(6)`.
- `attach` of a target that the user cannot see succeeded when the parent was linked to its
  `target_binding_key` value already, and failed otherwise, which told the user that the target exists.
  It is now `invalid_ref` like a target that is missing.
- A `limit`, an `offset` or a page size of `chunk_by_id` larger than `i64::MAX` panicked on SQLite and
  PostgreSQL. It now counts as `i64::MAX`.
- A many-to-many that named one column of the join table for both foreign keys was accepted, and `attach`
  saved a pair without one of its sides. `Registry::verify` now panics.
- `Transaction::commit` returned `Ok` although the database had already ended the transaction and
  its changes were gone, such as after an ignored deadlock of `touch` or `lock_exclusive` on MySQL.
  It is now an error, like every commit after a failure (see the first part of this version).
- On SQLite a single save, delete or association operation failed at once with `database is locked`
  when another connection wrote between its read and its write. Outside a transaction it now waits up to the
  busy timeout. Two racing `update_if` calls now end in `Conflict`, as on the
  other databases.
- `contain`, `load`, `with_count`, `with_exists` and the many-to-many operations failed when they had more rows than the database takes as values of one
  statement (32,766 on SQLite, 65,535 on PostgreSQL and MySQL). They now read 30,000 at a time.
  Only the targets of a many-to-many with an order of their own (`sort`, or an order from a
  `finder` or a `contain` query) are still read in one statement.
- A date or time in the input with a negative year passed the checks, and on MySQL the save then
  never returned and its connection was lost to the pool. Years outside 1 to 9999 (in UTC) are now
  a `type` error, and so is a NUL character in a string or in JSON, which PostgreSQL refused with a
  `Db` error. PostgreSQL and SQLite accepted such years before, and MySQL and SQLite the NUL.
- `patch` rounded a decimal with more digits than `Decimal` holds (about 28), such as one of a
  `DECIMAL(38, 10)` column. It is now a `type` error.
- `patch` accepted the leap second `23:59:60`, which MySQL then refused with a `Db` error, PostgreSQL
  stored as the next minute and SQLite kept. It is now a `type` error.
- A `can`, `row_access` or `column_access` that read its own Dome through `ctx.repo`, directly or through
  another Dome, overflowed the stack, which ended the whole process. It is now a `Usage` error.
- With more than one mistake in the registration, `Registry::verify` reported another one from run to run.
  It now checks the Domes in the order they were added.
- An answer of `can`, `row_access` or `column_access` found inside a transaction was still used
  after the transaction was rolled back. A permission read from rows that the transaction had
  written stayed granted for the rest of the `Context`. Such answers now go away with the rollback.
- `offset` without `limit` was a syntax error on MySQL and SQLite.
- `belongs_to(..).select` with a `finder` and a `binding_key` value that several targets share accepted
  a target that did not match the `finder` when another one with that value did.
- `belongs_to(..).select` on a foreign key that is also the primary key returned another row and wrote
  nothing. It is now `ManagedColumn`, like any change of a primary key.
- An update from a model read earlier compared the `unique` columns it did not change with their old
  values. It now takes the values the row has now.
- `Registry::verify` accepted an association to a Dome that was not registered when another Dome had the
  same name, such as a second Entity on one table. A save then checked the reference or refused it,
  depending on the order of the declarations. `verify` now panics.
- `Registry::verify` accepted an Entity written by hand with two primary key columns and the key type of
  one, unless an association used it, and its rows were looked up by the first column alone. `verify` now
  panics.
- A primary key from `Dome::new_key` was not checked as a foreign key, so a row could refer to a missing or
  soft-deleted one. The key is now generated before the validation, and `Dome::validate` sees it too. A
  save that cannot get a key returns `required` before the other errors are looked for.
- On MySQL, `attach`, `sync` and `insert` of a hasOne on different new parents at the same time ended
  in deadlocks. On PostgreSQL, so did two transactions that each saved a child and then ran an
  association operation on its parent.
- A foreign key that the database filled in, with a default in an insert or as a generated column, was not checked, so a
  row could refer to a soft-deleted row or to one the user cannot see. It is now `invalid_ref`, after the write: roll back.
- An insert that gives the key of an entity with `auto_increment` could be saved under another key, or return another
  row, without an error: for the key 0 on MySQL, where a hasOne child that shares the key of its parent was attached to
  another parent, and in a table of SQLite with a `BIGINT PRIMARY KEY`. A negative key panicked on SQLite. They are now a
  `Usage` error, or a `Db` error if SeaORM finds no row to return, after the write: roll back. Write `auto_increment = false`
  on a key that the database does not generate.
- A `unique` group with the soft delete flag in it was not checked on an insert. The flag now counts as
  the value the row has after the save, so the group is checked as if it were left out.
- A `unique` group with the `created` or `modified` column in it was checked with the `modified` the row
  had before an update, which could refuse a valid one, and not at all on an insert. It is now checked
  with the times the save writes.
- A many-to-many with a `target_binding_key` that several targets share, read in an order of its own,
  put the target at the place of the last of them, although it gives the first.
- `patch` saved a decimal with an exponent and more digits than `Decimal` holds rounded, such as `"0.1e-28"`
  as 0. It is now a `type` error, like one without an exponent, also for a JSON number in an application that enables
  `serde-with-arbitrary-precision` of rust_decimal. `Registry::verify` refuses such a `DomeConfig::default`.
- `patch` accepted values that the save then refused with a `Db` error: for a `NUMERIC(2, 4)` of PostgreSQL, whose
  scale is larger than its precision, one of 0.01 or more, and for a JSON column, arrays and objects nested more than
  100 levels deep on MySQL and 127 on the others. They are now `type` errors, and so are more than 100 levels on every
  database, with a `Vec` of your own type counted as one.
- `patch` accepted a document with the key `$serde_json::private::RawValue` for a JSON column. PostgreSQL and MySQL put
  shorter keys first, serde_json then did not read the document, and outside a transaction the row stayed and made every
  read of it, and every list with it, a `Db` error. It is now a `type` error, and so is `$serde_json::private::Number`,
  which does the same in an application that enables `arbitrary_precision` of serde_json.
- A number that an `f32` does not hold, inside a type of your own in a JSON column, made `update` panic, or was saved as
  null in an `Option`. `patch` now refuses it with a `type` error. `update` returns a `Db` error for one set in code,
  except in a `Vec` of such a type.
- `patch` panicked on a value that a type of your own in a JSON column does not read back from what it writes, in a `Vec`
  of that type, such as an empty string in a field with `skip_serializing_if` but no `default`. It is now a `type` error
  with the `index` of the element, as it is without the `Vec`, unless the column has a `deserialize_with` or the `Vec` is
  in a type with `DeriveValueType`.
- An `f64` such as `1333.5714285714287` changed in its last digit when its JSON was read, so that sending a row back
  unchanged could update it. cakedome now enables the feature `float_roundtrip` of serde_json.
- `attach`, `sync`, `attach_with` and `sync_with` of several targets returned a `Db` error instead of the
  `IndexedValidation` when a save in a hook of a join row was refused by its validation. They now return
  its error with those of the other rows. An error of an `attach` or `sync` in such a hook has the position of
  the row, not one of the inner call, and a hook that refuses a row with an empty `Validation` ends the operation with an
  `IndexedValidation` without errors, where the other rows were saved.
- `update`, `delete` and `nullify` of `has_many` and `has_one`, and `update_join` of `belongs_to_many`, wrote a row that a
  `before_find` had moved to another parent after the operation found it. It is now `NotFound`.
- `touch`, a soft delete and `restore` did not check a foreign key that is a generated column and changes with the update time
  or the flag. If the user cannot view the row it refers to then, it is now `invalid_ref`, after the write: roll back.
- `patch` accepted a value that the type of a column does not read back, such as a string that only the `FromStr` of a type
  with `DeriveValueType` checks, and the save was a `Db` error. It is now a `type` error, and such a `DomeConfig::default`
  makes `Registry::verify` panic. The elements of an array of PostgreSQL are not checked.
- `load`, `has` and the other methods that take an association reported a wrong declaration if the entity is registered
  with another Dome than the one asked for. They now return `NotRegistered`, like the other operations.

### Changed

- **Breaking**. `ChangeKind` has a new value `Restore`, for observers that `match` on it. The change has the
  row in `after` and no `before`.
- **Breaking**. `Change::table` is now `Change::dome`. Its value stays the same: the name of the Dome, by default the
  table name.
- **Breaking**. `Context::conn` returns `context::ContextConnection` instead of SeaORM's
  `DatabaseExecutor`. It implements `ConnectionTrait` but not `TransactionTrait`: begin a transaction
  with `Context::begin`. In a transaction its statements now wait for a write that is running.
- **Breaking**. For primary keys of several columns,
  - `EntityInfo::key` and `EntityMeta::key` are a `Vec<KeyKind>` and `EntityInfo::primary_key` is a `Vec<String>`,
    with one element per column of the key. A key of one column has one,
  - `RowId` has the variant `Composite`, and `RowId::to_value`, which is `None` for it, replaces
    `From<&RowId> for Value`,
  - the new trait `ColumnKey` is a key of one column, with the `KIND` that `RowKey` had. A bound `K: RowKey` on the
    type an association joins on is now `K: ColumnKey`.
- A save takes a column that cakedome sets when it is given the value that cakedome would set: the soft-delete flag
  of a row in use, and in the operations of an association the foreign key of the parent. Before, any value was
  `ManagedColumn`, so a row that was read could not be inserted again as a copy.
- A `created` or `modified` that the code of the application passes to a save is written as given,
  such as when old rows are imported. Before, it was `ManagedColumn`, and only `before_save` could set
  it. In the input of `patch` it is still `read_only`. A given time is cut to microseconds: SQLite kept
  the nanoseconds, so that an `update_if` with the time from the JSON of the row was always a `Conflict`.
- `insert` of a hasMany or hasOne, `attach` and `sync` no longer need the child or join Dome to allow
  writing the foreign keys that cakedome sets. A Dome can now make them `read_only`, so that rows are
  added to a parent but not moved. Before, these were `Forbidden`. `nullify`, `select` and `clear`
  still need the permission.
- **Breaking**. **The serde of the Model makes the JSON of a row and reads the input of `patch`**, in place of a
  conversion of cakedome's own. Every entity needs `Serialize` and `Deserialize`: generate it with
  `sea-orm-cli generate entity --with-serde both`, or add them to the `derive`. The attributes of serde now work. This
  changes the JSON, also that of observers:
  - The keys are the names of serde, such as `firstName` with `rename_all = "camelCase"`, and no longer always the names
    of the columns. The same names are in the errors of `patch` and of a save, and in the schema.
  - A decimal has the digits the database returns and is no longer padded: on SQLite `"1234.5"` instead of `"1234.50"`.
  - A datetime has a fraction only if it is not zero: `2026-10-17T01:02:03Z` instead of `2026-10-17T01:02:03.000000Z`.
  - `patch` takes what the Rust types take, such as a decimal `"1e3"`, a date `2026-1-2`, a UUID in braces, and a string or
    a number for a column of JSON.
  To keep a form, write it with `#[serde(with = "..")]` on the field.
- `patch` no longer requires a column that has its default in the entity (`#[sea_orm(default_value = 0)]`), and requires one
  whose Rust type is not an `Option` although the column allows NULL.
- **Breaking**. `DomeConfig::soft_delete(column)` is now `soft_deleted_when_false(column)`, for a flag that
  is true on the rows in use, such as `is_active`. For a flag that is true on the deleted rows, such as
  `is_deleted`, there is `soft_deleted_when_true(column)`: `soft_delete` with such a column hid the rows in
  use and showed the deleted ones. `Lifecycle::SoftDelete` has the fields `column` and `deleted`, the value
  of the flag in a deleted row.
- `patch` limits a `Text` column to 65,535 bytes only on MySQL. PostgreSQL and SQLite have no such limit.
- **Breaking**. `Find::all` and `Find::first` return `Loaded` rows also without `contain`, and `contain`,
  `contain_default`, `with_count` and `with_exists` return the same `Find`, so an association to read can be added in
  an `if`. The rows go to `to_json` as they are. A `Loaded` can be used like its Model; write `row.into_model()` where
  the Model itself is needed, such as for `into_active_model()`. `repo::FindWith` is removed: write `Find`.
- `Repo::load` and `load_where` take `Loaded` rows as well as Models. **Breaking** for a literal `&[]`, which no
  longer tells the type of the rows: give it one, as in `let none: [orders::Model; 0] = []`.
- `attach` and `sync` check the new targets in one statement instead of one per target, and do not
  repeat the check for a belongsTo of the join table's Dome to the same parent or target.
- `update_if` checks the condition a second time in the `WHERE` of the UPDATE instead of locking the row,
  so of two racing saves with the same version one still ends in `Conflict`.
  `before_save` and the validation may have run by then, and on MySQL the condition cannot read the
  same table in a subquery.
- **Breaking**. The schema describes a field with SeaORM's own type: `FieldSchema::column_type` is a
  `ColumnType` and replaces `kind`, and `is_virtual` tells a virtual field from a column. The type of
  a virtual field follows from its Rust type, such as `String(StringLen::None)` for `String`.
  `FieldMeta` has a `column_type` too, and the one of `VirtualFieldMeta` replaces its `kind`.
- **Breaking**. `RepoError::Restricted` has no name of an association. A hard delete that a foreign key
  constraint refuses returns it; the error of the database does not tell which association it was.
- **Breaking**. `repo.schema().await` replaces `schema().build()` and `new_schema().build()`. One schema
  describes an add and an edit, is there for a user with View, Add or Edit, and does not depend on
  `default_contain`. `FieldSchema::insertable` and `updatable` replace `read_only`.
  `Schema::foreign_keys` replaces `belongs_to` with one entry per column, and `relations` lists every
  usable association with the columns it joins on. The schema of a child or join table is no longer
  nested: take it from its own Dome.
- **Breaking**. `patch` takes the columns and values of the row (`&Map<String, Value>`) instead of a body
  with `data`. Every key is a column name: anything else is an `unknown` or `read_only` field error.
- **Breaking**. `patch` returns `RepoError`, like the other operations, and `PatchError` is gone. Replace
  `PatchError::Invalid` with `RepoError::Validation`, `PatchError::Conflict` with `RepoError::Conflict`
  and `PatchError::Repo(e)` with `e`.
- **Breaking**. `patch` is a method of `Repo` and returns the `ActiveModel`; `patch.am.note` is now
  `am.note`. Save it like any other: `insert(am)` for a new row, `update(id, am)` for an edit and
  `update_if(id, am, condition)` for an edit with a condition. Both refuse a changed primary key with
  `ManagedColumn`, where `save_patch` updated the other row.
- **Breaking**. `save_if(am, condition)` is now `update_if(id, changes, condition)`. Like `update`, it
  takes the primary key of the row as its first argument, and a different key in `changes` is
  `ManagedColumn`.
- **Breaking**. **`Dome::validate` is async and returns `Result<(), RepoError>`**, so a rule can read the
  database through `input.ctx`. Its errors are returned together with those of the other checks, where a
  rule in `before_save` ended the save with its own alone. An `Err` ends the save and is returned as it is.
  Write `async fn validate(..) -> Result<(), RepoError>` and end it with `Ok(())`.
- **Breaking**. `Registry::new` takes no arguments, and `Context::new` takes the connection and the
  registry only. Set your user with `with_extension` and read it with `ctx.extension::<AppUser>()`.
- **Breaking**. `Dome::can` has no default, so a Dome without it does not compile. **Refuse callers who
  are not logged in there**: cakedome no longer looks for a user, and a `can` that answers `Ok(true)`
  opens the table to everyone. A denied `can` is always `Forbidden`.
- **Breaking**. `ValidationInput` has the `Context` as `ctx` instead of `identity`.
- **Breaking**. `repo::RepoEntity` is now `dome::DomeEntity`, also in `prelude`, for a Dome that is
  generic over its entity: `impl<E: DomeEntity> Dome for AppDome<E>`.
- The guide now states a requirement unchanged from 0.3.0: the column that a `binding_key` or
  `target_binding_key` chooses needs a unique index of its own, also over the soft-deleted rows. When two rows
  share a value, `select` and `attach` of the second succeed, and the association then reads the first.

### Removed

cakedome answers which rows, columns, associations and actions a user may use. Names to display,
questions to ask and checks on an HTTP response are up to the application.

- **Breaking**. `meta::FieldKind` and `FieldMeta::kind`. Use `FieldMeta::column_type`, the `ColumnType` of SeaORM.
- **Breaking**. `FieldMeta::internal`, which marked the soft-delete column, as that is no longer left out of the JSON and
  the schema. `EntityMeta::lifecycle` names the column.
- **Breaking**. `VirtualFieldConfig::decimal`: the JSON of a decimal is no longer padded.
- **Breaking**. `Repo::save`. Use `insert(am)` for a new row and `update(id, changes)` for an existing one.
  `save` took any row with a primary key for an update, so an add with a key of its own, such as a string
  one, was `NotFound` or overwrote the row that had the key.
- **Breaking**. `ColumnAccess::read_where` and `read_scope`, which showed a column in some rows only. `hide`
  the column and add a virtual field that returns its value for those rows and `None` for the others, as
  shown in the guide. The JSON key has another name, and is `null` where it was left out. A belongsTo
  on such a foreign key was not usable; without the rule it is.
- **Breaking**. Labels: `label` and `labels` of `DomeConfig`, `FieldConfig`, `VirtualFieldConfig`, the
  associations, `Association`, `RelationInfo`, `EntityMeta`, `FieldMeta`, `VirtualFieldMeta` and the
  schema types, the two dictionaries of `Registry::new` and `Registry::label_of`. Look a label up by
  the name of the Dome, field or association.
- **Breaking**. The display name of a row: `DomeConfig::display_field`, `Registry::display_field_of`,
  `EntityMeta::display_field` and the `_label` of associated rows in JSON. Use the column itself, or a
  virtual field. `_label` is no longer a reserved name.
- **Breaking**. Warnings before a save: `Dome::warnings`, `DomeConfig::warn_duplicate`,
  `EntityMeta::warn_duplicates`, `validate::Warning`, `RepoError::Warnings`,
  the message `warning.duplicate` and `acceptWarnings` in the body of `patch`.
  Save in a transaction, look at the result and roll back if a person has to confirm, as shown in the
  guide.
- **Breaking**. `policy::AuthzMark` and `Context::authz`. Every operation of a `Repo` still checks the
  permissions; to find handlers that use no `Context`, set a mark of your own where they obtain it.
- **Breaking**. From the schema: `FieldSchema::required` and `reference`, `FieldSchemaKind`, `FieldRef`,
  `NestedSchema`, `SchemaBuilder`, `meta::VirtualKind`, `Dome::schema_refs` and `SchemaRefs`.
- **Breaking**. The save of a patch: `patch::Patching` (also in `prelude`), `Patch`, `save_patch` and
  `save_patch_if`; see `patch` under Changed. The id is the one you passed to `patch`.
- **Breaking**. `Repo::check(action)`, use `can(action)`, and `FieldErrors::merge_prefixed`, which the nested
  saves of 0.2.0 used.
- **Breaking**. `Association::read_order`. `Association::info` has the `sort` of the declaration; the order
  a `finder` sets is not reported. The targets are read in the same order as before.
- **Breaking**. `RowKey::parse`, `to_json` and `from_json`. Read a key from a URL with the type itself
  (`s.parse::<i64>()`, `Uuid::try_parse(s)`), and use `serde_json` for JSON. `Uuid::try_parse` also
  accepts braces and `urn:uuid:`, which `RowKey::parse` refused.
- **Breaking**. `DomeConfig::field` and `FieldConfig`, which could only set a default. Replace
  `field(column, |f| f.default(value))` with `default(column, value)`.
- **Breaking**. `DomeConfig::skip_observer`. Return early in the observer for the entities it leaves out:
  `if change.dome == "sessions" { return Ok(()); }`.
- **Breaking**. The module `layer` and `marshal::defaults_json`. Use the operations of `Repo`,
  `to_json`, `patch` and the schema.
- **Breaking**. Association kinds of the application's own. `Association`, `Declaration`, `Related`,
  `Loadable` and `Containable` can no longer be implemented outside cakedome, and
  `RelationKind::Custom`, `repo::typed_contain`, `association::target_subquery`,
  `LoadQuery::into_parts`, `Find::for_association` and `Repo::context` are gone. Of `Association` only
  `name`, `target` and `info` are for the application. cakedome could not make sure that such a kind
  leaves out the rows the user may not see. Read the targets with a function of your own, through
  their Dome: `ctx.repo::<TaxRatesDome>().find()`. `filter`, `finder`, `sort` and `.query(..)` on the
  built-in kinds stay.
- **Breaking**. `AssociationType`, `Cardinality` and `RelationSchema::association_type`, which said the
  same as `RelationKind`. Use `kind`.
- **Breaking**. Parts that only cakedome itself uses: `marshal::to_json`, `from_json` and
  `try_from_json` (use `Repo::to_json` and `Repo::patch`), `meta::column_named`, `fields_of` and
  `default_order` (use the `Column` of the entity and `Registry::meta_of`), the module `clock` (use
  `chrono::Utc::now()`), `messages::Messages` and `Registry::messages` (`Registry::set_messages`
  stays), `messages::params` (pass a `serde_json::Map` to `FieldErrors::add_with_params`), and
  `can_read_named`, `can_write_named` and `read_scope_named` of `ColumnAccess` (use `can_read` and
  `can_write`). `chrono::Utc::now()` has nanoseconds: cut a time to microseconds
  before comparing it with the one read back.
- **Breaking**. `DomeConfig::api` and `EntityMeta::api`, which cakedome only stored. Keep the list of
  entities a generic API leaves out in the application.
- **Breaking**. The check of the string key columns: `Registry::verify_keys`, `KeyColumnProblem`,
  `VerifyKeysError`, `RepoError::UnverifiedKeys`, `context::Connection` and the `sqlite` feature.
  Pass the `DatabaseConnection` itself to `Context::new`. The columns still have to compare strings
  exactly, and the guide lists the settings.
- **Breaking**. The check of string keys on a typed save: `insert` and `update` no longer refuse
  an empty key (`required`) or one longer than its column (`max_length`), and treat it like any other
  string. `patch` still checks every string column. **Pass user input through `patch`**: for a key set in
  Rust, MySQL and PostgreSQL cut spaces that do not fit without an error.
- **Breaking**. `DomeConfig::activatable`, `Lifecycle::Activatable` and `RepoError::NotDeletable`. The flag
  is now an ordinary column: a save may refer to an inactive row, `delete` removes the row and an add does
  not fill the flag. **Return `Ok(false)` from `can` for `Action::Delete` where rows must stay**, which
  refuses `purge` too; refuse inactive rows in `validate`; and give the flag a `default`. The guide
  shows each.
- **Breaking**. Values attached to a Dome: `DomeConfig::extension`, `Registry::set_extension`,
  `Registry::extension` and `EntityMeta::extension`. Use a method of your Dome type, or a map of your own
  by Dome name. The values of a `Context` (`with_extension`) stay.
- **Breaking**. `Registry::associations_between`, `incoming_associations`, `metas_for_table` and `name_of`.
  Filter `associations` or `metas_in_order`, and take the `name` of `meta_of`.
- **Breaking**. `Registry::fields_of` and `relations_of`, which returned a part of `meta_of`. Take the
  `fields` or the `relations` of `meta_of`.
- **Breaking**. Defaults computed per request: `DomeConfig::default_from` and the `defaults` module
  (`DynamicDefault`, `RefBy`, `CurrentUserId`). For a value the caller may change, add the column to
  the data given to `patch` when it was not sent. For one the caller must not choose, such as the
  author, make the column read-only in `column_access` and set it in `before_save`. Fixed defaults
  (`DomeConfig::default`) stay.
- **Breaking**. The user and the permission strings: `Identity`, `BasicIdentity`, `PermissionSet`,
  `is_valid_pattern`, `entity_permission`, `Context::identity`, `identity_as` and `new_shared`,
  `DefaultDome` and `RepoError::Unauthenticated`. To keep the strings `entity.<name>.<action>`, match
  them in your own `can`. Tables with the same rule can share one generic Dome, as shown in the guide.
- **Breaking**. `DomeConfig::add_association`, which registered an association kind of your own, and
  `association::Declaration::register`.
- **Breaking**. `association::RelationCondition`, of which an application could only make an empty
  one, and `association::Arity::CARDINALITY`.
- **Breaking**. The features `test-postgres` and `test-mysql`, which only built cakedome's own tests.
- The message `not_found`, which cakedome no longer used.

## [0.3.0] - 2026-12-20

The trait that defines an Entity is renamed from `Repo` to `Dome`, and the entry point `RepoHandle`,
returned by `ctx.repo::<D>()`, is renamed to `Repo`. Saving a row no longer writes its associations.
The application calls an explicit operation for each change to children, join rows or a belongsTo
foreign key, and deletes a parent only after releasing the rows that refer to it. The nested saves
of 0.2.0 are removed.

Each Dome now states its own table settings in `Dome::initialize`: the table rules are removed,
and nothing is guessed from table or column names. Optimistic locking is no longer a table
setting: the caller passes a condition to `save_if` or `save_patch_if`.

Permissions are methods of `Dome` (`can`, `row_access`, `column_access`); `TablePolicy`,
`EntityPolicy` and `unchecked()` are removed, and seeds and batches use the system identity
through the same checks. The hooks are `before_find`, `before_save`, `after_save`,
`before_delete` and `after_delete`, and the values `before_save` sets are validated before they
are written. See "Migrating from 0.2.0" at the end of this section.

### Added

- `Repo::update(id, changes)` edits an existing row, with the same edit policy, validation
  and hooks as `save`. The key in the changes can be omitted or match the supplied key.
- `Registry::associations`, `association`, `associations_between` and `incoming_associations`
  look up direct declarations by registered Dome name.
- `Registry::metas_for_table` returns every registered entity on a physical table, as one table
  can be served by several Domes.
- Explicit association operations, from `Repo::belongs_to`, `has_one`, `has_many` and
  `belongs_to_many(association, id)`, each on the current rows of one association of one row:
  - belongsTo: `select(target)` points the row's foreign key at a target that can be selected
    (`invalid_ref` otherwise), and `clear()` sets a nullable one to NULL (`required` otherwise).
    Both update the row itself like `update`, with its Edit permission and column access, and
    never write the target.
  - hasOne: `insert`, `update`, `delete` and `nullify`.
  - hasMany: `insert`, `update`, `delete`, `delete_all` and `nullify`. Children an operation does
    not name are kept.
  - Many-to-many: `attach`, `detach`, `detach_all`, `sync` and `update_join`. They write join rows
    only; the targets are kept. `sync` deletes the pairs of other targets and adds the missing
    ones, keeping the attributes and order of the pairs it keeps. `detach_all` deletes every join
    row of the parent, also those whose target is soft-deleted or missing.

  Each hasOne, hasMany and many-to-many operation runs in its own transaction (a savepoint inside
  one). It needs only the parent's View: `can(View)`, and the parent within `row_access(View)`,
  soft delete and `before_find`, locked with `SELECT … FOR UPDATE` (`Forbidden` or `NotFound`
  otherwise). The parent is never written: its Edit permission, save hooks, observers and
  `modified` are not involved. To run several operations as one, or to change the parent as well,
  call them on the Repo of a transaction (`ctx.begin()`).

  Children and join rows are read and written through their own Repo, with the permissions, column
  access, validation, hooks and observers of their Dome. cakedome sets the child's foreign key and
  the join row's two keys from the parent (`ManagedColumn` if the caller sets them); a child of
  another parent is `NotFound`. A `before_save` that changes those keys is not refused: the row is
  validated and saved with its values, and where it belongs is the application's concern. An
  `update` or `update_join` checks every column the caller sets against the column access, also
  one equal to the current row, and then writes only the values that differ. `nullify` keeps the
  child and sets its foreign key to NULL through the child Repo; a foreign key that is not nullable
  is `required`, and the child is not deleted instead. `delete_all`, `detach_all` and `sync` run
  only when every row of the parent is visible through the Domes' `row_access` and `before_find`
  (`Forbidden` otherwise, before anything is changed, without telling which). They act on the rows
  of the start: the row each delete locks is compared with the keys it had then, so a row that a
  hook of an earlier row moved out of the association is a `Db` error and one it deleted is
  `NotFound`. Rows a hook adds are kept, and the rows are not read again at the end. `attach`,
  `detach` and `sync` return the errors of their inputs as `RepoError::IndexedValidation`, each with its
  position in the ids passed and, for a join row, the column. The errors of a hasOne row are keyed
  by column name, like those of the other single-row operations; an error of the whole
  association, such as a NULL parent key, stays a `Validation` keyed by the association name.
  `attach` does not count a pair hidden by the join Dome's `row_access` or
  `before_find`, so it adds a second pair for that target unless a unique index on the parent and
  target columns refuses it. `attach` and `insert` do not fill the defaults of
  `DomeConfig::default`; set a NOT NULL column such as an order column in the Dome's `before_save`.
- `Repo::save_if(am, condition)` updates a row only while `condition` holds on it, such as
  `Column::Version.eq(3)`, `Column::Modified.eq(read_at)` or `Column::Status.eq("draft")`. It
  locks the row and checks the condition in the save's transaction, after `can(Edit)`,
  `row_access(Edit)` and the column access and before `before_save`, so two saves that read the
  same version cannot both succeed. A false condition is `Conflict` and changes nothing: no hook
  or observer runs. It is checked even when nothing changes. It only updates: a row without a
  primary key is a `Db` error.
- `Patching::save_patch_if(patch, condition)`: `save_patch` with the condition of `save_if`. A false
  condition returns `PatchError::Conflict`, without reading the row again; read it with `get` or
  `get_detail` to show it.
- `Find::lock_exclusive()` reads rows with `SELECT … FOR UPDATE` on PostgreSQL and MySQL, for
  checks that must hold until the transaction (`Context::begin`) ends. SQLite has no row lock.
- `DomeConfig` checks the type of a managed column when it is set: the flag of `soft_delete` and
  `activatable` must be Boolean, and `created_column` and `modified_column` DateTime.
  Registration panics otherwise. `order_column` may be a column of any type the database sorts,
  such as a number, a name or a date; rows with the same value follow in primary key order.
- `RepoError::Restricted(association)`: a row of the association still refers to the row to
  delete.
- `Dome::can`, `row_access` and `column_access`, with defaults: the permission string
  `entity.<dome name>.<action>`, every row and every column. A Dome that needs nothing else names
  only its entity.
- `prelude` exports `WriteMode`, which `before_save` takes, and sea-orm's `Condition`, which
  `row_access` returns.
- `Dome::default_contain(&self, ctx)` returns the association paths of `get_detail`,
  `find().contain_default()` and a schema without `contain`, chosen per request (for example from
  a `Context` extension). A path may have any number of levels; each level is checked against the
  registered associations when it is used (`Db` for an empty or unknown name), and the levels
  from the first one the caller cannot use are left out.
- `Dome::schema_refs(&self, ctx)` returns a `SchemaRefs` that chooses the belongsTo each schema
  foreign key refers to (`FieldSchema::reference`): `SchemaRefs::new().reference(Self::CUSTOMER)`.
  Without an explicit choice, cakedome selects a belongsTo only if exactly one is registered
  on that column. If the selected association has a `binding_key` or the caller cannot use it,
  the field gets no `reference`. No other association takes its place.
- `RepoError::IndexedValidation { association, errors }` and `IndexedFieldError { index, field,
  error }` for the errors of the inputs of `attach`, `detach` and `sync`. The application builds
  the names of its form fields, such as `tags.1._joinData.note`, from them.
- Associations join on the primary key of each entity, whatever its column name. The key must
  still be a single column.

- `Registry::verify_keys`: checks on a connection that every string key column (a string primary
  key, and the string columns of associations) compares and stores values exactly as Rust does,
  and returns a `context::Connection` for `Context::new`. It reports all unusable columns at once
  (`VerifyKeysError::Columns`), and runs no query when no string key is registered. Usable columns
  are `VARCHAR` with the collation `utf8mb4_0900_bin` on MySQL, `varchar` or `text` with a
  deterministic collation in a UTF-8 database on PostgreSQL, and a column with TEXT affinity
  and the built-in `BINARY` collation on SQLite. SQLite primary keys and unique indexes must
  also use `BINARY` for these columns.
- Enable the `sqlite` feature for string keys on SQLite. It reads column metadata through
  SQLite's native API. Other databases and registries without string keys do not need it.
- Virtual fields: values a Dome computes per row for the JSON output and the display name of a
  target. Declare `const FULL_NAME: VirtualField<users::Entity, String> =
  VirtualField::new("full_name")` and register it with `DomeConfig::virtual_field(Self::FULL_NAME,
  |f| f.label(..).value(full_name))`. The value function has the shape of an association `finder`:
  `for<'a> fn(&'a Context, &'a Model) -> VirtualFuture<'a, T>`, so it may read the DB or a
  `Context` extension. `T` is `String`, `i32`, `i64`, `bool`, `NaiveDate`, `DateTime<Utc>`,
  `Decimal` (with `decimal(precision, scale)`) or an `Option` of one of them. It sets the JSON
  shape, the same as a column of that type, and the kind in the schema, `FieldSchemaKind::Virtual`
  with a `VirtualKind`.
  - `ColumnAccess::hide`, `ColumnAccess::can_read` and `DomeConfig::display_field` take a column or
    a virtual field of the Entity. A hidden virtual field is not computed, and a hidden display
    field gives the primary key as `_label`.
  - `Repo::to_json` and `to_json_one` output the readable virtual fields after the columns, also
    on contained rows and in `_joinData`, computed one after another and once per row, also when
    the field is the display field. An error of the value function is returned.
  - The schema lists the readable virtual fields after the columns (`read_only` true, `required`
    false), also in the schemas of children and join tables, without computing them.
    `patch` refuses a virtual field: `read_only` when it is readable, `unknown` when hidden.
  - A virtual field is never written and cannot be used in conditions, ordering, association keys
    or unique checks; those take only columns. `EntityMeta::virtual_fields` lists the registered
    ones (`VirtualFieldMeta`), apart from `fields`.
  - Registration panics on a name that is reserved (`_label`, `_joinData`) or equals a column, an
    association or another virtual field, on a missing value function or decimal digits, and
    `Registry::verify` on a display field that is neither a column nor a registered virtual field.

### Changed

- **Breaking**. The definition of an Entity and the entry point to its rows are renamed. The trait
  an application implements for each Entity (configuration, permissions, validation and hooks) is
  `Dome`, and the type that `ctx.repo::<D>()` and `tx.repo::<D>()` return, which reads and writes
  the rows, is `Repo`:

  | 0.2.0 | Now |
  |---|---|
  | `Repo` (the trait) | `Dome` |
  | `RepoHandle` | `Repo` |
  | `DefaultRepo` | `DefaultDome` |
  | `RepoConfig` | `DomeConfig` |
  | `Repo::repo_name` | `Dome::dome_name` |
  | `Registry::repo` | `Registry::dome` |
  | `layer::repo_of` | `layer::dome_of` |

  `Dome`, `DefaultDome`, `DomeConfig` and `FieldConfig` are in the new module `cakedome::dome`;
  the paths `cakedome::registry::RepoConfig` and `cakedome::registry::FieldConfig` are gone. `Repo`
  stays in `cakedome::repo`. `Dome`, `DefaultDome` and `Repo` are also at the crate root, and
  `Dome`, `DefaultDome`, `DomeConfig` and `Repo` in `prelude`. Error and panic messages that named
  the definition say "Dome" instead of "Repo", such as "a Dome with the same name is registered
  twice" and "is registered with a Dome of a different type".

  Unchanged: `ctx.repo` and `tx.repo` (only the returned type is renamed), `RepoError`,
  `PatchError::Repo`, `RepoEntity`, `HasManyHandle`, `HasOneHandle`, `BelongsToHandle`,
  `ManyToManyHandle`, `HasManyOf`, `HasOneOf`, `BelongsToOf`, `ManyToManyOf`, `Key<D>` and
  `Registry::add`. The rename preserves permission strings (`entity.<name>.<action>`).
- **Breaking**. `Registry::new(entity_labels, labels)` no longer takes table rules. A Repo
  manages only the columns its Dome's `initialize` names: without settings a table has no managed
  column and deletes physically, even with columns such as `is_active` or `modified`. Among
  `hard_delete`, `soft_delete` and `activatable`, and for each managed column, the last setting
  wins, and a flag set before `hard_delete` is no longer managed. `unique` and `warn_duplicate`
  groups add up, and labels and defaults stay whatever the order of the settings.
- **Breaking**. `Lifecycle::SoftDelete` and `Activatable` hold their flag column. `EntityMeta`
  has `lifecycle`, `created_column`, `modified_column`, `order_column`, `uniques` and
  `warn_duplicates` in place of `spec`. `meta::fields_of::<E>()` takes no argument, and
  `meta::default_order` and `layer::active_filter` take the `EntityMeta`.
- **Breaking**. The Repo of a Dome that is not registered returns `NotRegistered` for every read
  and write, also for the system identity, before touching the database.
- **Breaking**. `patch` no longer requires the `modified` value at the top of the body, and
  `save_patch` no longer compares it. A body that still sends it there is a `BadRequest`, so a
  client that relies on the check is not silently left without it; pass the value to
  `save_patch_if`. `save_patch` never returns `Conflict`.
- **Breaking**. `patch(None, ..)` fills only the omitted columns the caller can write with their
  defaults. A column the caller cannot write stays `NotSet`: it gets neither its fixed default nor
  its `default_from` value (the dynamic default is not computed), and it is not `required`.
  Before, defaults also filled such columns.
- Changing the primary key in a Dome hook during an update now returns `ManagedColumn` before
  writing to a row that did not pass the edit checks.

- **Breaking**. A registry with a string key needs a verified connection: every read and write of
  a Repo fails with the new `RepoError::UnverifiedKeys` on any other one. Before, a collation that
  ignores case could leave children out of `contain`, and saving the list back with
  `SaveStrategy::Replace` deleted them. To migrate, change the key columns to a usable definition,
  call `registry.verify_keys(&db).await?` once per pool after `registry.verify()`, and pass the
  result to `Context::new`. Registries with only `i64` and `Uuid` keys need no change.
- **Breaking**. `Context::new` and `new_shared` take `impl Into<context::Connection>`. A
  `DatabaseConnection` still works as it is.
- **Breaking**. `RowKey` is sealed to `i64`, `Uuid` and `String`, and `RowId` is non-exhaustive,
  like `KeyKind`. Include a wildcard arm when matching it.
- **Breaking**. `Registry::add` panics for a `String` primary key with the column type `Text`.
  Declare its length with `String(StringLen::N(n))`.
- Typed saves reject empty string keys with `required` and oversized ones with `max_length`
  before checking references. A nullable foreign key may still be `None`. The same checks run
  just before writing, since MySQL and PostgreSQL can silently truncate trailing spaces.
- A string primary key assigned by `before_save` or `new_key` that already exists produces
  the same `unique` field error as a key from the caller.
- On PostgreSQL, a save, delete or `Transaction::commit` returns an error when a hook, an observer
  or the application ignored a failed statement in its transaction, because PostgreSQL then commits
  nothing. Run a statement whose error you want to ignore in a savepoint (`ctx.begin()`).
- A transaction that the database ended (such as a deadlock on MySQL), or whose savepoint was
  cancelled while it was being opened, refuses every later Repo operation and `commit`. Before,
  later writes could be committed on their own and survive a `rollback`.
- Repo reads and `touch` wait for a save or delete in progress on the same transaction. This keeps
  a failed save from undoing a `touch` and prevents a concurrent read from blocking rollback on
  cancellation, which could return an open transaction to the pool. Await direct queries through
  `ctx.conn()` separately.
- Single saves and deletes now read and write in one transaction, so on SQLite they can fail with
  `database is locked` when another connection writes at the same time. Try them again.
- **Breaking**. `Repo::delete` and `purge` never change children or join rows. While a row
  of a registered hasMany, hasOne or many-to-many still refers to the row, they return
  `RepoError::Restricted` with the association name and delete nothing. A soft delete counts the
  rows that are not soft-deleted, deactivated `Activatable` rows included; a hard delete and
  `purge` count soft-deleted rows too. Declarations that share the parent column, the child or
  join table and its foreign key are checked once, under the first registered name. Neither
  `filter`, `finder` nor any permission narrows the check. The row is read with
  `SELECT … FOR UPDATE` first, so a child that an operation running at the same time adds is
  seen. `before_delete` runs before the check. In 0.2.0 `delete` deleted the children and join
  rows of `dependent` associations and left the others. To migrate, release them first in the
  same transaction.
- **Breaking**. `Association::delete_dependents` is replaced by `check_parent_delete`, which returns
  `Restricted` while a row refers to the parent. The default finds no reference.
- **Breaking**. `Patching::patch` converts one row. An association name in `data` is an `unknown`
  field error, and a body with `associated` is a `BadRequest`. Save the associations with the
  operations above.
- **Breaking**. A hasMany, hasOne or many-to-many declaration with a `filter` or a `finder` is
  read-only: every association operation through it returns a `Db` error before writing. Write
  through a declaration without them. `sort` and `label` do not restrict writes.
- **Breaking**. The relation schemas have no `save`, and a hasMany has no `reorderable`. The child
  schema of a hasMany and the join schema of a many-to-many show the order column like any other
  column, following `column_access`; the foreign keys the association sets are left out.
- **Breaking**. The belongsTo reference check of a save applies no `finder`: the target must exist
  and be selectable through the target Dome (`can(View)`, `row_access(View)`, `before_find`, soft
  delete). A foreign key column with several belongsTo is checked once. `belongs_to(..).select`
  still applies the `finder` of the association it is given. Check rules that every save must
  follow in `Dome::validate`.
- Reads of target rows that decide an association (whether a target exists, is visible or
  matches the association's condition, as in `layer::selectable`, the belongsTo reference check of
  a save and the targets of `select`, `attach` and `sync`) take a shared lock as strong as the
  database's own foreign key check: `FOR KEY SHARE` on PostgreSQL, which does not hold up updates
  of the target's non-key columns, and `FOR SHARE` on MySQL.
- On PostgreSQL, the database role needs the `UPDATE` privilege on at least one column of every
  table whose rows cakedome locks, besides `SELECT`: the tables it writes, the parent of an
  association operation and the tables a save refers to (belongsTo targets and the targets of
  `select`, `attach` and `sync`). PostgreSQL refuses any row lock without it, so a role that
  could only read a referenced table in 0.2 now gets `permission denied` from the save.
- `save_patch` reads the row with `SELECT … FOR UPDATE` to leave out the values equal to it, as
  `belongs_to(..).select` and `clear` do. The row stays locked until the transaction ends, also
  when nothing is written (SQLite has no row lock).

- **Breaking**. Permissions are methods of `Dome`: `TablePolicy::can`, `scope` and `columns`
  are `Dome::can`, `row_access` and `column_access`, and every bound `R: GuardedRepo` is
  `D: Dome`. `RepoHandle::columns()` (now `Repo`) and `layer::TargetOps::columns` are
  `column_access`. An association is usable when the target (and the join table) may be viewed
  and, for belongsTo, the foreign key column is readable. The answers are reused within a
  `Context` as before.
- **Breaking**. A refusal of one row is an `Err(RepoError::Forbidden)` from `before_save` or
  `before_delete`. An update that writes nothing is therefore not refused per row, and
  `save_if` returns `Conflict` before `before_save` can refuse.
- **Breaking**. Seeds, batches and lookups before login run with a `Context` of
  `BasicIdentity::system()`. It passes the default `can`, while the Dome's own `can`,
  `row_access`, `column_access`, hooks, validation and belongsTo reference checks still apply.
  `layer::read_in` takes no `unchecked` argument.
- **Breaking**. A save runs `can`, reads the current row (update), checks the caller's columns
  against `column_access`, checks the condition of `save_if`, then runs `before_save`, and
  validates (`validate`, references, unique, string keys) the values to write, the ones
  `before_save` set included. Warnings follow, then the write, `after_save` and the observers.
  `before_save` may fill a column the caller may not write; a caller that sends such a column is
  refused even if the hook would overwrite it. A hook that writes the soft delete flag or changes
  the primary key of an update returns `ManagedColumn` before validation. A hook may set
  `created` and `modified`, which are then written as set, and may change the foreign key of a
  child or the keys of a join row. An update without a column to write, including a `save_patch`
  whose values all equal the current row, runs no hook, validation or Warning.
- **Breaking**. `Transaction` no longer runs hooks after the commit. Send notifications from the
  application after the outermost commit.
- **Breaking**. `JsonFor::row_label` takes the `Context`, is async and returns a `Result`, as a
  virtual display field is computed there. `layer::NamedColumns` has the required method
  `can_read_named`, which also answers for virtual fields. `ColumnAccess::hide`, `can_read` and
  `DomeConfig::display_field` are generic over `ReadField`; calls with a column compile unchanged.
- **Breaking**. The types in `cakedome::schema` no longer implement `Serialize`. Applications
  build their own JSON from the typed schema and supply any `save` or `reorderable` settings.
  - `FieldSchema::kind` is a `FieldSchemaKind`: `Column(FieldKind)` or `Virtual(VirtualKind)`.
    `max_length`, `precision` and `scale` are removed; read the length and the digits from the
    kind.
  - `EntityInfo::key` is a `KeyKind`, and `FieldRef::entity` is `target`.
  - `EntityRef` and `ThroughRef` are removed. Each `RelationSchema` variant has `target`, a
    many-to-many also `through`, and a belongsTo `foreign_key` in place of `field`.
  - `Schema`, `EntityInfo`, `FieldSchema`, `FieldRef`, `NestedSchema`, `NestedEntityInfo` and
    `Permissions` are `#[non_exhaustive]`. Applications cannot construct them with struct
    literals. Their fields remain public, so an application can still set `field.reference = None`.
  - `FieldSchemaKind`, `VirtualKind` and `RelationSchema` are `#[non_exhaustive]`. Handle
    unknown variants when matching them. Applications can construct the existing variants of
    `FieldSchemaKind` and `VirtualKind`. Each `RelationSchema` variant is itself
    `#[non_exhaustive]`, so applications cannot construct it and must use `..` in its pattern.
- `Cargo.toml` declares `rust-version = "1.94"`, the version sea-orm 2.0.4 needs.
- cakedome no longer enables the `v4` feature of `uuid`; it uses only `v7`. An application that
  calls `Uuid::new_v4` enables `v4` on its own `uuid` dependency.

### Removed

- `RepoHandle::save_with` with `SaveWith` and `Nested`: the nested saves of children, join rows
  and belongsTo targets with a row.
- `RepoHandle::link`, `unlink`, `replace` and `replace_links`, and the `Linkable` trait.
- `.save()` and `.save(strategy)` on declarations, `SaveStrategy` (also from `prelude` and
  `registry`) and `RelationInfo::save`.
- `dependent` and `cascade_callbacks` on declarations, `RelationInfo::dependent` and
  `RelationInfo::cascade_callbacks`, and `Association::dependent` and `cascade_callbacks`.
- `Association::read_input`, with `RelationInput`, `NestedScope`, `PreparedChildren`,
  `PreparedParent`, `PrepareFn`, `PrepareFuture`, `PrepareParentFn`, `PrepareParentFuture`,
  `prepare_fn` and `prepare_parent_fn`.
- `Patching::patch_with` and `patch::PatchOptions`, with the nested rows of `patch` and the
  body's `associated`.
- `MarshalOptions`, with the hooks `before_marshal` and `after_marshal`. Change the body before
  `patch` in the application.
- The hooks `before_rules` and `after_rules`. Set values in `before_save` and add errors in
  `validate`.
- The hooks `after_save_commit` and `after_delete_commit`.
- `TablePolicy` (with `can_contain`), `EntityPolicy` (`can_add`, `can_edit`, `can_delete`) and
  `GuardedRepo`, also from `prelude`.
- `RepoHandle::unchecked` and `is_unchecked`, `Association::matching_condition_unchecked` and
  `association::target_subquery_unchecked`.
- `meta::TableRules`, `TableSpec` and `spec_for`, `Registry::spec_of`, `RepoConfig::table_spec`
  and `EntityMeta::spec`, also from `prelude`.
- `RepoHandle::save_if_unmodified`, `RepoConfig::optimistic_lock` and
  `EntityMeta::optimistic_lock`. Use `save_if` and `save_patch_if`.
- `RepoConfig::default_contain`, `EntityMeta::default_contain` and `Registry::default_contain_of`,
  with the check of the paths at registration and their limit of three levels. Use
  `Dome::default_contain`.
- `repo::MAX_CONTAIN_DEPTH` and `MAX_CONTAIN_PATHS`. A layer that limits the paths of a request
  defines its own limits.
- The `current` row of `PatchError::Conflict`.

Migrating from 0.2.0:

- The renames, in this order; a name left over fails to compile:
  1. Replace the word `Repo` with `Dome`, except in `PatchError::Repo`. This renames
     `impl Repo for`, the `use` lines, bounds such as `R: Repo` and `Repo<Entity = E>`, and
     `<X as Repo>::`; `RepoError`, `RepoEntity`, `RepoHandle` and `ctx.repo` are other words and
     stay. Then rename `RepoConfig` to `DomeConfig`, `DefaultRepo` to `DefaultDome`, `repo_name`
     to `dome_name` and `layer::repo_of` to `layer::dome_of`, and `Registry::repo` to
     `Registry::dome` where it is called on a `Registry` (`ctx.repo` has the same shape and
     stays). Write the paths `cakedome::registry::RepoConfig` and
     `cakedome::registry::FieldConfig` as `cakedome::dome::DomeConfig` and
     `cakedome::dome::FieldConfig`.
  2. Replace `RepoHandle` with `Repo`. Done before step 1, it would leave `Repo` naming both the
     definition and the entry point, so step 1 could no longer replace the word.
  3. Optionally, rename your types `XxxRepo` to `XxxDome`, and type parameters `R: Dome` to
     `D: Dome`.

  The examples below keep the 0.2.0 names on the 0.2.0 side and use the new ones on the other.

- `save_with(..).replace(ITEMS, rows)`: name what happens to each child. A child left out is no
  longer deleted unless you delete it.

  ```rust
  // 0.2.0
  orders.save_with(order.into_active_model()).replace(OrdersRepo::ITEMS, rows).save().await?;

  // now
  let tx = ctx.begin().await?;
  let items = tx.repo::<OrdersDome>().has_many(OrdersDome::ITEMS, order.id);
  items.delete(dropped_id).await?;
  items.update(kept_id, changes).await?;
  items.insert(new_item).await?;
  tx.commit().await?;
  ```

- `replace_links`: use `sync`. It keeps the attributes and order of the pairs it keeps; set them
  with `update_join`.

  ```rust
  // 0.2.0
  orders.replace_links(OrdersRepo::TAGS, &order, vec![5, 8]).await?;

  // now
  orders.belongs_to_many(OrdersDome::TAGS, order.id).sync(vec![5, 8]).await?;
  ```

- `dependent(true)`: remove it from the declaration and release the rows before the parent is
  deleted.

  ```rust
  // 0.2.0, with ITEMS and TAGS declared `.dependent(true)`
  orders.delete(order.id).await?;

  // now
  let tx = ctx.begin().await?;
  let orders = tx.repo::<OrdersDome>();
  orders.has_many(OrdersDome::ITEMS, order.id).delete_all().await?;
  orders.belongs_to_many(OrdersDome::TAGS, order.id).detach_all().await?;
  orders.delete(order.id).await?;
  tx.commit().await?;
  ```

- `TableRules`: move each table's settings into its Dome. To share conventions, write a function
  and call it first in each `initialize`; settings after it override it. Check that every soft
  delete and activatable table keeps its flag, or `delete` becomes physical.

  ```rust
  // 0.2.0
  let mut registry = Registry::new(AppRules, ENTITY_LABELS, LABELS);

  // now
  fn timestamps<E: EntityTrait>(t: DomeConfig<'_, E>, created: E::Column, modified: E::Column)
      -> DomeConfig<'_, E> {
      t.created_column(created).modified_column(modified)
  }

  impl Dome for OrdersDome {
      type Entity = orders::Entity;

      fn initialize(t: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
          use orders::Column::*;
          timestamps(t, Created, Modified).soft_delete(IsActive)
      }
  }

  let mut registry = Registry::new(ENTITY_LABELS, LABELS);
  ```

- `save_if_unmodified(am, t)`: `save_if(am, Column::Modified.eq(t))`. Pass the value as read from
  the database. A version column works the same way; set its next value yourself.
- The optimistic lock of `patch`: take the value out of the body before `patch` and pass it to
  `save_patch_if`. 0.2.0 also cut it to microseconds, as the database stores it.

  ```rust
  // 0.2.0: {"data": {..}, "modified": "2026-12-01T09:00:00.123456Z"}
  let saved = repo.save_patch(repo.patch(Some(id), &body).await?).await?;

  // now
  let expected = body
      .as_object_mut()
      .and_then(|b| b.remove("modified"))
      .and_then(|v| v.as_str().and_then(|s| s.parse::<DateTime<Utc>>().ok()));
  let patch = repo.patch(Some(id), &body).await?;
  let saved = match expected {
      Some(t) => repo.save_patch_if(patch, orders::Column::Modified.eq(t)).await?,
      None => repo.save_patch(patch).await?,
  };
  ```

- `optimistic_lock(false)`: remove it; `save_patch` no longer checks.
- A `default` or `default_from` on a column the caller cannot write: `patch(None, ..)` no longer
  sets it. Set the value in `before_save`, or as a database default when validation does not need
  it.
- `impl TablePolicy` and `impl EntityPolicy`: delete the empty ones and move the rest into
  `impl Dome` (add `#[async_trait]` to it). `scope` becomes `row_access` and `columns` becomes
  `column_access`. A `can_add`, `can_edit` or `can_delete` that returned false becomes an
  `Err(RepoError::Forbidden)` from `before_save` (by `mode` and `before`) or `before_delete`. A
  `can_contain` override goes away: restrict the target's Dome, or choose in the application
  which associations to offer.

  ```rust
  // 0.2.0
  #[async_trait]
  impl TablePolicy for OrdersRepo {
      async fn scope(&self, ctx: &Context, action: Action) -> Result<Condition, RepoError> { .. }
  }
  #[async_trait]
  impl EntityPolicy for OrdersRepo {
      async fn can_edit(&self, _ctx: &Context, before: &orders::Model, _after: &orders::ActiveModel)
          -> Result<bool, RepoError> { Ok(!before.confirmed) }
  }

  // now
  #[async_trait]
  impl Dome for OrdersDome {
      type Entity = orders::Entity;

      async fn row_access(&self, ctx: &Context, action: Action) -> Result<Condition, RepoError> { .. }

      async fn before_save(&self, _ctx: &Context, _am: &mut orders::ActiveModel, _mode: WriteMode,
          before: Option<&orders::Model>) -> Result<(), RepoError> {
          if before.is_some_and(|order| order.confirmed) {
              return Err(RepoError::Forbidden);
          }
          Ok(())
      }
  }
  ```
- `ctx.repo::<R>().unchecked()`: build a `Context` with `BasicIdentity::system()` for the batch or
  seed, and check what it is allowed to do. A Dome's own rules still apply to it, including the
  belongsTo reference check that `unchecked()` skipped; a rule that compares `user_id()` must
  handle the system with `is_system()`. Do not switch to the system because of a value sent by a
  user.

  ```rust
  let system = Context::new(BasicIdentity::system(), db, AuthzMark::default(), registry);
  let rows = system.repo::<OrdersDome>().find().all().await?;
  ```
- `before_rules`: move it to `before_save`; its values are now validated. `after_rules`: add the
  errors in `validate`. `before_marshal` and `after_marshal`: change the JSON before `patch`, or
  the values in `before_save`. `after_save_commit` and `after_delete_commit`: run the work after
  the application's outermost `commit` returns, and record what must roll back with the save in
  an observer.
- `.default_contain([..])` in `initialize`: return the paths from `Dome::default_contain`.

  ```rust
  // 0.2.0
  fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
      e.association(Self::CUSTOMER).association(Self::ITEMS).default_contain(["customer", "items"])
  }

  // now
  fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
      e.association(Self::CUSTOMER).association(Self::ITEMS)
  }

  fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
      vec!["customer", "items"]
  }
  ```

- Several belongsTo on one foreign key: a schema gives the column a `reference` only for the one
  `Dome::schema_refs` chooses. A save checks the key once without a `finder`; move a rule that
  every save must follow into `Dome::validate`.
- `PatchError::Conflict { current }`: match `PatchError::Conflict` and read the row with
  `get_detail` when it is shown.
- The errors of `attach`, `detach` and `sync` keyed `tags.1` or `tags.1._joinData.note`: read
  `RepoError::IndexedValidation` and build those names from `index` and `field`. The errors of a
  hasOne row keyed `billing.billing_name` are now keyed `billing_name`.
- Build the JSON for your application from the typed schema. The guide includes a
  [field example](docs/guide.md#14-schema). The table maps the 0.2.0 keys to their sources.

  | 0.2.0 | Now |
  |---|---|
  | `type` of a field | `FieldSchema::kind` (`FieldKind::as_str` or `VirtualKind::as_str` for the name) |
  | `maxLength` | `FieldKind::String { max_length }` |
  | `precision`, `scale` | `FieldKind::Decimal { precision, scale }`, `VirtualKind::Decimal { precision, scale }` |
  | `readOnly` | `read_only` |
  | `displayField` | `display_field` |
  | `key` | `EntityInfo::key`, a `KeyKind` (`KeyKind::as_str` for the name) |
  | `ref.entity`, `ref.relation` of a field | `reference.target`, `reference.relation` |
  | `kind` of a relation | the `RelationSchema` variant |
  | `field` (belongsTo), `foreignKey` | `foreign_key` |
  | `ref.entity`, `ref.through` of a relation | `target`, `through` |
  | `orderBy` | `order_by` |
  | `joinSchema` | `join_schema` |
  | `save`, `reorderable` | The application's save and ordering rules. `order_by` gives only the first column name. |

## [0.2.0] - 2026-12-13

### Added

- `Find::has`, `has_where` and `doesnt_have` (also on `FindWith`): keep the rows that have, or do
  not have, a row of an association, with the registered association conditions and the target's
  Policy, scope, soft delete and `before_find`. They fail with `Forbidden` if the association is
  not `usable`. `doesnt_have` keeps a row whose column or whose child's foreign key is NULL.
- `Association::matching_condition_unchecked`, used by `has` and the others on an `unchecked`
  handle; the target is read without its Policy checks and scope. The default returns an error,
  so existing custom association kinds keep compiling. `association::target_subquery_unchecked`
  helps implement it.
- `Association::read_order`: the order the targets are read in (the `finder` order, then
  `sort`), which the schema uses for a hasMany's `orderBy` and `reorderable`. The default returns
  `info().sort`, so existing custom association kinds keep compiling.
- `Find::with_count` (hasMany) and `with_exists` (hasMany and hasOne), also on `FindWith`, read
  with `Loaded::count` and `Loaded::exists`: one `GROUP BY` statement per association, whatever
  the number of rows, under the same checks and conditions as reading the children. The DB
  matches the children to the parents, as with `has`, so a string key under a collation that
  ignores case gives the same result in both.
- `Context::begin_with`: begins a transaction with an isolation level. Returns an error inside a
  transaction and on SQLite.
- `Find::chunk_by_id` and `FindWith::chunk_by_id`, returning `repo::Chunks`: reads the rows in
  pages in ascending primary key order (keyset paging) with `Chunks::next_page`, each page with
  the same checks, `contain` and aggregates as `FindWith::all`.
- `RepoConfig::activatable`, `soft_delete`, `hard_delete`, `created_column`, `modified_column`
  and `order_column`: set the managed columns of `TableSpec` by the entity's column type. Each
  goes through `table_spec`, so the same checks run and the later setting wins.
- `schema` module: `RepoHandle::schema` and `new_schema` build a typed `Schema` (fields,
  relations and permissions) for the current Identity, which serializes to
  the JSON of a generic layer. `layer::schema_for_response` builds it from a resolved
  `ContainTree` for a layer's response, and `schema::field_schemas` builds the field part.
  `displayField` is the primary key when the display field is not among the output fields
  (hidden, internal or unreadable). A hasMany names the first column its children are read by as
  `orderBy` (the order of the association's `finder` first, then its `sort`), and is
  `reorderable` only when reading gives back the order saved (`Replace` with an order column, and
  a `finder` order and `sort` that together are empty or start with the order column ascending). Input widgets are left to the layer: a field has `ref` when it is the
  foreign key of a usable belongsTo without a `binding_key`.

### Removed

- Removed `RepoConfig::on_change`, `EntityMeta::on_change` and the registry types `Effect`,
  `EffectMeta` and `OnChange`. Handle changes to form fields in the UI. The
  `ChangeObserver::on_change` callback for writes is unchanged.

### Fixed

- A `table_spec` naming a column the entity does not have passed registration and
  `Registry::verify`: with a soft-delete `active_column` misnamed, reads returned soft-deleted
  rows and deletes removed rows physically, and a unique or warning group naming a missing column
  was skipped on save (an empty group panicked). `Registry::verify` now panics on a spec column
  (active, created, modified, order, defaults, uniques, warn_duplicates) that does not exist and
  on an empty unique or warning group. Without `verify`, the reads and deletes of a table whose
  active column is missing fail with `RepoError::Db` and change nothing, and a unique or
  warn_duplicates group naming a missing column, or an empty group, makes saves fail with
  `RepoError::Db` before any check or write.
- `contain` took the parent keys from the declaration given at the call, so a declaration of the
  same name and type with another `binding_key` or foreign key than the registered one attached
  children to the wrong parents. It now uses the registered declaration, as loading does.
- With a string primary key whose column is not named `id`, the duplicate check before saving
  and the `required` error for a key that cannot be made are on the key column, not on `id`.
- A belongsTo whose foreign key is `hidden`, not readable under the column Policy, or readable
  only in some rows (`read_where`) is not usable: `default_contain` leaves it out, and an explicit
  `contain` or `load` fails with `Forbidden` (`unchecked` skips the check). In 0.1.2 an
  association through a hidden foreign key could be contained and read, an explicit `contain`
  read the target even when the column Policy did not let the foreign key be read, and the
  target's primary key revealed the value of a foreign key hidden in some rows by `read_where`.

### Changed

- The rustdoc of `binding_key` now states a limitation unchanged from 0.1.2: `load` and `contain`
  match the rows read to their parents by comparing string keys in Rust, byte for byte, so with a
  collation that ignores case or accents a row the DB matches may not be attached.

## [0.1.2] - 2026-11-26

### Added

- `layer::TargetOps`: operations on the target of an association, run with the target Repo type
  so that a layer on top of the ORM can handle the target without looking it up by name: `name`,
  `can`, `columns`, `rows_json` (reads target rows by id as JSON with their labels and a contain
  tree), `target_of` (the target of one of the target's associations) and `column`.
- `layer::target_ops::<S>(association)` and `layer::ops_of::<R>()` to get the `TargetOps` of an
  association's target or of a Repo type. `target_ops` works with custom association kinds whose
  `typed_contain` is built with `repo::typed_contain`.
- `layer::NamedColumns`: column access looked up by field (`table_readable`, `table_writable`,
  `read_scope`), implemented for `ColumnAccess<E>`.
- `layer::DynColumn`: a column with its type erased that builds the same expressions as
  `ColumnTrait`, including the `save_as` cast of values.
- `Association::join_ops`: the `TargetOps` of the join table of a many-to-many; `None` by default,
  so existing custom association kinds keep compiling.

## [0.1.1] - 2026-11-08

### Fixed

- `save_with(..).belongs_to(..)` inserted a target whose primary key was `Unchanged` (for example
  an `ActiveModel` made from a loaded `Model`), which failed with a duplicate key error. Like every
  other save path, only a `NotSet` primary key now inserts; an `Unchanged` one updates the row.
- The panic message for a many-to-many whose owner does not have a single `id` primary key now
  names the owner `parent` instead of `target`.

### Changed

- `Registry::verify` now also checks built-in declarations (`BelongsToOf`, `HasManyOf`,
  `HasOneOf`, `ManyToManyOf`) added with `RepoConfig::add_association`: their Repo types must
  match the registered Repo types, and their single `id` primary key is checked as with
  `association`. A registration that passed `verify` in 0.1.0 with mismatched types now panics at
  startup.

## [0.1.0] - 2026-11-08

First release.

[Unreleased]: https://github.com/suikui/cakedome/compare/v0.4.2...HEAD
[0.4.2]: https://github.com/suikui/cakedome/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/suikui/cakedome/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/suikui/cakedome/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/suikui/cakedome/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/suikui/cakedome/compare/v0.1.2...v0.2.0
[0.1.2]: https://github.com/suikui/cakedome/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/suikui/cakedome/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/suikui/cakedome/releases/tag/v0.1.0

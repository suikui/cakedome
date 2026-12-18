# Changelog

All notable changes to this project are documented in this file. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `RepoHandle::update(id, changes)` edits an existing row, with the same edit policy, validation
  and hooks as `save`. The key in the changes can be omitted or match the supplied key.
- `Registry::associations`, `association`, `associations_between` and `incoming_associations`
  look up direct declarations by registered Repo name.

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

### Changed

- Changing the primary key in a Repo hook during an update now returns `ManagedColumn` before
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
- Rows inside an association no longer take a new string primary key from JSON (`read_only`),
  also when the column is not named `id`. Use `Repo::new_key`.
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
- `SaveStrategy::Replace` removes the missing children first, so it fails while a kept child still
  refers to a removed one by a foreign key. Clear the reference in an earlier save.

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

[Unreleased]: https://github.com/suikui/cakedome/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/suikui/cakedome/compare/v0.1.2...v0.2.0
[0.1.2]: https://github.com/suikui/cakedome/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/suikui/cakedome/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/suikui/cakedome/releases/tag/v0.1.0

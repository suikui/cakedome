# Changelog

All notable changes to this project are documented in this file. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- **Breaking**. Primary keys, foreign keys and association binding keys now use only `i64` or
  `Uuid`. `RowKey` is sealed. `RowId` is non-exhaustive, like `KeyKind`. Include a wildcard arm
  when matching either enum. JSON input treats primary keys as read-only on both create and
  edit. Use `Repo::new_key` or a typed `insert` to supply application-assigned keys.
- To migrate a string identifier, keep it as a unique business code. Add an integer or UUID
  primary key and backfill referencing columns with the corresponding typed values before
  switching associations. Update callers that pass string IDs, including `BasicIdentity::user`.
  UUIDs still serialize as strings in JSON.

### Removed

- `RowKey for String`, `KeyKind::String`, `RowId::Str` and `From<String> for RowId`. Registration
  no longer adds a uniqueness check for a client-supplied string primary key.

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

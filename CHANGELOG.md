# Changelog

All notable changes to this project are documented in this file. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

Saving a row no longer writes its associations. The application calls an explicit operation for
each change to children, join rows or a belongsTo foreign key, and deletes a parent only after
releasing the rows that refer to it. The nested saves of 0.2.0 are removed.

Each Repo now states its own table settings in `Repo::initialize`: the table rules are removed,
and nothing is guessed from table or column names. Optimistic locking is no longer a table
setting: the caller passes a condition to `save_if`, `save_patch_if` or `edit_relations_if`.
See "Migrating from 0.2.0" at the end of this section.

### Added

- `RepoHandle::update(id, changes)` edits an existing row, with the same edit policy, validation
  and hooks as `save`. The key in the changes can be omitted or match the supplied key.
- `Registry::associations`, `association`, `associations_between` and `incoming_associations`
  look up direct declarations by registered Repo name.
- `Registry::metas_for_table` returns every registered entity on a physical table, as one table
  can be served by several Repos.
- Explicit association operations, each on the parent's current rows of one association:
  - belongsTo: `select(target)` points the parent's foreign key at a target that can be selected
    (`invalid_ref` otherwise), and `clear()` sets a nullable one to NULL (`required` otherwise).
    Both write the parent like `RelationEdit::update`, and never write the target.
  - hasOne: `current`, `insert`, `update`, `set` (update the current row or add one), `delete`
    and `nullify`.
  - hasMany: `insert`, `update`, `append` (`Child::Insert` and `Child::Update`, in order, returning
    the keys), `delete`, `delete_all`, `nullify` and `reorder`. Children an operation does not name
    are kept.
  - Many-to-many: `attach`, `detach`, `sync`, `update_join` and `reorder`. They write join rows
    only; the targets are kept. `sync` deletes the pairs of other targets and adds the missing
    ones, keeping the attributes and order of the pairs it keeps.

  Children and join rows are read and written through their own Repo, with its Policy, column
  permissions, validation, hooks and observers. cakedome sets the child's foreign key and the
  join row's two keys from the parent (`ManagedColumn` if the caller sets them); a child of another
  parent is `NotFound`. `nullify` keeps the child and sets its foreign key to NULL through the
  child Repo; a foreign key that is not nullable is `required` under the association name, and the
  child is not deleted instead. `delete_all`, `sync` and `reorder` run only when every row of the
  parent is visible through the Repos' scope and `before_find` (`Forbidden` otherwise, without
  telling which). `reorder` takes every row exactly once (`duplicate`, `not_found`, `incomplete`)
  and numbers the order column from 1, writing only the rows whose number changes; a Repo without
  an order column is a `Db` error. A row that a hook of an earlier row moved out of the
  association is a `Db` error. `attach` does not count a pair hidden by the join Repo's scope or
  `before_find`, so it adds a second pair for that target unless a unique index on the parent and
  target columns refuses it.
- `RepoHandle::edit_relations(id)` checks the parent's Edit policy, locks it with
  `SELECT … FOR UPDATE`, and returns a `RelationEdit` for several operations in one transaction: `has_many`, `has_one`, `belongs_to`, `belongs_to_many`
  and `update` for the parent's own columns. `RelationEdit::finish` advances the parent's
  `modified` once if only its children or links changed, and commits; if any operation failed, or
  the edit is dropped without `finish`, everything is rolled back. `insert_relations(am)` inserts
  a new parent and returns an edit that adds its first children and links without Edit on it.
  `edit_relations_if(id, condition)` also checks a condition on the locked parent once, after
  `can_edit` (`Conflict` if it is false).
- `RepoHandle::belongs_to`, `has_one`, `has_many` and `belongs_to_many(association, parent_id)`
  run each operation in its own edit; `only_if(condition)` checks the parent like
  `edit_relations_if`.
- `RepoHandle::save_if(am, condition)` updates a row only while `condition` holds on it, such as
  `Column::Version.eq(3)`, `Column::Modified.eq(read_at)` or `Column::Status.eq("draft")`. It
  locks the row and checks the condition in the save's transaction, after `can(Edit)`, the edit
  scope and `can_edit`, so two saves that read the same version cannot both succeed. A false
  condition is `Conflict` and changes nothing: no hook or observer runs. It is checked even when
  nothing changes, and `unchecked()` keeps it. It only updates: a row without a primary key is a
  `Db` error.
- `Patching::save_patch_if(patch, condition)`: `save_patch` with the condition of `save_if`. A false
  condition returns `PatchError::Conflict` with the current row, as `get` would return it.
- `Find::lock_exclusive()` reads rows with `SELECT … FOR UPDATE` on PostgreSQL and MySQL, for
  checks that must hold until the transaction (`Context::begin`) ends. SQLite has no row lock.
- `RepoConfig` checks the type of a managed column when it is set: the flag of `soft_delete` and
  `activatable` must be Boolean, `created_column` and `modified_column` DateTime, and
  `order_column` an `Integer`. Registration panics otherwise.
- `RepoHandle::begin_delete(id)` checks the parent's Delete policy (Edit is not needed), locks it,
  runs `before_delete` once and returns a `RelationDelete`. It offers only operations that release
  the rows referring to the parent: `has_many(..)` (`delete`, `delete_all`, `nullify`),
  `has_one(..)` (`delete`, `nullify`) and `belongs_to_many(..).detach_all()`, which deletes every
  join row of the parent, also those whose target is soft-deleted or missing.
  `RelationDelete::finish` checks the references again and deletes the parent. A failure, or
  dropping the deletion without `finish`, rolls back the changes to the children too.
- `RepoError::Restricted(association)`: a row of the association still refers to the row to
  delete.
- The message key `incomplete` ("Every row must be given exactly once"), for a `reorder` that
  leaves a row out.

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

- **Breaking**. `Registry::new(entity_labels, labels)` no longer takes table rules. A Repo
  manages only the columns its `initialize` names: without settings a table has no managed
  column and deletes physically, even with columns such as `is_active` or `modified`. Among
  `hard_delete`, `soft_delete` and `activatable`, and for each managed column, the last setting
  wins, and a flag set before `hard_delete` is no longer managed. `unique` and `warn_duplicate`
  groups add up, and labels and defaults stay whatever the order of the settings.
- **Breaking**. `Lifecycle::SoftDelete` and `Activatable` hold their flag column. `EntityMeta`
  has `lifecycle`, `created_column`, `modified_column`, `order_column`, `uniques` and
  `warn_duplicates` in place of `spec`. `meta::fields_of::<E>()` takes no argument, and
  `meta::default_order` and `layer::active_filter` take the `EntityMeta`.
- **Breaking**. A Repo that is not registered returns `NotRegistered` for every read and write,
  also with `unchecked()`, before touching the database.
- **Breaking**. `patch` no longer requires the `modified` value at the top of the body, and
  `save_patch` no longer compares it. A body that still sends it there is a `BadRequest`, so a
  client that relies on the check is not silently left without it; pass the value to
  `save_patch_if`. `save_patch` never returns `Conflict`.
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
- **Breaking**. `RepoHandle::delete` and `purge` never change children or join rows. While a row
  of a registered hasMany, hasOne or many-to-many still refers to the row, they return
  `RepoError::Restricted` with the association name and delete nothing. A soft delete counts the
  rows that are not soft-deleted, deactivated `Activatable` rows included; a hard delete and
  `purge` count soft-deleted rows too. Declarations that share the parent column, the child or
  join table and its foreign key are checked once, under the first registered name. Neither
  `filter`, `finder` nor any Policy narrows the check. The row is read with `SELECT … FOR UPDATE`
  first, so a child that an edit running at the same time adds is seen. In 0.2.0 `delete` deleted
  the children and join rows of `dependent` associations and left the others. To migrate, release
  them with `begin_delete`.
- **Breaking**. `Association::delete_dependents` is replaced by `check_parent_delete`, which returns
  `Restricted` while a row refers to the parent. The default finds no reference.
- **Breaking**. `Patching::patch` converts one row. An association name in `data` is an `unknown`
  field error, and a body with `associated` is a `BadRequest`. Save the associations with the
  operations above.
- **Breaking**. A hasMany, hasOne or many-to-many declaration with a `filter` or a `finder` is
  read-only: every association operation through it returns a `Db` error before writing. Write
  through a declaration without them. `sort` and `label` do not restrict writes.
- **Breaking**. The relation schemas have no `save`. A hasMany has no `reorderable`, and its child
  schema leaves out the order column, which `reorder` sets.
- Reads of target rows that decide an association (whether a target exists, is visible or
  matches the association's condition, as in `layer::selectable`, the belongsTo reference check of
  a save and the targets of `select`, `attach` and `sync`) take a shared lock as strong as the
  database's own foreign key check: `FOR KEY SHARE` on PostgreSQL, which does not hold up updates
  of the target's non-key columns, and `FOR SHARE` on MySQL.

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
- `MarshalOptions::association`: `patch` converts only the row itself, so a marshal hook never
  sees a row converted for an association.
- `meta::TableRules`, `TableSpec` and `spec_for`, `Registry::spec_of`, `RepoConfig::table_spec`
  and `EntityMeta::spec`, also from `prelude`.
- `RepoHandle::save_if_unmodified`, `RepoConfig::optimistic_lock` and
  `EntityMeta::optimistic_lock`. Use `save_if` and `save_patch_if`.

Migrating from 0.2.0:

- `save_with(..).replace(ITEMS, rows)`: name what happens to each child. A child left out is no
  longer deleted unless you delete it.

  ```rust
  // 0.2.0
  orders.save_with(order.into_active_model()).replace(OrdersRepo::ITEMS, rows).save().await?;

  // now
  let mut edit = orders.edit_relations(order.id).await?;
  let mut items = edit.has_many(OrdersRepo::ITEMS);
  items.delete(dropped_id).await?;
  let ids = items
      .append(vec![Child::Update(kept_id, changes), Child::Insert(new_item)])
      .await?;
  items.reorder(ids).await?;
  let order = edit.finish().await?;
  ```

- `replace_links`: use `sync`. It keeps the attributes and order of the pairs it keeps; set them
  with `update_join` and `reorder`.

  ```rust
  // 0.2.0
  orders.replace_links(OrdersRepo::TAGS, &order, vec![5, 8]).await?;

  // now
  orders.belongs_to_many(OrdersRepo::TAGS, order.id).sync(vec![5, 8]).await?;
  ```

- `dependent(true)`: remove it from the declaration and release the rows before the parent is
  deleted.

  ```rust
  // 0.2.0, with ITEMS and TAGS declared `.dependent(true)`
  orders.delete(order.id).await?;

  // now
  let mut deletion = orders.begin_delete(order.id).await?;
  deletion.has_many(OrdersRepo::ITEMS).delete_all().await?;
  deletion.belongs_to_many(OrdersRepo::TAGS).detach_all().await?;
  deletion.finish().await?;
  ```

- `TableRules`: move each table's settings into its Repo. To share conventions, write a function
  and call it first in each `initialize`; settings after it override it. Check that every soft
  delete and activatable table keeps its flag, or `delete` becomes physical.

  ```rust
  // 0.2.0
  let mut registry = Registry::new(AppRules, ENTITY_LABELS, LABELS);

  // now
  fn timestamps<E: EntityTrait>(t: RepoConfig<'_, E>, created: E::Column, modified: E::Column)
      -> RepoConfig<'_, E> {
      t.created_column(created).modified_column(modified)
  }

  impl Repo for OrdersRepo {
      type Entity = orders::Entity;

      fn initialize(t: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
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

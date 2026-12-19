# cakedome guide

[日本語](guide.ja.md)

This guide walks through using cakedome in an application. The examples use five tables:

| Table | Columns | Kind |
|---|---|---|
| `customers` | `id`, `name`, `email`, `is_active`, `created`, `modified` | soft delete |
| `orders` | `id`, `customer_id`, `title`, `is_active`, `created`, `modified` | soft delete |
| `order_items` | `id`, `order_id`, `name`, `seq`, `is_active`, `created`, `modified` | soft delete, ordered |
| `master_tags` | `id`, `code`, `name`, `is_active` | master (deactivated, never deleted) |
| `setting_order_tags` | `id`, `order_id`, `tag_id`, `seq` | join table of orders and tags |

Each entity is an ordinary SeaORM entity (`DeriveEntityModel`, with an empty `Relation`).
Associations are declared on the Repos instead.

1. [Setup](#1-setup)
2. [Table settings](#2-table-settings)
3. [Repos](#3-repos)
4. [Policies](#4-policies)
5. [Registry and Context](#5-registry-and-context)
6. [Reading](#6-reading)
7. [Writing](#7-writing)
8. [Saving request data](#8-saving-request-data)
9. [Hooks and observers](#9-hooks-and-observers)
10. [Messages](#10-messages)
11. [Values on the Context](#11-values-on-the-context)
12. [Building layers](#12-building-layers)

## 1. Setup

```toml
[dependencies]
cakedome = "0.1"
sea-orm = { version = "2.0", features = ["macros", "sqlx-mysql", "runtime-tokio-rustls"] }
```

Enable the database driver and async runtime your application uses on SeaORM. For string keys
on SQLite, also enable the `sqlite` feature on cakedome so `Registry::verify_keys` can read
the column collations. Most items come in with:

```rust
use cakedome::prelude::*;
use sea_orm::entity::prelude::*;
```

## 2. Table settings

cakedome guesses nothing from table or column names. Each Repo names its managed columns in
`Repo::initialize`, or on the `RepoConfig` that `Registry::add` returns. A table without settings
has no managed column, and `delete` removes its rows.

| Setting | Meaning |
|---|---|
| `soft_delete(column)` | `delete` sets the Boolean flag to false; reads see only rows where it is true |
| `activatable(column)` | Rows are deactivated with the flag, never deleted; inactive rows are still read |
| `hard_delete()` | `delete` removes the row (the default) |
| `created_column(column)`, `modified_column(column)` | DateTime columns cakedome sets on add and update |
| `order_column(column)` | An `i32` column that keeps the order of children and join rows, written by `reorder` |

The last of `soft_delete`, `activatable` and `hard_delete` wins, and so does the last setting of
each managed column; a flag set before `hard_delete` is no longer managed. Registration panics if
a column does not fit its role: the flag must be Boolean, the time columns DateTime and the order
column `Integer`.

Share your conventions with a function that each Repo calls first, so that the Repo's own
settings come after it:

```rust
fn tracked<E: EntityTrait>(
    e: RepoConfig<'_, E>,
    flag: E::Column,
    created: E::Column,
    modified: E::Column,
) -> RepoConfig<'_, E> {
    e.soft_delete(flag)
        .created_column(created)
        .modified_column(modified)
}
```

The order column can have any name (`seq` is only this example's convention). A join table without
one keeps no order, and its links are read in key order.

## 3. Repos

Each entity has a Repo: configuration, validation and hooks (`impl Repo`) and access rules
(`impl TablePolicy`, `impl EntityPolicy`). `DefaultRepo<E>` is a Repo with every default.

```rust
type CustomersRepo = DefaultRepo<customers::Entity>;
type OrderItemsRepo = DefaultRepo<order_items::Entity>;
type TagsRepo = DefaultRepo<master_tags::Entity>;

pub struct OrdersRepo;

impl OrdersRepo {
    pub const CUSTOMER: BelongsToOf<Self, CustomersRepo> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    pub const ITEMS: HasManyOf<Self, OrderItemsRepo> =
        HasManyOf::new("items", order_items::Column::OrderId);
    pub const TAGS: ManyToManyOf<Self, OrderTagsRepo, TagsRepo> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

#[async_trait]
impl Repo for OrdersRepo {
    type Entity = orders::Entity;

    fn initialize(e: RepoConfig<'_, orders::Entity>) -> RepoConfig<'_, orders::Entity> {
        use orders::Column::{Created, IsActive, Modified};
        tracked(e, IsActive, Created, Modified)
            .label("Order")
            .field(orders::Column::Title, |f| f.label("Title"))
            .association(Self::CUSTOMER)
            .association(Self::ITEMS)
            .association(Self::TAGS)
            .default_contain(["customer", "items"])
    }

    fn validate(&self, input: &ValidationInput<'_, orders::Entity>, errors: &mut FieldErrors) {
        if input.after.title.try_as_ref().is_some_and(|t| t.trim().is_empty()) {
            errors.add("title", "required", "Enter a title");
        }
    }

    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut orders::ActiveModel,
        mode: WriteMode,
        _before: Option<&orders::Model>,
    ) -> Result<(), RepoError> {
        if mode == WriteMode::Add && am.title.is_not_set() {
            am.title = Set("Untitled".to_string());
        }
        Ok(())
    }
}

pub struct OrderTagsRepo;

#[async_trait]
impl Repo for OrderTagsRepo {
    type Entity = setting_order_tags::Entity;

    // `attach` and `sync` set only the two foreign keys; a new pair goes last until `reorder`.
    async fn before_save(
        &self,
        _ctx: &Context,
        am: &mut setting_order_tags::ActiveModel,
        mode: WriteMode,
        _before: Option<&setting_order_tags::Model>,
    ) -> Result<(), RepoError> {
        if mode == WriteMode::Add && am.seq.is_not_set() {
            am.seq = Set(i32::MAX);
        }
        Ok(())
    }
}

impl TablePolicy for OrderTagsRepo {}
impl EntityPolicy for OrderTagsRepo {}
```

Associations are constants on the Repo, so foreign keys are typed columns:

| Declaration | The foreign key is on | Options |
|---|---|---|
| `BelongsToOf<S, T>` | `S` (this entity) | `binding_key`, `finder` |
| `HasManyOf<S, T>` | `T` (the children) | `filter`, `sort`, `label`, `binding_key`, `finder` |
| `HasOneOf<S, T>` | `T` (the child) | `filter`, `label`, `binding_key`, `finder` |
| `ManyToManyOf<S, J, T>` | `J` (the join table) | `filter`, `sort`, `label`, `binding_key`, `target_binding_key`, `finder` |

A declaration says how the tables are joined and how the rows are read; it holds no save or delete
setting. Saving a row never writes its associations: the application calls each association
operation explicitly ([section 7](#7-writing)).

`filter` and `finder` narrow the rows read and make a hasMany, hasOne or many-to-many declaration
read-only: an operation through it returns a `Db` error before writing. To write, use a
declaration without them, such as `items` next to a filtered `bulk_items`. `sort` and `label` do
not restrict writes, and `sort` never writes the order column.

Other settings in `initialize`:

| Method | Purpose |
|---|---|
| `label`, `labels`, `field(column, \|f\| f.label(..).default(..))` | Labels and per-field settings |
| `default(column, json)`, `default_from(column, dynamic)` | Fixed and per-request defaults on an add (`CurrentUserId`, `RefBy` or your `DynamicDefault`) |
| `hidden(column)` | Never read, written or shown |
| `unique([columns])`, `warn_duplicate([columns])` | Unique checks and duplicate Warnings |
| `default_contain([names])` | Associations loaded by `get_detail` and `contain_default` |
| `display_field(column)` | The column used as a row's label |
| `skip_observer(name)` | Skip an observer for this entity |
| `extension(value)` | Attach your own value, read with `Registry::extension` |

```rust
struct NotesRepo;

impl Repo for NotesRepo {
    type Entity = customer_notes::Entity;

    fn initialize(
        e: RepoConfig<'_, customer_notes::Entity>,
    ) -> RepoConfig<'_, customer_notes::Entity> {
        e.created_column(customer_notes::Column::Created)
            .modified_column(customer_notes::Column::Modified)
            .default(customer_notes::Column::Body, json!("(empty)"))
            .default_from(customer_notes::Column::CustomerId, CurrentUserId)
    }
}

impl TablePolicy for NotesRepo {}
impl EntityPolicy for NotesRepo {}
```

## 4. Policies

| Method | Default | Decides |
|---|---|---|
| `TablePolicy::can(ctx, action)` | the permission string `entity.<name>.<action>` | whether the action is allowed at all |
| `TablePolicy::scope(ctx, action)` | all rows | which rows can be seen or changed (a SQL condition) |
| `TablePolicy::columns(ctx)` | all columns | readable and writable columns, and columns hidden per row |
| `TablePolicy::can_contain(ctx, name)` | true | whether an association can be loaded |
| `EntityPolicy::can_add`, `can_edit`, `can_delete` | true | per-row decisions with the row's values |

```rust
#[async_trait]
impl TablePolicy for OrdersRepo {
    async fn scope(&self, ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        if action == Action::View || ctx.identity().can("entity.orders.all") {
            return Ok(Condition::all());
        }
        Ok(Condition::all().add(orders::Column::Title.not_like("locked%")))
    }

    async fn columns(&self, ctx: &Context) -> Result<ColumnAccess<orders::Entity>, RepoError> {
        let access = ColumnAccess::all();
        Ok(if ctx.identity().can("entity.orders.rename") {
            access
        } else {
            access.read_only(orders::Column::Title)
        })
    }
}

#[async_trait]
impl EntityPolicy for OrdersRepo {
    async fn can_delete(&self, _ctx: &Context, model: &orders::Model) -> Result<bool, RepoError> {
        Ok(model.customer_id != 0)
    }
}
```

- A denied `can` returns `Forbidden` for a logged-in identity and `Unauthenticated` otherwise; rows
  outside the `scope` are `NotFound`.
- `TablePolicy` answers are reused within one `Context`; `EntityPolicy` runs per row.
- `ctx.repo::<R>().unchecked()` skips every Policy decision (for seeds, batches and login).
- `ctx.repo::<R>().can(action)` and `.columns()` read the answers without acting, for example to
  show or hide buttons.

Identities: implement `Identity` on your user type (`user_id`, `has_permission`), or use
`BasicIdentity::user(id, role, PermissionSet::new(["entity.orders.*"]))`, `anonymous()` or
`system()`. `identity.can(..)` is always true for the system and false for anonymous.

## 5. Registry and Context

Build the registry once at startup:

```rust
let mut registry = Registry::new(&[("orders", "Order")], &[("title", "Title")]);
tracked(
    registry.add(CustomersRepo::new()),
    customers::Column::IsActive,
    customers::Column::Created,
    customers::Column::Modified,
);
tracked(
    registry.add(OrderItemsRepo::new()),
    order_items::Column::IsActive,
    order_items::Column::Created,
    order_items::Column::Modified,
)
.order_column(order_items::Column::Seq);
registry
    .add(OrderTagsRepo)
    .order_column(setting_order_tags::Column::Seq);
registry
    .add(TagsRepo::new())
    .activatable(master_tags::Column::IsActive);
registry.add(OrdersRepo);
registry.add(NotesRepo);
registry.observe(AuditLog);
registry.set_messages(&[("required", "必須です"), ("max_length", "{max} 文字以内")]);
registry.verify();
let registry = Arc::new(registry);
```

The two slices map entity names and column names to labels. `verify()` panics on mistakes such as
an association whose target is not registered or a foreign key whose type does not match.

Create a `Context` per request:

```rust
let identity = BasicIdentity::user(1, None, PermissionSet::new(["*"]));
let ctx = Context::new(identity, db.clone(), AuthzMark::default(), registry.clone());
```

`AuthzMark` records that some operation passed authorization; a request handler can check
`ctx.authz().is_marked()` and reject handlers that never checked anything.

Look up associations by registered Repo name with `registry.associations("orders")`, or
one by name with `registry.association("orders", "items")`. Use
`registry.associations_between("orders", "order_items")` to iterate over all declarations
in that direction. `registry.incoming_associations("orders")` yields pairs of source metadata
and association. These are registration details. Check permissions before exposing them.

## 6. Reading

```rust
let orders = ctx.repo::<OrdersRepo>();
let one = orders.get(order.id).await?;
let recent = orders
    .find()
    .filter(orders::Column::Title.contains("Sec"))
    .order_by_desc(orders::Column::Created)
    .limit(20)
    .all()
    .await?;
let n = orders.find().count().await?;
```

Load associations with `contain` (one `IN` query per association) and read them with `related`:

```rust
let rows = orders
    .find()
    .contain(OrdersRepo::CUSTOMER)
    .contain(OrdersRepo::ITEMS)
    .all()
    .await?;
for row in &rows {
    let customer = row.related(OrdersRepo::CUSTOMER).expect("contained"); // Option<&Loaded<..>>
    let items = row.related(OrdersRepo::ITEMS).expect("contained"); // &[Loaded<..>]
}
let json = orders.to_json(&rows).await?;
let items = orders.load(&recent, OrdersRepo::ITEMS).await?; // order id -> Vec<order_items::Model>
```

- Soft-deleted rows are never read. Targets of associations go through their own Repo's Policy.
- `to_json` returns only the columns the Policy lets this identity read.
- `get_detail(id)` reads one row with the `default_contain` associations.

## 7. Writing

```rust
let order = orders
    .save(orders::ActiveModel {
        customer_id: Set(customer.id),
        title: Set("First".into()),
        ..Default::default()
    })
    .await?;
```

`save` inserts or updates, runs the Policy, `validate`, unique and reference checks and the hooks,
and sets `created`, `modified` and the active flag. Errors are `RepoError`: `Validation(errors)`,
`Forbidden`, `NotFound`, `Duplicate` and so on.

Use `insert(am)` for a new row, including one with a caller-supplied key. Use
`update(id, changes)` to edit an existing row. Leave the primary key in `changes` unset or
supply the same key. A different key returns `ManagedColumn`. A missing or out-of-scope
row returns `NotFound`.

Associations: `save` writes only the row itself. Children, join rows and the parent's belongsTo
foreign key are written by operations the application calls, one at a time or several in one
edit:

```rust
use cakedome::repo::Child;

let item = order_items::ActiveModel {
    name: Set("Pen".into()),
    seq: Set(1),
    ..Default::default()
};
let mut edit = orders
    .edit_relations_if(order.id, orders::Column::Modified.eq(order.modified))
    .await?;
let ids = edit
    .has_many(OrdersRepo::ITEMS)
    .append(vec![Child::Insert(item)])
    .await?;
edit.belongs_to_many(OrdersRepo::TAGS).sync(vec![tag.id]).await?;
edit.has_many(OrdersRepo::ITEMS).reorder(ids).await?;
let order = edit.finish().await?;

let tags = orders.belongs_to_many(OrdersRepo::TAGS, order.id);
tags.detach(vec![tag.id]).await?;
tags.attach(vec![tag.id]).await?;
```

| Kind | Handle | Operations |
|---|---|---|
| belongsTo | `belongs_to(A, id)` | `select(target)`, `clear()` |
| hasOne | `has_one(A, id)` | `current()`, `insert(am)`, `update(changes)`, `set(am)`, `delete()`, `nullify()` |
| hasMany | `has_many(A, id)` | `insert(am)`, `update(id, changes)`, `append(rows)` (`Child::Insert`, `Child::Update`), `delete(id)`, `delete_all()`, `nullify(id)`, `reorder(ids)` |
| many-to-many | `belongs_to_many(A, id)` | `attach(ids)`, `detach(ids)`, `sync(ids)`, `update_join(target, changes)`, `reorder(targets)` |

- Rows an operation does not name are kept. `append(vec![])` changes nothing, and a child is
  deleted only by `delete` or `delete_all`. `sync` deletes join rows only; the tags themselves are
  kept.
- cakedome sets the child's foreign key and the join row's two keys from the parent; setting them
  yourself is `ManagedColumn`. A child of another parent is `NotFound`, and a target that cannot be
  selected is `invalid_ref`.
- Each child and join row is written through its own Repo, with its Policy, column permissions,
  validation, hooks and observers. Editing the parent's associations needs Edit on the parent.
- `nullify` keeps the child and sets its foreign key to NULL. If the column is not nullable, it is
  a `required` error; the child is not deleted instead.
- `delete_all`, `sync` and `reorder` need every row of the parent to be visible to the user
  (`Forbidden` otherwise). `reorder` takes every id exactly once (`duplicate`, `not_found`,
  `incomplete`) and numbers the order column from 1.
- A handle such as `orders.has_many(..)` runs each operation in its own transaction;
  `.only_if(condition)` checks the parent first, like `edit_relations_if`.
- `edit_relations(id)` locks the parent. `edit_relations_if(id, condition)` also checks a
  condition on it once, after the permission checks (`Conflict` if it is false).
  `edit.update(changes)` changes the parent's own columns. `finish` advances the parent's
  `modified` once when only children or links changed, and commits. If an operation failed,
  `finish` rolls the whole edit back, and so does dropping the edit without `finish`.
- `insert_relations(am)` inserts a new parent and returns an edit that adds its first children and
  links without Edit on the new row.

Transactions and conditional saves:

```rust
let tx = ctx.begin().await?;
let current = tx.repo::<OrdersRepo>().get(order.id).await?;
let mut am = current.clone().into_active_model();
am.title = Set("Second".into());
tx.repo::<OrdersRepo>()
    .save_if(am, orders::Column::Modified.eq(current.modified))
    .await?; // Conflict if someone saved in between
tx.commit().await?;
```

`save_if(am, condition)` updates a row only while the condition holds on it. It locks the row,
runs the usual permission and scope checks, then checks the condition in the same transaction. A
false condition is `Conflict`: nothing changes and no hook or observer runs. The condition can be
a version column (`Column::Version.eq(read)`, with the next version set in `am`), the `modified`
value read from the database, a business rule such as `Column::Status.eq("draft")`, or several of
them with `Condition::all()`. `save` and `update` check no condition.

For checks of your own, `find().lock_exclusive()` reads rows with `SELECT … FOR UPDATE` until the
transaction ends (SQLite has no row lock).

Dropping a `Transaction` without `commit` rolls back. Nested `begin` uses a savepoint.

On the same transaction, Repo reads, saves, deletes and `touch` wait for a save or delete to
finish its savepoint. A failed operation rolls back only its own changes. Use the `Context`
passed to a hook to read or save inside that savepoint. If you open a savepoint yourself, await
other work first and use the innermost transaction until you commit or roll it back.

Direct queries through `ctx.conn()` bypass this lock. Await them separately from other work on
the same transaction, including in hooks and Policies. If a save is cancelled while a direct query
holds the connection, SeaORM can panic and return an open transaction to the pool.

For PostgreSQL, we recommend this additional check when creating the pool. It closes a connection
if SQLx still tracks an open transaction when the connection returns to the pool.

```rust
use sea_orm::{ConnectOptions, Database, sqlx::Connection as _};

let mut options = ConnectOptions::new(url);
options.map_sqlx_postgres_pool_opts(|pool| {
    pool.after_release(|conn, _| Box::pin(async move { Ok(!conn.is_in_transaction()) }))
});
let db = Database::connect(options).await?;
```

If you already use `after_release`, include the check in your existing callback. This check
cannot prevent the panic or detect transactions that SQLx does not track, such as a raw `BEGIN`.

A transaction can become unusable, such as after a deadlock on MySQL. Every later Repo operation
on it and `commit` then return an error. Roll back and start the whole transaction again.

On SQLite, a save or delete can fail at once with `database is locked` when another connection
writes between its read and its write. Try it again.

Deleting:

| Method | `SoftDelete` | `Activatable` | `HardDelete` |
|---|---|---|---|
| `delete(id)` | sets the active flag to false | `NotDeletable` | deletes the row |
| `purge(id)` | deletes the row (also when already deactivated) | deletes the row | deletes the row |

Both check `can(Delete)`, the `scope`, `before_find` and `can_delete`, and run the delete hooks.
They never change children or join rows: while a row of a registered hasMany, hasOne or
many-to-many still refers to the parent, they fail with `RepoError::Restricted(name)`. A soft
delete counts the rows that are not soft-deleted, deactivated `Activatable` rows included; a hard
delete and `purge` count soft-deleted rows too. Rows the user cannot see and rows outside a
`filter` or `finder` count as well.

To delete a parent with its children, release them first:

```rust
let mut deletion = orders.begin_delete(order.id).await?;
deletion.has_many(OrdersRepo::ITEMS).delete_all().await?;
deletion.belongs_to_many(OrdersRepo::TAGS).detach_all().await?;
deletion.finish().await?;
```

`begin_delete` checks the parent's Delete permission (Edit is not needed), locks it and runs its
`before_delete` once. A deletion can only delete children, set their foreign key to NULL
(`nullify`) and detach every join row (`detach_all`, also those whose target is soft-deleted or
missing), each with the permissions of the child or join Repo. `finish` checks the references
again and deletes the parent. If anything fails, or the deletion is dropped without `finish`, the
changes to the children are rolled back too. The tags themselves are kept.

## 8. Saving request data

`patch` turns a JSON body into an ActiveModel with the first-stage validation; `save_patch`
saves it in one transaction:

```rust
let body = json!({"data": {"title": "Third"}});
let patch = orders.patch(Some(order.id), &body).await?;
let saved = orders.save_patch(patch).await?;
```

| Key | Meaning |
|---|---|
| `data` | Column values of the one row |
| `acceptWarnings` | Warning keys the user has accepted |

To save only if the row is unchanged, pass a condition to `save_patch_if`. It is checked like
`save_if`, and a false one returns `Conflict { current }` with the current row:

```rust
let patch = orders.patch(Some(order.id), &body).await?;
let saved = orders
    .save_patch_if(patch, orders::Column::Modified.eq(read_at))
    .await?;
```

`patch` does not read a `modified` key at the top level of the body: a body with one is a
`BadRequest`, so a client that still sends it does not silently lose its check. Take the value out
of the body and pass it as the condition.

`patch` converts one row. An association name in `data` is an `unknown` field error, and a body
with `associated` is a `BadRequest`. Save the associations with the operations of
[section 7](#7-writing), after the row or in the same `edit_relations`.

On updates, `save_patch` checks permissions (and `save_patch_if` its condition), then drops input
values equal to the current row before running the rules. If the form sends only unchanged
values, the rules still run, but there is no UPDATE, change to `modified`, or observer
notification. In code, `save` honors an explicit `Set` even when the value is unchanged.

`PatchError` tells what went wrong: `Invalid(FieldErrors)`, `Conflict { current }`,
`Warnings(..)`, `BadRequest(..)` or `Repo(RepoError)`. `FieldErrors` serializes as
`{"title": [{"code": "required", "message": "This field is required"}]}`; errors with values add
`params` (for example `{"max": 50, "unit": "chars"}`).

**When to reload the parent.** The row returned by `save_patch`, `edit.update` or `finish` is not
read again after every hook has run. For example, if an item's `after_save` updates the order
total in a separate write after `edit.update`, the order returned by `finish` can still carry the
old total and `modified`. Using that timestamp as the condition of the next edit can cause a
conflict even without another user editing the order.

If the application needs the latest values, reload the order after saving with
`let current = orders.get(saved.id).await?;`. This read uses the usual view permissions and
`before_find` filters. Use the reloaded values and their `modified` together for the next edit.

## 9. Hooks and observers

| Hook | When |
|---|---|
| `before_find` | Before rows are read: add conditions and ordering |
| `before_marshal`, `after_marshal` | Around the conversion of request data |
| `validate` | Second-stage validation of every save (part of the rules stage) |
| `warnings` | Warnings for saves from request data |
| `before_rules`, `after_rules` | Around the rules stage (`validate`, reference and unique checks); `after_rules` may change the errors |
| `before_save`, `after_save` | Around the write, inside the transaction |
| `after_save_commit`, `after_delete_commit` | After the outermost transaction commits |
| `before_delete`, `after_delete` | Around a delete or purge |

**Hooks and association operations.** Saving a row runs only its own hooks. An association
operation runs the hooks and observers of each child or join row it writes, not the parent's
`before_save` and `after_save`. When only children or links changed, `finish` advances the
parent's `modified` like `touch`, without the parent's save hooks and observers. `edit.update`
and the belongsTo operations write the parent itself and run its hooks. `begin_delete` runs the
parent's `before_delete` at the start and its `after_delete` at `finish`.

An update without a column to write (only the primary key) is not written, even if
`before_rules` sets a value.

Observers run for every entity's saves and deletes, inside the transaction:

```rust
struct AuditLog;

#[async_trait]
impl ChangeObserver for AuditLog {
    fn name(&self) -> &'static str {
        "audit"
    }

    async fn on_change(&self, _ctx: &Context, change: &Change<'_>) -> Result<(), RepoError> {
        tracing::info!(table = change.table, id = %change.id, kind = change.kind.as_str());
        Ok(())
    }
}
```

`change.before` and `change.after` hold the row as JSON. Write with SeaORM directly inside an
observer; writing through a Repo would call the observers again.

Hooks and observers run in the transaction of the save. On PostgreSQL, a failed statement makes
that whole transaction unusable, so a hook that ignores the error still makes the save fail. To go
on after an error, run the statement in a savepoint:

```rust
let savepoint = ctx.begin().await?;
let written = log.insert(&savepoint.conn()).await;
if let Err(error) = savepoint.finish(written).await {
    tracing::warn!(%error, "audit log not written");
}
```

## 10. Messages

Validation errors carry a `code`, `params` and a `message`. Default messages are English; pass a
table to change them:

```rust
registry.set_messages(&[("required", "必須です"), ("max_length", "{max} 文字以内")]);
```

`cakedome::messages::DEFAULTS` lists every key and its template. Keys you leave out keep the
default.

## 11. Values on the Context

Give Policies and hooks values that are not about who is asking:

```rust
struct RequestInfo {
    locale: String,
}

let ctx = Context::new(identity, db, AuthzMark::default(), registry)
    .with_extension(RequestInfo { locale: "ja".into() });
let locale = ctx.extension::<RequestInfo>().map(|r| r.locale.as_str());
```

Values are inherited by transactions and after-commit hooks. Set them when you create the
Context.

## 12. Building layers

`cakedome::layer` has the building blocks for a generic layer over all registered entities, such
as a JSON API that finds Repos by name: `JsonFor`, contain trees, `load_related`, `read_in` and
the value conversions. They may change during 0.x. Business code does not need them.

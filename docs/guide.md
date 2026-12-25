# cakedome guide

[日本語](guide.ja.md)

This guide walks through using cakedome in an application. The examples use five tables:

| Table | Columns | Kind |
|---|---|---|
| `customers` | `id`, `name`, `email`, `is_active`, `created`, `modified` | soft delete |
| `orders` | `id`, `customer_id`, `title`, `is_active`, `created`, `modified` | soft delete |
| `order_items` | `id`, `order_id`, `name`, `seq`, `is_active`, `created`, `modified` | soft delete, ordered |
| `master_tags` | `id`, `code`, `name`, `is_active` | master (`is_active` is an ordinary column) |
| `setting_order_tags` | `id`, `order_id`, `tag_id`, `seq` | join table of orders and tags |

Each entity is an ordinary SeaORM entity (`DeriveEntityModel`, with an empty `Relation`).
Associations are declared on the Domes instead.

1. [Setup](#1-setup)
2. [Table settings](#2-table-settings)
3. [Domes](#3-domes)
4. [Permissions](#4-permissions)
5. [Registry and Context](#5-registry-and-context)
6. [Reading](#6-reading)
7. [Writing](#7-writing)
8. [Saving request data](#8-saving-request-data)
9. [Hooks and observers](#9-hooks-and-observers)
10. [Messages](#10-messages)
11. [Values on the Context](#11-values-on-the-context)
12. [Schema](#12-schema)

## 1. Setup

The examples use the 0.4 API.

```toml
[dependencies]
cakedome = "0.4"
sea-orm = { version = "2.0", features = ["macros", "sqlx-mysql", "runtime-tokio-rustls"] }
```

Enable the database driver and async runtime your application uses on SeaORM. Most items come in
with:

```rust
use cakedome::prelude::*;
use sea_orm::entity::prelude::*;
```

On MySQL, use the isolation level READ COMMITTED, the default of PostgreSQL. With MySQL's own
default, a transaction that has already read something sees the children and join rows as they were
at that first read, so a `sync` can work from an old list even after you locked the parent. Set it
on the server (`transaction_isolation`) or on the pool:

```rust
use sea_orm::{ConnectOptions, Database, sqlx::Executor as _};

let mut options = ConnectOptions::new(url);
options.map_sqlx_mysql_pool_opts(|pool| {
    pool.after_connect(|conn, _| {
        Box::pin(async move {
            conn.execute("SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED")
                .await?;
            Ok(())
        })
    })
});
let db = Database::connect(options).await?;
```

String keys (a `String` primary key, and the string columns associations join on) match exactly:
`JP`, `jp` and `JP ` are three keys. Give their columns a definition that compares and stores
strings the same way. cakedome does not check it. `patch` checks the length of every string; for a
key set in Rust, a database may cut spaces that do not fit without an error.

| Database | Column of a string key |
|---|---|
| MySQL | `VARCHAR` with the collation `utf8mb4_0900_bin` |
| PostgreSQL | `varchar` or `text` with a deterministic collation (the default is one), in a UTF-8 database. The two columns an association joins have the same collation, or one of them the default |
| SQLite | TEXT affinity, such as `VARCHAR` or `TEXT`, with the built-in `BINARY` collation (the default), also in primary keys and unique indexes |

On MySQL and PostgreSQL, make the column at least as long as in the entity. If the database takes
`abc` and `ABC` for the same key, `contain` and `load` leave out the orders with `abc` of the
customer `ABC`, although `has` and `with_count` count them, and a `sync` removes a pair that differs
only in case and adds it again.

The Rust type of a datetime column in the entity depends on whether the column holds UTC times:

| Column | Type in the entity | JSON |
|---|---|---|
| PostgreSQL `TIMESTAMPTZ`; MySQL `TIMESTAMP(6)`, or `DATETIME(6)` with UTC times | `DateTimeUtc` | `2026-10-17T01:02:03.123456Z` |
| PostgreSQL `TIMESTAMP`; MySQL `DATETIME(6)` | `DateTime` | `2026-10-17T01:02:03.123456` |

A `DateTime` has no offset, and cakedome does not know which time zone it is in: the JSON has none
either, and `patch` refuses a value with one. sea-orm-cli writes `DateTimeWithTimeZone` for a
`TIMESTAMPTZ`; change it to `DateTimeUtc`, as registration panics otherwise. Registration does not look
at the database: a `DateTimeUtc` for a PostgreSQL `TIMESTAMP` registers, and then every read and save of
the table is a `Db` error.

## 2. Table settings

cakedome guesses nothing from table or column names. Each Dome names its managed columns in
`Dome::initialize`, or on the `DomeConfig` that `Registry::add` returns. A table without settings
has no managed column, and `delete` removes its rows.

| Setting | Meaning |
|---|---|
| `soft_deleted_when_false(column)` | `delete` sets the Boolean flag to false, and reads see only rows where it is true. For a flag that is true on the rows in use, such as `is_active` |
| `soft_deleted_when_true(column)` | `delete` sets the Boolean flag to true, and reads see only rows where it is false. For a flag that is true on the deleted rows, such as `is_deleted` |
| `hard_delete()` | `delete` removes the row (the default) |
| `created_column(column)`, `modified_column(column)` | Datetime columns cakedome sets to the current time in UTC on add and update, unless your code gives a value |
| `order_column(column)` | A column of any sortable type (a number, a name, a date) that orders children and join rows when they are read, then the primary key; the application writes it |

Make the flag of a soft delete `NOT NULL`: a row with NULL is neither in use nor deleted, so no read
returns it except `with_deleted`.

The last of `soft_deleted_when_false`, `soft_deleted_when_true` and `hard_delete` wins, and so does the
last setting of each managed column; a flag set before `hard_delete` is no longer managed. Registration panics if
a column does not fit its role: the flag must be Boolean and the time columns a datetime. The type of
the order column is not checked.

If a table keeps its times in a local time zone, do not name them here, because cakedome would write
UTC times into them. Set them in `before_save`.

Share your conventions with a function that each Dome calls first, so that the Dome's own
settings come after it:

```rust
fn tracked<E: EntityTrait>(
    e: DomeConfig<'_, E>,
    flag: E::Column,
    created: E::Column,
    modified: E::Column,
) -> DomeConfig<'_, E> {
    e.soft_deleted_when_false(flag)
        .created_column(created)
        .modified_column(modified)
}
```

The order column can have any name (`seq` is only this example's convention). A join table without
one keeps no order, and its links are read in key order.

**A flag that means "in use"**, such as `master_tags.is_active`, is an ordinary column. cakedome reads
the inactive rows, lets a save refer to them and deletes them like any other. Decide in the Dome what
the flag means:

| To | Do this |
|---|---|
| Refuse a new reference to an inactive row | Check it in `validate` of the row that refers to it, or of the join row, as `OrderTagsDome` does ([section 3](#3-domes)) |
| Never delete the rows | Return `Ok(false)` from `can` for `Action::Delete` |
| Make new rows active | `default(column, json!(true))` |

**Unique indexes.** cakedome does not create them, and only the database can keep a value single
when two transactions write at the same time. Add one for

- the foreign key of a hasOne,
- the two keys of a many-to-many's join table together,
- each group of `unique`.

cakedome checks these before it writes, to return an error the user can read. The `unique` error has
the name of the first column of the group, even if the user cannot see that column. When two
transactions pass the check together, the index refuses the later row and the save returns
`RepoError::Duplicate`; without the index both rows stay. With a soft delete, the check does not count
the deleted rows (the group does not need the flag), so leave them out of the index too: `CREATE UNIQUE INDEX … ON billings (customer_id) WHERE is_active` on PostgreSQL
and SQLite, `… ON billings ((CASE WHEN is_active THEN customer_id END))` on MySQL (`NOT is_deleted` for a flag that is true on the deleted rows). To keep the value of a deleted
row from being used again, index every row; the save is then refused with `Duplicate`.

**Foreign key constraints.** cakedome does not create them either, and it does not look for children
when a parent is deleted ([section 7](#7-writing)). Add a constraint to every foreign key whose parent
must not be removed while it is in use. Leave out `ON DELETE`: with the default `NO ACTION` the
refused delete is `RepoError::Restricted`. With `ON DELETE RESTRICT`, PostgreSQL and SQLite refuse the
delete too, but SeaORM does not recognize their error and it stays a `Db` error. SQLite checks
constraints only with `PRAGMA foreign_keys = ON`, which sqlx sets by default.

## 3. Domes

Each entity has a Dome (`impl Dome`): configuration, permissions, validation and hooks. `can`,
which decides who may do what, is always written ([section 4](#4-permissions)); every other method
has a default. The tables that share one rule can share one Dome, such as `AppDome` below. The rows
of the entity are read and written through the `Repo` that `ctx.repo::<D>()` returns
([section 6](#6-reading)).

```rust
/// Who is asking. The application defines it and sets it on the `Context`.
pub struct AppUser {
    pub id: i64,
    pub admin: bool,
}

fn is_admin(ctx: &Context) -> bool {
    ctx.extension::<AppUser>().is_some_and(|user| user.admin)
}

/// The Dome of a table without rules of its own: users read it and admins write it.
pub struct AppDome<E>(PhantomData<fn() -> E>);

impl<E> AppDome<E> {
    pub(crate) const fn new() -> Self {
        Self(PhantomData)
    }
}

#[async_trait]
impl<E: DomeEntity> Dome for AppDome<E> {
    type Entity = E;

    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        let Some(user) = ctx.extension::<AppUser>() else {
            return Ok(false); // not logged in
        };
        Ok(user.admin || action == Action::View)
    }
}

type CustomersDome = AppDome<customers::Entity>;
type OrderItemsDome = AppDome<order_items::Entity>;
type TagsDome = AppDome<master_tags::Entity>;

pub struct OrdersDome;

impl OrdersDome {
    pub const CUSTOMER: BelongsToOf<Self, CustomersDome> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
    pub const ITEMS: HasManyOf<Self, OrderItemsDome> =
        HasManyOf::new("items", order_items::Column::OrderId);
    pub const TAGS: ManyToManyOf<Self, OrderTagsDome, TagsDome> = ManyToManyOf::new(
        "tags",
        setting_order_tags::Column::OrderId,
        setting_order_tags::Column::TagId,
    );
}

#[async_trait]
impl Dome for OrdersDome {
    type Entity = orders::Entity;

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        use orders::Column::{Created, IsActive, Modified};
        tracked(e, IsActive, Created, Modified)
            .association(Self::CUSTOMER)
            .association(Self::ITEMS)
            .association(Self::TAGS)
    }

    fn default_contain(&self, _ctx: &Context) -> Vec<&'static str> {
        vec!["customer", "items"]
    }

    async fn validate(
        &self,
        input: &ValidationInput<'_, orders::Entity>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        if input.after.title.try_as_ref().is_some_and(|t| t.trim().is_empty()) {
            errors.add("title", "required", "Enter a title");
        }
        Ok(())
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

pub struct OrderTagsDome;

#[async_trait]
impl Dome for OrderTagsDome {
    type Entity = setting_order_tags::Entity;

    async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(ctx.extension::<AppUser>().is_some())
    }

    // `attach` and `sync` set only the two foreign keys; a new pair goes last.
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

    async fn validate(
        &self,
        input: &ValidationInput<'_, setting_order_tags::Entity>,
        errors: &mut FieldErrors,
    ) -> Result<(), RepoError> {
        if let Set(tag_id) = input.after.tag_id
            && is_inactive_tag(input.ctx, tag_id).await?
        {
            errors.add("tag_id", "inactive", "This tag is no longer in use");
        }
        Ok(())
    }
}

async fn is_inactive_tag(ctx: &Context, id: i64) -> Result<bool, RepoError> {
    let inactive = ctx
        .repo::<TagsDome>()
        .find()
        .filter(master_tags::Column::Id.eq(id))
        .filter(master_tags::Column::IsActive.eq(false))
        .count()
        .await?;
    Ok(inactive > 0)
}
```

Associations are constants on the Dome, so foreign keys are typed columns:

| Declaration | The foreign key is on | Options |
|---|---|---|
| `BelongsToOf<S, T>` | `S` (this entity) | `binding_key`, `finder` |
| `HasManyOf<S, T>` | `T` (the children) | `filter`, `sort`, `binding_key`, `finder` |
| `HasOneOf<S, T>` | `T` (the child) | `filter`, `binding_key`, `finder` |
| `ManyToManyOf<S, J, T>` | `J` (the join table) | `filter`, `sort`, `binding_key`, `target_binding_key`, `finder` |

A declaration says how the tables are joined and how the rows are read; it holds no save or delete
setting. Saving a row never writes its associations: the application calls each association
operation explicitly ([section 7](#7-writing)).

`filter` and `finder` narrow the rows read and make a hasMany, hasOne or many-to-many declaration
read-only: an operation through it returns a `Usage` error before writing. To write, use a
declaration without them, such as `items` next to a filtered `bulk_items`. `sort` does not
restrict writes and never writes the order column.

A belongsTo `finder` applies when the target is read and to `belongs_to(A, id).select(target)`.
The reference check of a save applies none: it only requires a target the user can select
through the target's Dome, once per foreign key column. A rule every save must follow goes in
`validate`, which can read the database. Associations join on each entity's primary key, whatever its
column name; it must be a single column.

**One foreign key, one target.** The declarations that can write a foreign key must refer to the same
column of the same table, or `Registry::verify` panics: every belongsTo, and the hasMany, hasOne and
many-to-many without a `filter` or `finder`. Several belongsTo of one Dome on one foreign key must also
have the same target Dome, because the reference check goes through its permissions. Any number of them
may read the same target with different conditions, such as `customer` and a `corporate_customer` with a
`finder`. Declarations with a `filter` or `finder` only read, so they may share a foreign key with
others, such as the comments of articles and of photos told apart by `comments.kind`.

Other settings in `initialize`:

| Method | Purpose |
|---|---|
| `default(column, json)` | A fixed default for a column an add leaves out, through `patch` or from code, if the caller can write it. A column the caller cannot write stays unset: fill it in `before_save` or with a database default. `Registry::verify` panics on a default for the primary key, a creation or update time or the soft-delete flag, which would never be used |
| `hidden(column)` | Not in the JSON of a row or the schema, and refused by `patch`, for every user, such as a password hash. Your code still reads and writes it |
| `unique([columns])` | Unique checks |
| `virtual_field(field, \|f\| f.value(..))` | A value computed per row for the JSON output (below) |

```rust
struct NotesDome;

#[async_trait]
impl Dome for NotesDome {
    type Entity = customer_notes::Entity;

    fn initialize(
        e: DomeConfig<'_, customer_notes::Entity>,
    ) -> DomeConfig<'_, customer_notes::Entity> {
        e.created_column(customer_notes::Column::Created)
            .modified_column(customer_notes::Column::Modified)
            .default(customer_notes::Column::Body, json!("(empty)"))
    }

    async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(ctx.extension::<AppUser>().is_some())
    }
}
```

### Virtual fields

A virtual field is a value the Dome computes for each row it turns into JSON, such as a full name
from two columns. Its Rust type decides its JSON shape and its `column_type` in the schema:
`String`, `i32`, `i64`, `bool`, `NaiveDate`, `DateTime<Utc>`, `NaiveDateTime`, `Decimal` or an
`Option` of one of them. A `Decimal` needs `f.decimal(precision, scale)`.

```rust
impl UsersDome {
    const FULL_NAME: VirtualField<users::Entity, String> = VirtualField::new("full_name");
}

fn full_name<'a>(_ctx: &'a Context, row: &'a users::Model) -> VirtualFuture<'a, String> {
    Box::pin(async move { Ok(format!("{} {}", row.last_name, row.first_name)) })
}

// in initialize
e.virtual_field(Self::FULL_NAME, |f| f.value(full_name))
```

- `to_json` outputs the readable virtual fields after the columns, also on contained rows and in
  `_joinData`. Each one is computed once per row, one after another. An error of the value function
  is returned, not replaced by `null`.
- `ColumnAccess::hide(Self::FULL_NAME)` hides it like a column, and it is not computed. Hiding the
  columns a value is computed from does not hide the value: hide both.
- To show a value in some rows only, such as a salary to its owner, `hide` the column and return it from
  a virtual field with an `Option`. The other rows have `null`.

  ```rust
  const OWN_SALARY: VirtualField<users::Entity, Option<i64>> = VirtualField::new("own_salary");

  fn own_salary<'a>(ctx: &'a Context, row: &'a users::Model) -> VirtualFuture<'a, Option<i64>> {
      let own = ctx.extension::<AppUser>().is_some_and(|user| user.id == row.id);
      Box::pin(async move { Ok(if own { row.salary } else { None }) })
  }
  ```

- The schema lists it with `is_virtual` set, without computing it, and `patch` refuses it
  (`read_only`, or `unknown` when hidden). It is never written, and conditions and ordering take
  only columns.
- The value function is async and gets the `Context`, so it may read the DB. A row-by-row query is
  not batched: for a list, read what the rows need once, put it on the `Context` with
  `with_extension`, and read it in the function.

## 4. Permissions

Three methods of `Dome` decide what the caller may do. Each takes `&Context` and is async, so it
may read the DB. cakedome has no user, role or permission of its own: put your user type on the
`Context` with `with_extension` and read it with `ctx.extension::<AppUser>()`, in these methods and
in every hook.

| Method | Default | Decides |
|---|---|---|
| `can(ctx, action)` | none: a Dome without it does not compile | whether the action is allowed at all |
| `row_access(ctx, action)` | all rows | which existing rows can be seen, edited or deleted (a SQL condition) |
| `column_access(ctx)` | all columns | the columns that can be read and written, the same for every row |

These methods go in the same `impl Dome for OrdersDome` as section 3:

```rust
    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        let logged_in = ctx.extension::<AppUser>().is_some();
        Ok(logged_in && (action != Action::Delete || is_admin(ctx)))
    }

    async fn row_access(&self, ctx: &Context, action: Action) -> Result<Condition, RepoError> {
        if action == Action::View || is_admin(ctx) {
            return Ok(Condition::all());
        }
        Ok(Condition::all().add(orders::Column::Title.not_like("locked%")))
    }

    async fn column_access(
        &self,
        ctx: &Context,
    ) -> Result<ColumnAccess<orders::Entity>, RepoError> {
        let access = ColumnAccess::all();
        Ok(if is_admin(ctx) {
            access
        } else {
            access.read_only(orders::Column::Title)
        })
    }

    async fn before_delete(&self, _ctx: &Context, model: &orders::Model) -> Result<(), RepoError> {
        if model.customer_id == 0 {
            return Err(RepoError::Forbidden);
        }
        Ok(())
    }
```

- **Refusing a caller who is not logged in is up to `can`.** cakedome does not look for a user, so a
  `can` that answers `Ok(true)` opens the table to everyone.
- Refuse with `Ok(false)`, not with an `Err`. `can` is also asked whether an association may be
  read, and there `Ok(false)` leaves the association out while an `Err` fails the whole read.
- A denied `can` returns `Forbidden`, before any query; rows outside `row_access` are `NotFound`. To
  answer an HTTP request with 401 instead of 403, look at your own user.
- Lists, counts, gets, associations and aggregates share the View condition, so a row cannot be
  seen one way and hidden another. `Add` has no existing row, so `row_access` is not used for it.
- A decision on one row goes in `before_save` or `before_delete`: return `Err(RepoError::Forbidden)`
  ([section 9](#9-hooks-and-observers)).
- A column hidden with `hide` or `hidden` is left out of the JSON, but it is still in the Model that
  `get` and `find` return, so that your code can use it. Answer a request with `to_json`, not with the
  Model.
- Associations follow the target's Dome: an association is usable when the target (and the join
  table) may be viewed and, for belongsTo, the foreign key column is readable.
- The answers of `can`, `row_access` and `column_access` are reused within one `Context` and the
  transactions begun from it. An answer found inside a transaction or savepoint is dropped when that
  is rolled back. `with_extension` starts over. Hooks run for every row.
- `ctx.repo::<D>().can(action)` and `.column_access()` read the answers without acting, for
  example to show or hide buttons. `can(Edit)` does not say whether one particular row may be
  edited.

Nothing skips these methods. If seeds, batches or lookups before login may do more, let your user
type say so, such as a `batch` flag that `can` allows, and set it only from trusted code, never from a
value a user sent. The other methods, hooks and checks still apply to it.

### Where `row_access` applies

`row_access` is asked right after `can`, before the row is read. Its condition goes into the `WHERE` of
that `SELECT`, so a row outside it looks like a row that does not exist:

| Operation | Condition used | A row outside it |
|---|---|---|
| `find`, `count`, `get` | `View` | is left out; `get` is `NotFound` |
| `update`, `update_if`, `touch`, `select`, `clear` | `Edit` | `NotFound` |
| `delete`, `purge`, `restore` | `Delete` | `NotFound` |
| `insert` | none, as there is no row yet | |
| The rows of an association that is read | `View` of their Dome | is left out |
| The target of a foreign key that a save writes | `View` of its Dome | `invalid_ref` |

- **The conditions of the actions are separate.** If you narrow only `View`, a row that is missing from the
  list can still be updated and deleted by its primary key. To give them the same range, return the same
  condition whatever the `action` is:

  ```rust
  // for a table with an `owner_id`
  async fn row_access(&self, ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
      let Some(user) = ctx.extension::<AppUser>() else {
          return Err(RepoError::Forbidden); // not reached: `can` refuses them first
      };
      Ok(Condition::all().add(Column::OwnerId.eq(user.id)))
  }
  ```

- **Only the row before the change is checked.** A user who may edit their own orders can also hand one to
  somebody else, after which it is out of their reach. To prevent that, refuse it in `before_save`, or make
  the column `read_only`.
- The `UPDATE` itself does not have the condition of `row_access`. If another connection moves the row out
  of the range after it was read, the update still goes through. Where that matters, lock the row first
  ([section 7](#7-writing)).

### Where to write a condition

Four places narrow the rows. Choose by whom and what the condition is for:

| The condition | Write it in | It applies to |
|---|---|---|
| differs by user: a permission | `row_access` | every read and write of the table |
| is the same for everyone, everywhere | `before_find` | every read of the table, and the read before an update or a delete |
| is for one way of reading an association | `filter` of the association, or `finder` if it depends on the user or the database | that association only |
| is for one screen | `find().filter(..)` where you call it | that query only |

```rust
use cakedome::association::{FinderFuture, LoadQuery};
use cakedome::repo::{FindOptions, FindQuery};

// For everyone: orders of the old system are never used, and new orders come first.
async fn before_find(
    &self,
    _ctx: &Context,
    query: &mut FindQuery<orders::Entity>,
    _options: &FindOptions,
    _primary: bool,
) -> Result<(), RepoError> {
    query.filter(orders::Column::Title.not_like("legacy%"));
    query.order_by_desc(orders::Column::Created);
    Ok(())
}

// For one association: the first three items, and the items this user is shown.
pub const FIRST_ITEMS: HasManyOf<Self, OrderItemsDome> =
    HasManyOf::new("first_items", order_items::Column::OrderId).filter(first_items);
pub const SHOWN_ITEMS: HasManyOf<Self, OrderItemsDome> =
    HasManyOf::new("shown_items", order_items::Column::OrderId).finder(shown_items);

fn first_items() -> Condition {
    Condition::all().add(order_items::Column::Seq.lte(3))
}

fn shown_items(
    ctx: &Context,
    query: LoadQuery<OrderItemsDome>,
) -> FinderFuture<'_, OrderItemsDome> {
    Box::pin(async move {
        Ok(if is_admin(ctx) {
            query
        } else {
            query.filter(order_items::Column::Name.not_like("internal%"))
        })
    })
}

// For one screen: the orders that are still open.
let open = orders
    .find()
    .filter(orders::Column::Title.not_like("closed%"))
    .all()
    .await?;
```

- Do not write the condition of one screen in `before_find`: the rows it leaves out can no longer be
  updated or deleted either (`NotFound`).
- An order given in `before_find` comes after the one the caller gives.

## 5. Registry and Context

Build the registry once at startup:

```rust
let mut registry = Registry::new();
tracked(
    registry.add(CustomersDome::new()),
    customers::Column::IsActive,
    customers::Column::Created,
    customers::Column::Modified,
);
tracked(
    registry.add(OrderItemsDome::new()),
    order_items::Column::IsActive,
    order_items::Column::Created,
    order_items::Column::Modified,
)
.order_column(order_items::Column::Seq);
registry
    .add(OrderTagsDome)
    .order_column(setting_order_tags::Column::Seq);
registry
    .add(TagsDome::new())
    .default(master_tags::Column::IsActive, json!(true));
registry.add(OrdersDome);
registry.add(NotesDome);
registry.observe(AuditLog);
registry.set_messages(&[("required", "必須です"), ("max_length", "{max} 文字以内")]);
registry.verify();
let registry = Arc::new(registry);
```

`verify()` panics on mistakes such as an association whose target is not registered or a foreign
key whose type does not match.

Create a `Context` per request, with the user who is asking:

```rust
let ctx = Context::new(db.clone(), registry.clone())
    .with_extension(AppUser { id: 1, admin: true });
```

Look up associations by registered Dome name with `registry.associations("orders")`, or
one by name with `registry.association("orders", "items")`. `registry.metas_in_order()` lists every
Dome. These are registration details. Check permissions before exposing them.

## 6. Reading

```rust
let orders = ctx.repo::<OrdersDome>();
let one = orders.get(order.id).await?;
let recent = orders
    .find()
    .filter(orders::Column::Title.contains("Sec"))
    .order_by_desc(orders::Column::Created)
    .limit(20)
    .all()
    .await?;
let latest = orders
    .find()
    .order_by_desc(orders::Column::Created)
    .first()
    .await?; // Option<orders::Model>
let n = orders.find().count().await?;
```

Compare a column with a value of its own type. On PostgreSQL write `Id.eq(3_i64)` for an `i64`
column, not `Id.eq(3)`: the latter is an `i32`, for which the connection prepares the statement, and a
later read with the same SQL and an `i64` can fail with `incorrect binary data format`.

Load associations with `contain` (one `IN` query per association, or one per 30,000 rows) and
read them with `related`:

```rust
let rows = orders
    .find()
    .contain(OrdersDome::CUSTOMER)
    .contain(OrdersDome::ITEMS)
    .all()
    .await?;
for row in &rows {
    let customer = row.related(OrdersDome::CUSTOMER).expect("contained"); // Option<&Loaded<..>>
    let items = row.related(OrdersDome::ITEMS).expect("contained"); // &[Loaded<..>]
}
let json = orders.to_json(&rows).await?;
let items = orders.load(&recent, OrdersDome::ITEMS).await?; // order id -> Vec<order_items::Model>
```

- Soft-deleted rows are not read, unless you ask for them (below). Targets of associations go through
  their own Dome's permissions.
- `to_json` returns only the columns `column_access` lets this user read. A contained row has the same
  columns as when it is read by itself, such as the `order_id` of an item. Hide the ones you do not
  want with `column_access` or `hidden`, or remove them in the application.
- `filter`, `order_by_desc`, `limit` and the like may come before or after `contain`. They are about the
  rows of this table. `count` ignores `limit` and `offset`.
- `first` reads one row, also after `contain`. Give it an order: without one, any of the rows can come
  back.
- `get_detail(id)` reads one row with the associations `Dome::default_contain` returns.
  `find().contain_default()` uses the same paths; `get` and `find().all()` read none.

To order a list by a column of a belongsTo or hasOne target, such as the orders by the name of their
customer:

```rust
let by_customer = orders
    .find()
    .order_by_related(OrdersDome::CUSTOMER, customers::Column::Name, sea_orm::Order::Asc)
    .order_by_desc(orders::Column::Id)
    .limit(20)
    .all()
    .await?;
```

It drops no row. One without a target, or whose target the user cannot read, is ordered as NULL: last on
PostgreSQL and first on MySQL and SQLite when ascending, like any column that allows NULL. A user who
cannot use the association gets `Forbidden`. A hasMany or many-to-many does not compile, as a row has no
single target to order by.

The database looks up the target of every row that matches, also with a `limit`, so this takes longer than
an order by a column of the table itself. Narrow a long list with `filter`, and have an index on the column
of the target that the association joins by: the foreign key of a hasOne, or the `binding_key` column of a
belongsTo. The primary key already has one.

To show the deleted rows, such as in a trash page:

```rust
let trash = orders.find().only_deleted().all().await?; // only the deleted ones
let all = orders.find().with_deleted().all().await?; // the deleted ones too
```

Both keep `can(View)`, `row_access(View)` and `before_find`, and only affect the rows of this table: the
rows you `contain`, count or filter by still leave out their own deleted ones. The JSON of a row does not
have the soft-delete flag; read it from the Model to mark the deleted rows. On a table without soft
delete both are an error when the query runs. To put a row back, see `restore` in
[section 7](#7-writing).

`contain` and `contain_default` differ for a user who cannot use the association
([section 4](#4-permissions)). Choose by whether that user may still see the page:

| Page | A user who may not view customers | Use |
|---|---|---|
| Printing an invoice, which needs the customer | gets `Forbidden` before any order is read | `contain` |
| A list of orders the warehouse also sees | gets the orders without the customer | `contain_default`, or `get_detail` for one row |

An administrator gets the same result from both, so test with a user who has fewer permissions. For
an association that was left out, `related` is `Err(NotLoaded)`: handle it instead of calling
`expect`. `to_json` has no key for it. A target outside `row_access` is not an error with either:
it is only missing from the result (`None` for belongsTo).

`default_contain` gets the `Context`, so a screen can choose its own associations. A path may be
as deep as the application needs; cakedome checks each level against the registered associations
when the path is used (`Usage` for an empty or unknown name) and leaves out the levels from the
first one the user cannot use.

```rust
impl OrdersDome {
    fn customer_for(ctx: &Context) -> BelongsToOf<Self, CustomersDome> {
        if ctx.extension::<CorporateScreen>().is_some() {
            Self::CORPORATE_CUSTOMER
        } else {
            Self::CUSTOMER
        }
    }
}

// in `impl Dome for OrdersDome`
fn default_contain(&self, ctx: &Context) -> Vec<&'static str> {
    vec![Self::customer_for(ctx).name(), "items.product"]
}
```

## 7. Writing

```rust
let order = orders
    .insert(orders::ActiveModel {
        customer_id: Set(customer.id),
        title: Set("First".into()),
        ..Default::default()
    })
    .await?;
```

`insert(am)` adds a row, also one whose primary key you set. If the key is a string already in use, it is
a `unique` error. `update(id, changes)` changes an existing row. Leave the primary key in `changes` unset
or supply the same key: a different one is `ManagedColumn`. A missing or out-of-scope row is `NotFound`.
Neither turns into the other, so an add never overwrites a row.

Both check the permissions, run `before_save`, then `validate`, unique and reference checks on the values
they will write, and `after_save`, and set `created`, `modified` and the soft-delete flag. A `created` or
`modified` that you give is saved instead of the current time, as when you import old rows, cut to
microseconds; the flag is `ManagedColumn`. Errors are `RepoError`: `Validation(errors)`, `Forbidden`,
`NotFound`, `Duplicate` and so on ([Errors](#errors)).

**An update writes only the values that differ from the current row**, whether it is `update`,
`update_if` or an association operation. It checks every column you set against the column access, also
one equal to the current row, and then leaves out the equal ones. If none differ, nothing more runs:
no `before_save`, validation, UPDATE, `after_save` or observer, and `modified` stays. To move only the
update time, call `touch(id)`.

Associations: `insert` and `update` write only the row itself. Children, join rows and a belongsTo foreign key
are written by operations the application calls. Each operation runs in its own transaction; to
run several as one, call them on the Repo of a transaction:

```rust
let item = order_items::ActiveModel {
    name: Set("Pen".into()),
    seq: Set(1),
    ..Default::default()
};
let tx = ctx.begin().await?;
let in_tx = tx.repo::<OrdersDome>();
in_tx.has_many(OrdersDome::ITEMS, order.id).insert(item).await?;
in_tx
    .belongs_to_many(OrdersDome::TAGS, order.id)
    .sync(vec![tag.id])
    .await?;
tx.commit().await?;

let tags = orders.belongs_to_many(OrdersDome::TAGS, order.id);
tags.detach(vec![tag.id]).await?;
tags.attach(vec![tag.id]).await?;
```

If a `?` returns early, the transaction is dropped and every operation in it is rolled back. After
an error the transaction cannot be committed; to go on, run the operation in a savepoint (see
below).

| Kind | Handle | Operations |
|---|---|---|
| belongsTo | `belongs_to(A, id)` | `select(target)`, `clear()` |
| hasOne | `has_one(A, id)` | `insert(am)`, `update(changes)`, `delete()`, `nullify()` |
| hasMany | `has_many(A, id)` | `insert(am)`, `update(id, changes)`, `delete(id)`, `delete_all()`, `nullify(id)` |
| many-to-many | `belongs_to_many(A, id)` | `attach(ids)`, `detach(ids)`, `detach_all()`, `sync(ids)`, `update_join(target, changes)` |

- Rows an operation does not name are kept. A child is deleted only by `delete` or `delete_all`.
  `sync` deletes join rows only; the tags themselves are kept.
- An operation on children or join rows needs only the parent's View: `can(View)` and the parent
  within `row_access(View)`, otherwise `Forbidden` or `NotFound`. The parent is only read, neither
  written nor locked: its Edit, its save hooks and its `modified` are not involved. To change the
  parent as well, call `update`, `update_if` or `touch` on it in the same transaction.
- A rule such as "no items on a confirmed order" belongs to the application: check the order in
  the item Dome's `before_save`, or in your service, since the order's hooks do not run.
- cakedome sets the child's foreign key and the join row's two keys from the parent; setting them
  yourself is `ManagedColumn`. A child of another parent is `NotFound`, and a target that cannot be
  selected is `invalid_ref`. A `before_save` of the child or join Dome may still change those keys;
  the row is then validated and saved with its values.
- To keep rows from being moved to another parent, make the foreign key `read_only` in the
  `column_access` of the child or join Dome. `insert`, `attach` and `sync` still set it, while
  `nullify` is `Forbidden`, like `select` and `clear` of a belongsTo.
- Each child and join row is written through its own Repo, with the permissions, column access,
  validation, hooks and observers of its Dome.
- belongsTo `select` and `clear` update the row holding the foreign key, with its Edit permission
  and column access, like `update`. The target row is not changed.
- `nullify` keeps the child and sets its foreign key to NULL. If the column is not nullable, it is
  a `required` error; the child is not deleted instead.
- `delete_all`, `detach_all` and `sync` need every row of the parent to be visible to the user
  (`Forbidden` otherwise, before anything is changed). `detach_all` also detaches join rows whose
  target is soft-deleted or missing. They act on the rows of the start: a row a hook of an earlier
  row moved away is a `Usage` error and one it deleted is `NotFound`, while rows a hook adds are kept.
- An id passed twice to `attach`, `detach` or `sync` counts once.
- `attach` and `sync` check together, before they write any join row, that the targets can be selected. A
  target that a hook of a join row soft-deletes on the way is still linked.
- Errors of a single row (`insert`, `update`, `update_join`) are a `Validation` keyed by column
  name. `attach` and `sync` return the errors of their inputs as `RepoError::IndexedValidation`, with
  the position in the ids passed (the first one of a repeated id) and, for a join row, the column; a
  form builds names such as `tags.1._joinData.note` from them. An error of the whole association stays
  a `Validation` keyed by the association name.
- To change the order of children, update their order column yourself; the declared
  `order_column` is still used as the default order when reading.

Transactions and conditional saves:

```rust
let tx = ctx.begin().await?;
let current = tx.repo::<OrdersDome>().get(order.id).await?;
let changes = orders::ActiveModel {
    title: Set("Second".into()),
    ..Default::default()
};
tx.repo::<OrdersDome>()
    .update_if(order.id, changes, orders::Column::Modified.eq(current.modified))
    .await?; // Conflict if someone saved in between
tx.commit().await?;
```

`update_if(id, changes, condition)` updates a row only while the condition holds on it. After the usual
permission, `row_access` and column checks it checks the condition, before `before_save`, and then
again in the `WHERE` of the UPDATE. A false condition is `Conflict` and nothing changes. The first
check refuses a save that is already out of date before any hook or validation runs. `before_save` has
run only if the condition stops holding between the two checks: another connection wrote the row, or
your own hook did. `update` checks no condition.

What it protects depends on the condition:

- **To not overwrite the save of someone else**, use a value that every save changes: a version column
  (`Column::Version.eq(read)`, with the next version set in `changes`) or the `modified` value read from the
  database. Of two saves that read the same value, one is a `Conflict`. If no column of the row
  changes, `update_if` checks the condition but writes nothing, and does not hold back a save at the same
  time. When only the items change, use the steps below.
- **A business rule** such as `Column::Status.eq("draft")` only keeps the row from changing once the
  rule no longer holds. Two saves that both leave it a draft both succeed, and the later one overwrites.

Join several with `Condition::all()`.

**When only the items change**, lock the order first and compare the `modified` of the locked row. Then
`touch` the order to move `modified`. With only `update_if` and a `touch` after it, two users who read the
same `modified` both succeed, and the later one overwrites:

```rust
let tx = ctx.begin().await?;
let in_tx = tx.repo::<OrdersDome>();
let locked = in_tx
    .find()
    .filter(orders::Column::Id.eq(order_id))
    .lock_exclusive()
    .all()
    .await?;
let current = locked.first().ok_or(RepoError::NotFound)?;
if current.modified != read_at {
    return Err(RepoError::Conflict);
}
in_tx.has_many(OrdersDome::ITEMS, order_id).insert(item).await?;
in_tx.touch(order_id).await?;
tx.commit().await?;
```

With a version column you can call `update_if` instead of the lock, with the next version set in `changes`
every time. The version always changes, so the condition is checked again by the write.

On MySQL, a condition with a subquery on the table being updated is a `Db` error (1093), such as "no
other order of this customer is unpaid": check such a rule in `validate`. SQLx must also report
the rows matched, as it does unless you set `found_rows(false)`.

**cakedome locks no row on its own; lock where you need it.** It reads the row within `row_access`,
runs your hooks and writes the row by its primary key. Another connection can change the row in
between. Where that matters, read the row with `find().lock_exclusive()` (`SELECT … FOR
UPDATE`) first in the transaction. Others then wait with their changes until it ends:

```rust
let tx = ctx.begin().await?;
let in_tx = tx.repo::<OrdersDome>();
let locked = in_tx
    .find()
    .filter(orders::Column::Id.eq(order.id))
    .lock_exclusive()
    .all()
    .await?;
if locked.is_empty() {
    return Err(RepoError::NotFound); // nothing was locked
}
in_tx.update(order.id, changes).await?;
tx.commit().await?;
```

Or lock it in a hook, and the rule holds for every save. The `ctx` of a hook is in the transaction of
the save, so the lock lasts until that ends:

```rust
// In OrdersDome; `before_delete` can do the same with the row it is given.
async fn before_save(
    &self,
    ctx: &Context,
    _am: &mut orders::ActiveModel,
    _mode: WriteMode,
    before: Option<&orders::Model>,
) -> Result<(), RepoError> {
    let Some(before) = before else {
        return Ok(()); // a new order
    };
    let rows = ctx
        .repo::<OrdersDome>()
        .find()
        .filter(orders::Column::Id.eq(before.id))
        .lock_exclusive()
        .all()
        .await?;
    match rows.first() {
        Some(order) if !order.title.starts_with("closed") => Ok(()),
        _ => Err(RepoError::Forbidden),
    }
}
```

- Decide on the row read here. The `before` of the hook was read earlier, without the lock.
- `find` applies `can(View)` and `row_access(View)`. A row the user cannot see is not returned, and
  **not locked**, although `row_access(Edit)` may still let the user update it: always check that the
  row came back. To lock rows the user cannot see, query through `ctx.conn()`.
- PostgreSQL refuses the lock unless the database role has the `UPDATE` privilege on at least one
  column of the table.
- SQLite has no row lock, and `lock_exclusive` locks nothing there. Begin a transaction that reads
  before it writes with `begin_immediate` (below).

Without a lock, while another transaction runs at the same time,

- an update can go through on a row that has just left `row_access`. If the row was deleted, also
  softly, the write is `NotFound`;
- the `before` given to hooks and observers can be out of date, and an update (`update`,
  `select`, the `update` of a child and so on) can leave out a value that the other transaction has
  just changed. An `update_if` on a value that every save changes, such as a version, or a lock taken
  first prevents it. A condition such as "only while it is a draft" does not, if the changed row meets
  it too;
- a child can be added after `before_delete` counted them, and a parent can be soft-deleted while a
  child is added to it. A foreign key constraint stops only physical deletes;
- two `sync` calls on the same parent can mix their results.

To put such transactions in order, lock the parent in each of them, as its first read. On MySQL,

- an operation in a transaction that has already read something sees the rows as they were at that
  first read, unless the transaction is READ COMMITTED ([Setup](#1-setup));
- with a foreign key constraint, two transactions that each add a child and then update the same
  parent end in a deadlock, unless they lock the parent first.

Dropping a `Transaction` without `commit` rolls back. Saves, deletes, `touch` and association
operations join the transaction they are called on; outside one, each runs in its own. A nested
`begin` opens a savepoint.

**A transaction in which something failed can only be rolled back.** Once a statement fails (one
through `ctx.conn()` included), a write returns an `Err` (a validation error or `Conflict`
included), or either is cancelled partway, every later read, write, `begin` and `commit` on that
transaction is an error. Usually `?` is all it takes, since it drops the transaction. After a
deadlock, run the transaction again from its start. A write that is refused for a mistake in the code
before it begins, with `Usage` or with `ManagedColumn` for a column you passed, changes nothing here.

To go on after a failure, run the part that may fail in a savepoint, and end it with `finish` or
`rollback`:

```rust
let tx = ctx.begin().await?;
let mut skipped = Vec::new();
for name in names {
    let customer = customers::ActiveModel {
        name: Set(name),
        ..Default::default()
    };
    let savepoint = tx.begin().await?;
    let added = savepoint.repo::<CustomersDome>().insert(customer).await;
    match savepoint.finish(added).await {
        Ok(_) => {}
        Err(RepoError::Validation(errors)) => skipped.push(errors),
        Err(error) => return Err(error),
    }
}
tx.commit().await?;
```

The outer transaction can go on only if that rollback succeeds. It fails after a deadlock on MySQL,
which ends the whole transaction. A savepoint that is dropped or committed after a failure fails
the outer transaction too.

Operations on one transaction may overlap, as with `tokio::join!`, but run one after the other. If
one fails, those that wait for it fail too, and all are undone together. In a hook, read and save through the `Context` it receives. Before you open a savepoint,
await other work on the transaction, and use the innermost one until you end it: if a savepoint is
dropped while another statement uses the connection, SeaORM panics and can return an open
transaction to the pool.

Do not run `BEGIN`, `COMMIT`, `ROLLBACK` or, on MySQL, DDL through `ctx.conn()`. cakedome cannot
tell that they ended the transaction, and what follows runs outside it.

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

On MySQL, drop a transaction after one of its operations was cancelled partway (its future was
dropped, as `tokio::time::timeout` and `select!` do) instead of awaiting `rollback`. sqlx-mysql
(seen with 0.9.1) can lose track of the connection when a statement is cancelled, and the rollback
may then never return.

On SQLite, a single save or delete takes the write lock before it reads, and waits for another
connection to finish writing (up to the busy timeout, 5 seconds by default). A transaction from
`begin` takes that lock only at its first write. If it has read something by then and another
connection has written since, it fails at once with `database is locked`. Begin a transaction that
reads before it writes with `begin_immediate`:

```rust
let tx = ctx.begin_immediate().await?;
let current = tx.repo::<OrdersDome>().get(order.id).await?;
// decide from `current`, then save through `tx`
tx.commit().await?;
```

On PostgreSQL and MySQL it is the same as `begin`. While a save or such a transaction holds the
lock, write through its own `Context`, also in hooks: a write on another connection waits for it.

Deleting:

| Method | `SoftDelete` | `HardDelete` |
|---|---|---|
| `delete(id)` | sets the flag to false | deletes the row |
| `purge(id)` | deletes the row (also when already soft-deleted) | deletes the row |
| `restore(id)` | sets the flag of a deleted row back to true | is an error |

`delete` and `purge` check `can(Delete)`, `row_access(Delete)` and `before_find`, run `before_delete`,
delete and run `after_delete`. They never change children or join rows, and **they
do not check whether any are left**:

| To | Do this |
|---|---|
| Keep a row that is in use from being removed | Add a foreign key constraint ([section 2](#2-table-settings)). The refused delete is `RepoError::Restricted` |
| Keep a parent with children from being soft-deleted | Count them in `before_delete` and return an error. The row stays, so a constraint does not stop a soft delete |
| Delete the children too | Release them first in the same transaction (below) |

```rust
async fn before_delete(&self, ctx: &Context, order: &orders::Model) -> Result<(), RepoError> {
    let items = order_items::Entity::find()
        .filter(order_items::Column::OrderId.eq(order.id))
        .filter(order_items::Column::IsActive.eq(true))
        .count(&ctx.conn())
        .await?;
    if items > 0 {
        return Err(RepoError::Restricted);
    }
    Ok(())
}
```

This counts the items the user cannot see too, which `ctx.repo` would leave out. The items here are
soft-deleted, so the count skips the deleted ones: they would refuse the delete even after
`delete_all`. Another transaction can still add an item right after the count. If that must not
happen, lock the order first, both before this delete and wherever items are added.

To delete a parent with its children, release them first in the same transaction:

```rust
let tx = ctx.begin().await?;
let in_tx = tx.repo::<OrdersDome>();
in_tx.has_many(OrdersDome::ITEMS, order.id).delete_all().await?;
in_tx
    .belongs_to_many(OrdersDome::TAGS, order.id)
    .detach_all()
    .await?;
in_tx.delete(order.id).await?;
tx.commit().await?;
```

Each child and join row is deleted with the permissions and hooks of its own Dome. The parent's
Delete permission and `before_delete` are checked at `in_tx.delete`, after the children are gone;
if it is refused, dropping the transaction rolls the children back too. The tags themselves are
kept.

`restore(id)` puts a soft-deleted row back and returns it:

```rust
let order = orders.restore(42).await?;
```

- It needs the same permissions as `delete`: whoever may delete an order may bring it back. A row that is
  not deleted is `NotFound`. Of two restores at the same time one succeeds and the other is `NotFound`,
  as with `delete`.
- Where the primary key of a hasOne row is also its foreign key, bring the deleted row back with
  `restore`. The key is still taken, so `insert` cannot add another one.
- If another row took a value of a `unique` group in the meantime, such as the code of the order, it is a
  `Validation` error with the code `unique`, and the row stays deleted.
- It runs `before_restore` and `after_restore`, not the hooks of a save, `validate` or the check of the
  rows it refers to: no other column changes. If `after_delete` returned the stock of an order, take it
  again in `after_restore`.
- It does not restore the children, as `delete` does not delete them. Do so in the same transaction if
  the application deleted them together. `delete` leaves no mark of which ones went with the parent, so
  keep one if some were deleted before.

### Errors

| `RepoError` | What happened | Usual response |
|---|---|---|
| `Validation`, `IndexedValidation` | The input is refused | 422 with the errors |
| `Forbidden` | The user may not do this | 403 |
| `NotFound` | The row is missing, deleted or out of the user's reach | 404 |
| `Conflict`, `Duplicate`, `Restricted` | The condition of `update_if` is false, a unique index refuses the value, or the row is still in use | 409 |
| `App` | An error of your own, returned by a hook | up to you |
| `Db` | The database refused a statement or cannot be reached | 500 |
| `Usage`, `NotRegistered`, `ManagedColumn`, `BeforeFindReentered` | A mistake in the application, such as an association contained twice or a declaration that is not registered. No input of a user causes it | 500, and fix the code |

`RepoError` can grow, so end a `match` with a `_` arm.

When a hook fails for a reason of its own, return it with `RepoError::app`. It undoes the write like any
other error, and the caller gets the same value back:

```rust
// in before_save
stock_client.reserve(sku, 3).await.map_err(RepoError::app)?;

// at the caller
match orders.insert(am).await {
    Err(RepoError::App(error)) if error.is::<StockError>() => { /* the stock service failed */ }
    other => { /* ... */ }
}
```

`RepoError::app` also takes a string. If the user can correct the input, return `Validation` instead.

## 8. Saving request data

`patch` turns the columns and values of one row, a `serde_json::Map`, into an ActiveModel with the
first-stage validation. It saves nothing: pass the result to `insert` for a new row and to `update`
for an edit:

```rust
let mut columns = Map::new();
columns.insert("title".into(), json!("Third"));
let am = orders.patch(Some(order.id), &columns).await?; // set or change columns of `am` as needed
let saved = orders.update(order.id, am).await?;
```

`None` adds a row and `Some(id)` edits one. On an edit the key is not among the columns (`patch` sets
it in `am`), an omitted column is kept and a `null` sets NULL.

To save only if the row is unchanged, pass a condition to `update_if`. A false one returns `Conflict`
without reading the row again:

```rust
let am = orders.patch(Some(order.id), &columns).await?;
let saved = orders
    .update_if(order.id, am, orders::Column::Modified.eq(read_at))
    .await?;
```

**Every key is a column name.** Whatever a value looks like, `patch` never takes it as an
association or an option. Take the request apart before the call: pass the columns of the row, turn a
time of the last read into the condition of `update_if`, and save associations with the operations
of [section 7](#7-writing), after the row and in the same transaction if they belong together. The
name of an association or of no column is an `unknown` field error, and `modified` is `read_only`, so
nothing the client sends is dropped silently.

Dates and times outside the years 1 to 9999 (in UTC), the leap second `23:59:60` and strings or JSON
with a NUL character are a `type` error, since not every database can store them. So is a decimal with
more digits than the Rust type `Decimal` holds (about 28), which is not rounded. Values you set in Rust
are not checked for this.

An empty string is saved as it is, also in a column that allows NULL, and `required` means a missing
value or null. Refuse an empty title in `validate`, as `OrdersDome` does ([section 3](#3-domes)). If a
form sends an empty string for a blank field that has to be NULL, turn it into null before you call
`patch`. Examples are an optional email in a `unique` group, and the choice of "none" for an optional
foreign key: an empty string is `invalid_ref` for a string key and `type` for any other.

A string longer than its column is a `max_length` error. For a `Text` column that is 65,535 bytes on
MySQL, and there is no limit on PostgreSQL and SQLite. For the longer types of MySQL, write the type in
the entity, as sea-orm-cli does: `#[sea_orm(column_type = "custom(\"MEDIUMTEXT\")")]`, or `LONGTEXT` or
`TINYTEXT`. Their limit is that of the type.

**A child from request data.** `insert` of a hasMany or hasOne sets the foreign key itself, so make that
column `read_only` in the Dome of the child. `patch` then does not ask for it, and refuses it in the
request:

```rust
// in the Dome of the items
async fn column_access(
    &self,
    _ctx: &Context,
) -> Result<ColumnAccess<order_items::Entity>, RepoError> {
    Ok(ColumnAccess::all().read_only(order_items::Column::OrderId))
}

// where the request is saved
let am = ctx.repo::<OrderItemsDome>().patch(None, &columns).await?; // without `order_id`
let item = orders.has_many(OrdersDome::ITEMS, order.id).insert(am).await?;
```

If the user may write the foreign key, `patch` requires it (unless it may be NULL), and passing it on to
`insert` of the association is a `ManagedColumn`. Save such a row with its own Repo,
`ctx.repo::<OrderItemsDome>()`, and declare the belongsTo to the parent on its Dome, so that the save
checks the parent.

A column the user may not write is refused even when the hook would overwrite it:
`read_only` for a read-only column and `unknown` for a hidden one. If the form sends only unchanged
values, the update writes nothing ([section 7](#7-writing)).

`patch` returns a `RepoError`, like `insert`: `Validation(FieldErrors)` for input that is refused.
`FieldErrors` serializes as
`{"title": [{"code": "required", "message": "This field is required"}]}`; errors with values add
`params` (for example `{"max": 50, "unit": "chars"}`).

**When to reload a row.** The row returned by `insert`, `update` or `update_if` is not read again
after every hook has run. For example, if an item's `after_save` updates the order total in a separate
write after the order's `update` in the same transaction, the order it returned still carries the
old total and `modified`. Using that timestamp as the condition of the next edit can cause a
conflict even without another user editing the order.

If the application needs the latest values, reload the order after saving with
`let current = orders.get(saved.id).await?;`. This read uses the usual view permissions and
`before_find` filters. Use the reloaded values and their `modified` together for the next edit.

### Asking before a save

A question such as "a customer with this name exists, save anyway?" belongs to the application.
Save inside a transaction, look at the result, and roll back if a person has to confirm. The check
sees the saved row, so it also covers the values `before_save` changed.

```rust
enum Added {
    Saved(customers::Model),
    /// Nothing is saved; ask the user, then call again with `confirmed`.
    NeedsConfirmation(&'static str),
}

async fn add_customer(
    ctx: &Context,
    customer: customers::ActiveModel,
    confirmed: bool,
) -> Result<Added, RepoError> {
    let tx = ctx.begin().await?;
    let repo = tx.repo::<CustomersDome>();
    let saved = repo.insert(customer).await?;
    let same_name = repo
        .find()
        .filter(customers::Column::Name.eq(saved.name.as_str()))
        .filter(customers::Column::Id.ne(saved.id))
        .count()
        .await?;
    if same_name > 0 && !confirmed {
        tx.rollback().await?;
        return Ok(Added::NeedsConfirmation("name.duplicate"));
    }
    tx.commit().await?;
    Ok(Added::Saved(saved))
}
```

A check through `tx.repo` leaves out soft-deleted rows and rows outside `row_access`. To count rows
the user cannot see as well, query through `tx.conn()`. `after_save` and the observers also run for
the save that is rolled back. A rule that must always hold belongs in `validate` or `unique`, not in
a question.

## 9. Hooks and observers

| Hook | When |
|---|---|
| `before_find` | Before rows are read: add conditions and ordering |
| `before_save` | After the permission, row, column and condition checks, before validation: change the values to write, or refuse with `Err(RepoError::Forbidden)` |
| `after_save` | After the write, inside the transaction, before the observers |
| `before_delete` | After the row is found within `row_access(Delete)`: refuse with `Err(RepoError::Forbidden)`, or `Restricted` when it is still in use |
| `after_delete` | After a delete or purge, inside the transaction, before the observers |
| `before_restore` | After the deleted row is found within `row_access(Delete)`: refuse with `Err(RepoError::Forbidden)` |
| `after_restore` | After a restore, inside the transaction, before the observers |

`validate` (business rules on every save) is not a hook but runs in the same order. A save first
refuses the soft-delete flag (`ManagedColumn`), whoever the caller is. Then it runs:

1. `can(Add)` or `can(Edit)`.
2. For an update, the current row within `row_access(Edit)`, soft delete and `before_find`
   (`NotFound` otherwise).
3. `column_access` on the columns the caller writes, even if the value is unchanged.
4. The condition of `update_if` (`Conflict`). An update then ends here if every value is equal to the
   current row.
5. `before_save`.
6. `validate`, reference and unique checks, on the values from `before_save` too.
7. The write, with `created`, `modified` and the key set by cakedome. An UPDATE checks the condition
   of step 4 again.
8. `after_save` and the observers.

**Change values in `before_save`, check them in `validate`.** Both can read the database. The errors that
`validate` adds are returned together with those of the unique and reference checks, so the user sees all
of them at once; an `Err` from `before_save` ends the save there and hides the others. An `Err` from
`validate` is for a failure that is not a mistake in the input, and is returned as it is.

**On an update, `before_save` and `validate` get the whole row.** A column whose value changes is
`Set`; every other one is `Unchanged` with its current value, also when the caller left it out. Read a
value with `try_as_ref`, which takes both, and match `Set` only to ask whether the column changes.

```rust
// in the `before_save` of an item with the columns quantity, price and amount
if let (Some(quantity), Some(price)) = (am.quantity.try_as_ref(), am.price.try_as_ref()) {
    am.amount = Set(quantity * price); // also when only the price changes
}
```

With `Set` in that pattern the amount would stay as it was when only the price changes. In `validate`,
a rule that uses `try_as_ref` also refuses a row whose old value breaks it, whichever column changes; to
check new values only, match `Set`.

Values `before_save` sets are not checked against `column_access`, so it can fill a read-only
column such as the user who made the change. Take such values from the user on the `Context`,
never from another input column. Changing the primary key of an update or the soft delete flag is
a `ManagedColumn`. A `created` or `modified` value that the caller or the hook sets is written as set.
An update without a column to write runs none of steps 5 to 8. When a save is tried again after
a validation error, `before_save` runs again, so keep it free of side effects outside the
database.

**Hooks and association operations.** Saving a row runs only its own hooks. An association
operation runs the hooks and observers of each child or join row it writes, never the parent's.

**After the commit.** cakedome runs no hook after a commit. Send mail and other notifications
from the application after the outermost transaction commits. A failed notification cannot undo
a committed save. Record changes that must roll back with the save, such as an audit trail, in an
observer.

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

To leave out some entities, look at `change.table`, the name of the Dome (its table by default), and
return early: `if change.table == "sessions" { return Ok(()); }`.

`change.kind` is `Add`, `Edit`, `Delete` (also for a purge) or `Restore`. `change.before` and
`change.after` hold the row as JSON, without the `hidden` columns, so that a password does not end up in
the log. An add and a restore have no `before`, and a delete has no `after`. When only a hidden column changes, the two are therefore the same. To record
that change, compare the columns in `after_save`, which gets both rows with every column. Write with SeaORM directly inside an
observer; writing through a Repo would call the observers again.

Hooks and observers run in the transaction of the save, so a statement or save that fails in one
makes the whole save fail, even if the hook ignores the error. To go on after an error, run it in a
savepoint:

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

Besides the user, give permission methods and hooks any value of the request:

```rust
struct RequestInfo {
    locale: String,
}

let ctx = Context::new(db, registry)
    .with_extension(user)
    .with_extension(RequestInfo { locale: "ja".into() });
let locale = ctx.extension::<RequestInfo>().map(|r| r.locale.as_str());
```

Values are inherited by transactions. Set them when you create the Context. A value of a type that is
already set replaces it.

## 12. Schema

`repo.schema().await?` gives you a `cakedome::schema::Schema`: the fields, foreign keys, associations
and permissions of one entity for the current user. A user with View, Add or Edit gets it, and anyone
else `Forbidden`. It reads no rows and is the same for a list, a new row and an edit. The schema
types do not implement `Serialize`: the application chooses the JSON keys, type names and labels.

| Field | Content |
|---|---|
| `entity` | The name of the Dome, the kind of its primary key, and the name of that column if it is in `fields` |
| `fields` | The readable columns, then the virtual fields. `column_type` is SeaORM's `ColumnType`, with the length of a string and the digits of a decimal |
| `foreign_keys` | The columns with a reference check, once each, with the Dome and column they refer to |
| `relations` | Every usable association, in registration order, with its target and the columns it joins on. It does not depend on `default_contain` |
| `permissions` | Whether the user may view, add, edit and delete |

- `insertable` and `updatable` of a field tell whether `patch` takes the column on an add and on an
  edit. A string primary key is only `insertable`; managed and read-only columns and virtual fields are
  neither. They do not promise that a value or a save is accepted: `row_access(Edit)`, the reference
  check and the validation run on the save.
- Hidden and unreadable columns and unusable associations are left out. The `join` of a relation is
  `None` when one of its column names may not be shown. Without View, only the columns the user may
  enter are listed and `relations` is empty.
- The schema of an association's target or join table is not included: take it from that Dome's own
  `repo.schema()`.

The schema types are `#[non_exhaustive]`. When matching `ColumnType` or `JoinKeys`, handle future
variants with a wildcard arm, and include `..` in a pattern.

This example uses `serde_json = "1"` to describe the input of each field.

```rust
use cakedome::schema::{FieldSchema, Schema};
use sea_orm::entity::prelude::*;
use serde_json::{Value, json};

fn label<'a>(entity: &str, field: &'a str) -> &'a str {
    match (entity, field) {
        ("orders", "title") => "Title",
        ("orders", "customer_id") => "Customer",
        _ => field,
    }
}

fn field_json(schema: &Schema, field: &FieldSchema) -> Result<Value, &'static str> {
    let (kind, max_length) = match &field.column_type {
        ColumnType::String(StringLen::N(max)) => ("string", Some(*max)),
        ColumnType::String(_) | ColumnType::Text => ("text", None),
        ColumnType::Integer | ColumnType::BigInteger => ("integer", None),
        ColumnType::TimestampWithTimeZone => ("datetime", None),
        _ => return Err("unsupported column type"),
    };
    let choices = schema
        .foreign_keys
        .iter()
        .find(|k| k.column == field.name)
        .map(|k| k.target.as_str());
    Ok(json!({
        "name": field.name,
        "label": label(&schema.entity.name, &field.name),
        "type": kind,
        "maxLength": max_length,
        "onAdd": field.insertable,
        "onEdit": field.updatable,
        "required": !field.nullable && field.insertable,
        "choices": choices,
    }))
}
```

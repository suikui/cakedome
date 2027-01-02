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

Each entity is an ordinary SeaORM entity (`DeriveEntityModel`, with an empty `Relation`) with the
`Serialize` and `Deserialize` of serde. Associations are declared on the Domes instead.

1. [Setup](#1-setup)
2. [Table settings](#2-table-settings)
3. [Domes](#3-domes)
4. [Permissions](#4-permissions)
5. [Registry and Context](#5-registry-and-context)
6. [Reading](#6-reading)
7. [Writing](#7-writing)
8. [Transactions and locks](#8-transactions-and-locks)
9. [Deleting and restoring](#9-deleting-and-restoring)
10. [Saving request data](#10-saving-request-data)
11. [Hooks and observers](#11-hooks-and-observers)
12. [Messages](#12-messages)
13. [Values on the Context](#13-values-on-the-context)
14. [Schema](#14-schema)

## 1. Setup

The examples use the 0.4 API.

```toml
[dependencies]
cakedome = "0.4"
sea-orm = { version = "2.0", features = ["macros", "sqlx-mysql", "runtime-tokio-rustls"] }
serde = { version = "1", features = ["derive"] }
```

Enable the database driver and async runtime your application uses on SeaORM. Generate the entities
with `sea-orm-cli generate entity --with-serde both`: cakedome makes the JSON of a row and reads an
input with the `Serialize` and `Deserialize` of the Model, so every entity needs them, also one that
is never turned into JSON. Most items come in with:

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

Keep MySQL in its strict mode, with the `STRICT_TRANS_TABLES` of the default `sql_mode`. Without it, the database changes a value
that does not fit its column and saves it without an error.

String keys (a `String` primary key, and the string columns associations join on) match exactly:
`JP`, `jp` and `JP ` are three keys. Give their columns a definition that compares and stores
strings the same way. cakedome does not check it. `patch` checks the length written in the entity; for a
key set in Rust, a database may cut spaces that do not fit without an error.

**Make a foreign key column at least as long as the column it refers to**, whether that is the primary key, a `binding_key` or a
`target_binding_key`. In a `VARCHAR(3)` of MySQL and PostgreSQL, the key `"ABC "` of one customer is saved as `"ABC"`, and the
order then belongs to the customer with that key, without an error. `Registry::verify` does not compare the lengths.

| Database | Column of a string key |
|---|---|
| MySQL | `VARCHAR` with the collation `utf8mb4_0900_bin` |
| PostgreSQL | `varchar` or `text` with a deterministic collation (the default is one), in a UTF-8 database. The two columns an association joins have the same collation, or one of them the default |
| SQLite | TEXT affinity, such as `VARCHAR` or `TEXT`, with the built-in `BINARY` collation (the default), also in primary keys and unique indexes |

On MySQL and PostgreSQL, make the column at least as long as in the entity. If the database takes
`abc` and `ABC` for the same key, `contain` and `load` leave out the orders with `abc` of the
customer `ABC`, although `has` and `with_count` count them, and a `sync` removes a pair that differs
only in case and adds it again.

### Column types

A column of any type that SeaORM reads and writes works as it is. The serde of the Rust type in the
entity decides the form in JSON, and the attributes of serde change it
([section 3](#the-json-of-a-column)).

| Column | Type in the entity | JSON |
|---|---|---|
| `VARCHAR`, `CHAR`, `TEXT` | `String` | a string |
| `TINYINT`, `SMALLINT`, `INT`, `BIGINT` | `i8`, `i16`, `i32`, `i64` | a number |
| the same with `UNSIGNED` (MySQL) | `u8`, `u16`, `u32`, `u64` | a number |
| `FLOAT` or `REAL`, `DOUBLE` | `f32`, `f64` | a number; an `f32` of 0.1 is `0.10000000149011612` |
| `DECIMAL(10, 2)` | `Decimal`, with the digits in `column_type` | a string such as `"1234.50"`, with the digits the database returns; SQLite drops the zeros at the end |
| `BOOLEAN` | `bool` | `true`, `false` |
| `DATE` | `Date` | `2026-10-17` |
| `TIME` | `Time` | `09:30:00`, with a fraction if it has one: `09:30:00.500` |
| `UUID`, `BINARY(16)` | `Uuid` | a string |
| `JSON`, `JSONB` | `Json`, or your own type with `FromJsonQueryResult` | the value |
| `BINARY`, `VARBINARY`, `BLOB`, `BYTEA` | `Vec<u8>` | an array of numbers |
| `ENUM`, `VARCHAR`, `INT` and others | an enum with `DeriveActiveEnum` | the name of the variant, not the value in the database |
| Arrays (PostgreSQL) | `Vec<T>` of a type in this table | an array |
| Datetimes | `DateTimeUtc`, `DateTimeWithTimeZone` or `DateTime`, see below | |

- **Write the length of a string** that a user enters: `#[sea_orm(column_type = "String(StringLen::N(50))")]`.
  sea-orm-cli leaves it out, and `patch` then cannot check it. PostgreSQL and MySQL refuse a longer value
  when it is saved, with a `Db` error instead of the `max_length` error that a form can show. The same goes for
  bytes (`Vec<u8>`).
- **Write the digits of a decimal**: `#[sea_orm(column_type = "Decimal(Some((10, 2)))")]`. Without them `patch`
  checks none, and the database may round a value with more. Give a `NUMERIC` of PostgreSQL at most 28 decimal
  places, as many as a `Decimal` holds: with 30 or more, the JSON of a negative value near 0 can panic.
- **For `BOOLEAN` on MySQL sea-orm-cli writes `i8`**, because MySQL stores it as `TINYINT(1)`. Change it to
  `bool`: the JSON is then `true` or `false`, and only a `bool` can be the flag of a soft delete.
- **For `BINARY(16)` on MySQL sea-orm-cli writes `Vec<u8>`.** If the column holds UUIDs, change it to
  `Uuid`, or the JSON is an array of numbers.
- **For the longer `MEDIUMBLOB` and `LONGBLOB` of MySQL sea-orm-cli writes a field that SeaORM skips.** Write
  `#[sea_orm(column_type = "custom(\"LONGBLOB\")")]` and `Vec<u8>` instead. The limits of bytes are in
  [section 10](#10-saving-request-data).
- **For arrays sea-orm-cli leaves out the length and the digits of the elements**, so `patch` does not check
  them in a `VARCHAR(20)[]` or `NUMERIC(10, 2)[]`. Write the type of the elements to have them checked:
  `#[sea_orm(column_type = "Array(sea_orm::sea_query::RcOrArc::new(ColumnType::String(StringLen::N(20))))")]`.
  An array holds no NULL and no other array. A `Vec` of your own JSON type (`FromJsonQueryResult`) is no array: give
  the column the type `"Json"` or `"JsonBinary"`.
- **A column without a Rust type, such as an `INET` or `INTERVAL` of PostgreSQL, is a `String`** if the entity
  reads and writes it as text: `#[sea_orm(column_type = "Inet", select_as = "text", save_as = "inet")]`. `patch` does
  not check the form of the value. If a user enters it, check it with a `deserialize_with`
  ([section 3](#the-json-of-a-column)) or in `validate`; a slip such as `10.0.0.256` is otherwise a `Db` error when it
  is saved.
- **Use `VARCHAR(n)` instead of the `CHAR(n)` of PostgreSQL.** A shorter value is read with spaces at its end and does
  not match when it is compared with what was read: `unique` misses a duplicate, and `update_if` is a `Conflict`.
- **Use `VARBINARY(n)` and `VARCHAR(n)` instead of the `BINARY(n)` and `CHAR(n)` of MySQL**, except for a `Uuid` in a
  `BINARY(16)`. A `BINARY(n)` adds zeros to a shorter value, and a `CHAR(n)` drops the spaces at its end. The row then
  differs from the input: `unique` misses a duplicate, which a unique index still refuses (`Duplicate`), and the same
  input is written each time it is sent.
- **Unsigned integers are for MySQL.** SeaORM does not read a `u8`, `u16` or `u64` from PostgreSQL, nor a
  `u64` from SQLite. A `u32` in an `INTEGER` of PostgreSQL cannot be saved above 2,147,483,647. PostgreSQL has no
  integer of one byte, so an `i8` cannot be saved there either.
- **Use `Decimal` for decimals and the types of chrono for dates and times** (`Date`, `Time`, `DateTime`,
  `DateTimeUtc`, `DateTimeWithTimeZone`). SeaORM also takes `BigDecimal` and the types of the `time` crate, but
  `patch` does not check their digits and years: the database rounds a `1234.567` sent for a `DECIMAL(10, 2)`,
  and on MySQL a save or a search with a negative year in a type of `time` is a `Db` error that also takes a
  connection out of the pool for good. In a transaction, the `rollback` after it never returns.
- **Use a `TIME` of MySQL only for a time of day, as `TIME(6)`.** One without digits rounds to seconds: a
  `23:59:59.9` becomes `24:00:00`, which cannot be read, and the save is a `Db` error. So is `9999-12-31T23:59:59.9`
  in a `DATETIME` without digits, and the same time in a `TIME(0)` of PostgreSQL, the default of Laravel. It can also hold a duration: a row with 24 hours or more,
  such as `100:00:00`, cannot be read (a `Db` error), and a negative one is read without its sign. The `TIMETZ`
  of PostgreSQL cannot be read either. **One row that cannot be read makes every list with it a `Db` error.** Outside a
  transaction, such a save leaves the row there although it is an error.
- **`patch` does not check the range of a `MEDIUMINT` and a `YEAR` of MySQL, nor the length of JSON in a `TEXT`
  column.** A value outside is a `Db` error, and a `YEAR` of 1 to 99 becomes one of four digits,
  such as 2001 or 1999. Make the column an `INT`, a `SMALLINT` or a `JSON`, or check it in
  `validate`.
- The keys, which are the primary key and the columns that associations join on, are an `i32`, `i64`, `u32`,
  `u64`, `Uuid` or `String`. Both sides have the same type: the `BIGINT UNSIGNED` of Laravel's `id()` is a
  `u64`, and so are the foreign keys to it. A `TEXT` column cannot be the primary key. For a primary key
  of several columns, see [below](#primary-keys-of-several-columns).
- **Write `#[sea_orm(primary_key, auto_increment = false)]` on an integer key that the database does not generate**, such as
  that of a hasOne child which is also its foreign key. Without it SeaORM takes the key as generated. An insert that cannot
  save the key it was given is then a `Usage` error, or a `Db` one if SeaORM finds no row to read back: 0 on
  MySQL, a negative one on MySQL and SQLite, and any key in a column of MySQL without `AUTO_INCREMENT` or in a table of
  SQLite with a `BIGINT PRIMARY KEY`. The row is written by then, so roll back the transaction. An insert without a key is not `required`: it is saved under the next number, or is a
  `Db` error in such a column of MySQL.
- **On SQLite, declare a key that the database generates as `INTEGER PRIMARY KEY`**, as SeaORM does. SQLite generates no key
  for a `BIGINT PRIMARY KEY`: an insert without one saves NULL as the key, and SeaORM can return another row in its place.
- cakedome does not check that the Rust type fits the column. If it does not, such as an `i64` for an `INT`,
  reads and saves are a `Db` error. A `Vec<String>` or `Vec<i32>` for a JSON column makes SeaORM panic on SQLite and MySQL:
  use `Json` or a type with `FromJsonQueryResult`.
- **In a table of SQLite that you create with your own SQL, give a JSON column the type `json_text`**, as SeaORM does. SQLite
  turns a number in a column declared `JSON` into one of its own, which SeaORM does not read back as JSON, and saving JSON that is
  only a number, such as `5`, is a `Db` error. Give a decimal column the type `real_decimal(10, 2)` or `REAL`: in one declared
  `DECIMAL(10, 2)`, SQLite stores `1000.00` as an integer, which SeaORM does not read as a decimal, and a save or read of it
  is a `Db` error.

The Rust type of a datetime column in the entity depends on whether the column holds UTC times:

| Column | Type in the entity | JSON |
|---|---|---|
| PostgreSQL `TIMESTAMPTZ`; MySQL `DATETIME(6)` with UTC times, or `TIMESTAMP(6)` (see below) | `DateTimeUtc`, or `DateTimeWithTimeZone` | `2026-10-17T01:02:03.123456Z` |
| PostgreSQL `TIMESTAMP`; MySQL `DATETIME(6)` | `DateTime` | `2026-10-17T01:02:03.123456` |

The fraction is left out when it is zero (`2026-10-17T01:02:03Z`). A `DateTime` has no offset, and
cakedome does not know which time zone it is in: the JSON has none either, and `patch` refuses a value
with one. sea-orm-cli writes `DateTimeWithTimeZone` for a `TIMESTAMPTZ`. `patch` turns both into UTC, and
a row that was read is in UTC too, as PostgreSQL and MySQL keep no offset (SQLite keeps the one of a value
set in Rust). Registration does not look at the
database: a `DateTimeUtc` for a PostgreSQL `TIMESTAMP` registers, and then every read and save of the
table is a `Db` error.

A `TIMESTAMP` of MySQL holds the times from 1970 to January 19, 2038 only. Use `DATETIME(6)` for a new
table. For a `TIMESTAMP` that is there already, write `#[sea_orm(column_type = "Timestamp")]` in the entity:
`patch` then refuses a time outside that range with a `type` error. Without it cakedome cannot tell the
column from a `DATETIME`, and the save is a `Db` error.

### Primary keys of several columns

A table whose primary key has 2 to 12 columns, such as `post_tags(post_id, tag_id)` or
`order_lines(order_id, line_no)`, works like one with a single column. In the entity, each of them has
`#[sea_orm(primary_key, auto_increment = false)]`.

- The key is a tuple, as in SeaORM: `repo.get((post_id, tag_id))`, in the order of the columns in the entity.
- An add needs the columns of the key from you. One that is missing is `required`, and a key already in use is a
  `unique` error on its first column. A soft-deleted row still has its key: put it back with `restore`.
- An update changes no column of the key: another value is `ManagedColumn`.
- Such a table can be the child of a hasMany or hasOne and the join table of a many-to-many. cakedome sets the
  foreign keys to the parent and the target as before.
- An association joins on one column. To refer to a table whose key has several, choose one of them with
  `binding_key`, or `target_binding_key` for the target of a many-to-many. Without it, the registration does not
  compile. Choose one whose values are unique by themselves (see the unique indexes in
  [section 2](#2-table-settings)).
- An observer gets the key as `RowId::Composite`, with the value of each column.

## 2. Table settings

cakedome guesses nothing from table or column names. Each Dome names its managed columns in
`Dome::initialize`, or on the `DomeConfig` that `Registry::add` returns. A table without settings
has no managed column, and `delete` removes its rows.

| Setting | Meaning |
|---|---|
| `soft_deleted_when_false(column)` | `delete` sets the Boolean flag to false, and reads see only rows where it is true. For a flag that is true on the rows in use, such as `is_active` |
| `soft_deleted_when_true(column)` | `delete` sets the Boolean flag to true, and reads see only rows where it is false. For a flag that is true on the deleted rows, such as `is_deleted` |
| `soft_deleted_at(column)` | `delete` sets the datetime column to the current time in UTC, and reads see only rows where it is NULL. For a column with the time of the delete, such as `deleted_at` |
| `hard_delete()` | `delete` removes the row (the default) |
| `created_column(column)`, `modified_column(column)` | Datetime columns cakedome sets to the current time in UTC on add and update, unless your code gives a value |
| `order_column(column)` | A column of any sortable type (a number, a name, a date) that orders children and join rows when they are read, then the primary key; the application writes it |

Make a Boolean flag `NOT NULL`: a row with NULL is neither in use nor deleted, so no read
returns it except `with_deleted`. The column of `soft_deleted_at` is the opposite: it must allow NULL, such as
an `Option<DateTimeUtc>`.

Where this guide says "soft-delete flag", it also means that datetime column.

The last of `soft_deleted_when_false`, `soft_deleted_when_true`, `soft_deleted_at` and `hard_delete` wins,
and so does the last setting of each managed column; a flag set before `hard_delete` is no longer managed.
Registration panics if a column does not fit its role: the flag must be Boolean, the time columns a datetime,
and the column of `soft_deleted_at` a datetime that allows NULL. `Registry::verify` panics if one column has two
of these times, as an update would then change the creation time, or delete the row. The type of the order
column is not checked.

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
- each group of `unique`,
- the column that a `binding_key` or `target_binding_key` of an association chooses, by itself.

cakedome checks all but the last before it writes, to return an error the user can read. The `unique` error has
the name of the first column of the group, even if the user cannot see that column. When two
transactions pass the check together, the index refuses the later row and the save returns
`RepoError::Duplicate`; without the index both rows stay. With a soft delete, the check does not count
the deleted rows (the group does not need the flag), so leave them out of the index too: `CREATE UNIQUE INDEX … ON billings (customer_id) WHERE is_active` on PostgreSQL
and SQLite, `… ON billings ((CASE WHEN is_active THEN customer_id END))` on MySQL (`NOT is_deleted` for a flag that is true on the deleted rows). To keep the value of a deleted
row from being used again, index every row; the save is then refused with `Duplicate`.

**Keep the values of a `binding_key` or `target_binding_key` column unique.** cakedome does not look for
duplicates. If orders refer to customers by their `account_no`, an order holds only that number. When two customers
share it:

- `select` or `attach` of the second customer succeeds without an error, and the association then reads the first.
- In a hasMany both customers have the same children, so `delete_all` on the first deletes those of the second.
- In a hasOne, an `insert` for the second is a `duplicate` error if the first has a row. So are the two customers given
  together to `attach_with` or `sync_with`.

For the index:

- Put it on that column alone. One on `(company_id, account_no)` allows the same number in another company. A column
  chosen from a primary key of several is not made unique by the primary key either.
- Index every row, also with a soft delete. Without the deleted rows, a new customer can get the number of a deleted one,
  and the old orders then refer to the new customer.

Only the `binding_key` of a hasMany, hasOne or many-to-many that a `filter` or `finder` makes read-only may choose a
column with duplicates. An association that refers to a primary key of one column, without a `binding_key`, cannot have
them.

A group with a column that gets its value from a default of the database is not checked, as the value is not known before
the write. Only the index refuses a duplicate (`Duplicate`).

Leave generated columns out of a group. An update or restore that changes one is checked with its old value, so a free value can
be refused and a duplicate missed. If `email_key` is computed as `LOWER(email)`, declare `unique([TenantId, Email])` and put the unique
index on `(tenant_id, email_key)`: the check finds the same address, and the index refuses one that differs only in case
(`Duplicate`).

**Foreign key constraints.** cakedome does not create them either, and it does not look for children
when a parent is deleted ([section 9](#9-deleting-and-restoring)). Add a constraint to every foreign key whose parent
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
through the target's Dome, once per foreign key column. A foreign key that the database fills in itself,
with a default in an insert or as a generated column, is checked in the same way after the write, and is `invalid_ref`
if the user cannot select the target: save such a table in a transaction and roll it back
([section 8](#8-transactions-and-locks)). `touch`, a soft delete and `restore` check a generated one too if they
change it. A rule every save must follow goes in
`validate`, which can read the database. An association joins one foreign key column with one
column of the table it refers to: the primary key, whatever its name, unless you choose another one with `binding_key`, or
`target_binding_key` for the target of a many-to-many. A table whose primary key has several columns always needs that
choice ([section 1](#primary-keys-of-several-columns)). The chosen column needs a unique index
([section 2](#2-table-settings)).

**One foreign key, one target.** The declarations that can write a foreign key must refer to the same
column of the same table, or `Registry::verify` panics: every belongsTo, and the hasMany, hasOne and
many-to-many without a `filter` or `finder`. Several belongsTo of one Dome on one foreign key must also
have the same target Dome, because the reference check goes through its permissions. Any number of them
may read the same target with different conditions, such as `customer` and a `corporate_customer` with a
`finder`. Declarations with a `filter` or `finder` only read, so they may share a foreign key with
others, such as the comments of articles and of photos told apart by `comments.kind`.

The name of an association cannot be empty or have a `.` in it, which separates the names in `contain_path` and the
like: registering one panics.

Other settings in `initialize`:

| Method | Purpose |
|---|---|
| `default(column, json)` | A fixed default for a column an add leaves out, through `patch` or from code. It also fills a column the caller cannot write, such as the `status` of a new order: `patch` leaves it unset, and `insert` fills it. The JSON has the form of an input. `Registry::verify` panics on a value that the column does not take, and on a default for the primary key, a creation or update time or the soft-delete flag, which would never be used. It does not know the database, so a value over a limit of MySQL only (the length of a `TEXT` or `BLOB`, the range of a `TIMESTAMP`) is an error of `patch` or of the add |
| `hidden(column)` | Not in the JSON of a row or the schema, and refused by `patch`, for every user, such as a password hash. Your code still reads and writes it |
| `json_example(column, json)` | One value that can be read, for a column that only takes a form of its own ([below](#the-json-of-a-column)) |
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

### The JSON of a column

The serde of the Model converts the JSON of a row and the input of `patch`. Change the form with the usual
attributes of serde:

```rust
#[derive(Clone, Debug, PartialEq, Eq, EnumIter, DeriveActiveEnum, Serialize, Deserialize)]
#[sea_orm(rs_type = "String", db_type = "String(StringLen::N(1))")]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    #[sea_orm(string_value = "L")]
    Low,
    #[sea_orm(string_value = "H")]
    High,
}

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "tickets")]
#[serde(rename_all = "camelCase")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub priority: Priority,
    #[serde(deserialize_with = "postal_code")]
    pub postal_code: String,
    #[sea_orm(column_type = "Inet", select_as = "text", save_as = "inet")]
    pub address: String,
}

fn postal_code<'de, D: Deserializer<'de>>(json: D) -> Result<String, D::Error> {
    let code = String::deserialize(json)?;
    match code.split_once('-') {
        Some((area, town)) if area.len() == 3 && town.len() == 4 => Ok(code),
        _ => Err(serde::de::Error::custom("use the form 100-0001")),
    }
}
```

The JSON of a ticket is `{"id": 1, "priority": "low", "postalCode": "100-0001", "address": "10.0.0.1"}`, while
the database has `L` as its `priority`.

- **Names**: the names of `rename_all` and `rename` are the keys of a row, of the input of `patch`, of its
  errors, of the schema and of the rows that observers get. Use them for the errors you add in `validate`.
  Permissions such as `hide`, conditions and ordering still take the columns of the entity; only `order_by_path` and
  `filter_path`, which take a name, take this one. `Registry::verify`
  panics if a name differs between serializing and deserializing, if two columns have the same one, or if it is
  `_joinData`, the key of the join row. So it does for a field that SeaORM and serde name differently: one with
  a `_` at an end, such as `_version`, or two in a row, under a `rename_all` of `snake_case`, `kebab-case` or
  their upper case forms, and under most of them one that is not in snake case. Write
  `#[serde(rename = "_version")]` on the field. **Do not give a column the name of another one, nor a field that
  is no column that of a column.** cakedome takes it for that column, and a value you `hide` can be in the JSON;
  `Registry::verify` does not find every case. In an entity with an `impl ColumnTrait` written by hand, write a
  changed name in `ColumnTrait::json_key` too, or `Registry::verify` panics or the column is missing from the
  JSON. In two more cases `Registry::verify` does not find that a column is missing from the JSON: one with
  `skip_serializing_if` whose name differs between serializing and deserializing, unless `json_example` gives it a
  value that is not left out, and a name such as `straße`, whose letters change in upper case, under a `rename_all` in
  upper case. Write a `rename` on the latter.
- **Values**: `with`, `serialize_with` and `deserialize_with`, such as for another format of a date or for bytes
  in base64.
- **Leaving out**: a column with `#[serde(skip_serializing)]` is not in the JSON of a row. `patch` refuses one
  with `#[serde(skip_deserializing)]` as `read_only`. `#[serde(skip)]` does both. The schema still has the name;
  use `hidden` for a column whose name must not be known.
- **Not used**: `#[serde(default)]`, as the `default` of the Dome fills a column that was left out, and the names of
  `#[serde(alias)]`. `#[serde(flatten)]` does not work: `Registry::verify` panics.

**Samples.** `patch` puts a sample value into each column that was not sent to make a Model, and takes it out
again. A sample is never saved. At startup cakedome looks for a value that each column takes, such as an empty
string, 0 or a date. It finds none for a column that only takes a form of its own, such as `postal_code` above,
and `Registry::verify` panics with the name of the column. Give it one value that can be read:

```rust
struct TicketsDome;

#[async_trait]
impl Dome for TicketsDome {
    type Entity = tickets::Entity;

    fn initialize(e: DomeConfig<'_, tickets::Entity>) -> DomeConfig<'_, tickets::Entity> {
        e.json_example(tickets::Column::PostalCode, json!("100-0001"))
    }

    async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
        Ok(ctx.extension::<AppUser>().is_some())
    }
}
```

### Virtual fields

A virtual field is a value the Dome computes for each row it turns into JSON, such as a full name
from two columns. Its Rust type decides its JSON and its `column_type` in the schema. It is any type
with `Serialize` that SeaORM takes as the value of a column, such as a `String`, an `i64`, a `Decimal`, a
datetime or an enum with `DeriveActiveEnum`, or an `Option` of one.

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
- A denied `can` returns `Forbidden`, before a row is read or written; rows outside `row_access` are `NotFound`. To
  answer an HTTP request with 401 instead of 403, look at your own user.
- Lists, counts, gets, associations and aggregates share the View condition, so a row cannot be
  seen one way and hidden another. `Add` has no existing row, so `row_access` is not used for it.
- A decision on one row goes in `before_save` or `before_delete`: return `Err(RepoError::Forbidden)`
  ([section 11](#11-hooks-and-observers)).
- A column hidden with `hide` or `hidden` is left out of the JSON, but it is still in the Model that
  `get` and `find` return, so that your code can use it. Answer a request with `to_json`, not with the
  Model. On a column no user may see, such as a password hash, put `#[serde(skip_serializing)]` as well
  as `hidden`: a Model returned by mistake then leaves it out too.
- Associations follow the target's Dome: an association is usable when the target (and the join
  table) may be viewed and, for belongsTo, the foreign key column is readable.
- **If you hide a column that a `binding_key` joins on, hide the foreign key of the children too.** With
  orders joined on the member number of a customer and only that number hidden, the foreign key of each order in
  `contain` shows it. In a many-to-many it is the foreign key of the join table, in `_joinData`.
- The answers of `can`, `row_access` and `column_access` are reused within one `Context` and the
  transactions begun from it. An answer found inside a transaction is dropped when that
  is rolled back. `with_extension` starts over. Operations started at the same time, as with
  `tokio::join!`, can call the same method more than once until the first answer is there. Hooks run for every
  row.
- **They must not read their own Dome through `ctx.repo`.** That read asks the same method again, so it is
  a `Usage` error. The usual case is the table of the users. Read the user once at the start of the request
  and put them on the `Context`, or read the row through `ctx.conn()`, which checks no permission:

  ```rust
  // in the Dome of the table the users are in
  async fn can(&self, ctx: &Context, _action: Action) -> Result<bool, RepoError> {
      let Some(user) = ctx.extension::<AppUser>() else {
          return Ok(false);
      };
      let row = customers::Entity::find_by_id(user.id).one(&ctx.conn()).await?;
      Ok(row.is_some_and(|row| row.is_active))
  }
  ```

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
| `find`, `count`, `into_select`, `get` | `View` | is left out; `get` is `NotFound` |
| `update`, `update_if`, `touch`, `select`, `clear` | `Edit` | `NotFound` |
| `delete`, `purge`, `restore` | `Delete` | `NotFound` |
| `scope(action)` | that of the action | does not meet the condition returned |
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
- **The target of a foreign key is checked also when a hook or a `default` set it.** If `before_save` sets who made a request
  and only admins see the table of the users, the requests of everyone else are refused with `invalid_ref`.
  In the Dome of that table, allow `can(View)` to everyone and narrow it to their own row in `row_access`:

  ```rust
  // in the Dome of the table the users are in
  async fn row_access(&self, ctx: &Context, _action: Action) -> Result<Condition, RepoError> {
      let Some(user) = ctx.extension::<AppUser>() else {
          return Err(RepoError::Forbidden);
      };
      if user.admin {
          return Ok(Condition::all());
      }
      Ok(Condition::all().add(customers::Column::Id.eq(user.id)))
  }
  ```

- The `UPDATE` itself does not have the condition of `row_access`. If another connection moves the row out
  of the range after it was read, the update still goes through. Where that matters, lock the row first
  ([section 8](#locking-rows)).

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
- To let one caller leave the condition out, pass a value of your own type with `option` and look for it in
  `before_find`:

  ```rust
  /// Passed to read the orders of the old system too.
  struct WithLegacy;

  // in before_find
  if options.contains::<WithLegacy>() {
      return Ok(());
  }

  // where they are read
  let every = orders.find().option(WithLegacy).all().await?;
  ```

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

`verify()` panics on mistakes such as a `default` that its column does not take, an association whose
target is not registered or a foreign key whose type does not match. Always call it.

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
    .await?; // Option<Loaded<orders::Model>>
let n = orders.find().count().await?;
```

For one page of the rows and the number of all of them, write the filter once in a closure and use it for both:

```rust
let open = || {
    orders
        .find()
        .filter(orders::Column::Title.not_like("closed%"))
};
let total = open().count().await?;
let page = open()
    .order_by_desc(orders::Column::Id)
    .limit(20)
    .all()
    .await?;
```

Compare a column with a value of its own type. On PostgreSQL write `Id.eq(3_i64)` for an `i64`
column, not `Id.eq(3)`: the latter is an `i32`, for which the connection prepares the statement, and a
later read with the same SQL and an `i64` can fail with `incorrect binary data format`.

To look for one of many values, use one `is_in`, which takes about 32,000 values on SQLite and 65,000 on the others,
not a condition for each value. About a thousand conditions side by side, in calls of `filter` or `has_where` or in a
`Condition`, overflow the stack and end the process, as they do in SeaORM itself.

The rows of `find().all()` and `first` are `Loaded`: a Model with the associations read for it. A `Loaded`
can be used like its Model (`row.title`), and `row.into_model()` gives the Model itself where you need one.

`to_json` and `to_json_one` take a `Loaded`. `get`, `insert` and `update` return a Model, so wrap it with
`Loaded::from`:

```rust
let list = orders.to_json(&recent).await?;
let json = orders.to_json_one(&Loaded::from(one)).await?;
```

### Associations

Load associations with `contain` and read them with `related`. Each association takes one `IN` query, or one
per 30,000 rows. A many-to-many takes two, one for the join table and one for the targets:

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
```

Choose the associations with an `if`: `contain` does not change the type of the `find`.

```rust
let mut detailed = orders.find().order_by_desc(orders::Column::Created);
if with_items {
    detailed = detailed.contain(OrdersDome::ITEMS);
}
let rows = detailed.all().await?;
```

Narrow or order the rows of an association for one read with `query`. `with` reads the associations of
its rows too, such as `OrdersDome::ITEMS.with(OrderItemsDome::PRODUCT)`:

```rust
let rows = orders
    .find()
    .contain(OrdersDome::ITEMS.query(|q| {
        q.filter(order_items::Column::Name.eq("Pen"))
            .order_by_desc(order_items::Column::Id)
    }))
    .all()
    .await?;
```

For rows you already have, `Loaded` or Models, `load` reads one association into a map, and `load_where`
does so with conditions:

```rust
let items = orders.load(&recent, OrdersDome::ITEMS).await?; // order id -> Vec<order_items::Model>
let pens = orders
    .load_where(&recent, OrdersDome::ITEMS, |q| {
        q.filter(order_items::Column::Name.eq("Pen"))
    })
    .await?;
```

A tag read through a many-to-many also has its row of the join table, for columns such as `seq`. In the
JSON it is `_joinData`:

```rust
let rows = orders.find().contain(OrdersDome::TAGS).all().await?;
for tag in rows[0].related(OrdersDome::TAGS)? {
    let link = tag.join_data(OrdersDome::TAGS).expect("read through TAGS"); // &setting_order_tags::Model
}
```

- Soft-deleted rows are not read, unless you ask for them (below). Targets of associations go through
  their own Dome's permissions.
- `to_json` returns only the columns `column_access` lets this user read. A contained row has the same
  columns as when it is read by itself, such as the `order_id` of an item. Hide the ones you do not
  want with `column_access` or `hidden`, or remove them in the application. If the foreign key of a
  belongsTo is hidden, such as the `customer_id` of an order, the association cannot be read, as the customer would
  tell the value: `contain` is `Forbidden`, and `contain_default` leaves the customer out. If the response only does
  not need the column, remove it in the application. If the user must not know the value, hide it and do without the
  association.
- `filter`, `order_by_desc`, `limit` and the like may come before or after `contain`. They are about the
  rows of this table. `count` ignores `limit` and `offset`.
- `first` reads one row, also after `contain`. Give it an order: without one, any of the rows can come
  back.
- `get_detail(id)` reads one row with the associations `Dome::default_contain` returns.
  `find().contain_default()` uses the same paths; `get` and `find().all()` read none.

### Filtering, counting and ordering by an association

Filter the rows by whether they have a row of an association, of any kind:

```rust
let with_items = orders.find().has(OrdersDome::ITEMS).all().await?;
let with_pen = orders
    .find()
    .has_where(OrdersDome::ITEMS, order_items::Column::Name.eq("Pen"))
    .all()
    .await?;
let untagged = orders.find().doesnt_have(OrdersDome::TAGS).all().await?;
```

Show how many rows of a hasMany each row has with `with_count`, or only whether there is one, also of a
hasOne, with `with_exists`. Neither reads the rows themselves:

```rust
let rows = orders
    .find()
    .with_count(OrdersDome::ITEMS)
    .with_exists(OrdersDome::ITEMS)
    .all()
    .await?;
for row in &rows {
    let count = row.count(OrdersDome::ITEMS)?; // u64
    let any = row.exists(OrdersDome::ITEMS)?; // bool
}
```

- All of them see only the rows that `contain` would read: a deleted item, or one the user may not see, does
  not count. A user who cannot use the association gets `Forbidden`.
- `to_json` adds them under the name of the association: `items_count` and `items_exists`. If a column, an
  association or a virtual field has that name too, `to_json` is a `Usage` error; `row.count(..)` still works.
- To count and filter by the same condition, declare an association with that `filter`
  ([section 4](#where-to-write-a-condition)).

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

On a page where the user chooses the order, and to order by a column more than one association away, give
the name to `order_by_path`. Here, `sort` is the `String` that the page sent:

```rust
/// The columns that this list can be ordered by.
const SORTS: [&str; 2] = ["title", "customer.name"];

let mut listed = orders.find();
if SORTS.contains(&sort.as_str()) {
    listed = listed.order_by_path(&sort, sea_orm::Order::Asc);
}
let rows = listed.order_by_desc(orders::Column::Id).all().await?;
```

- The name of a column is the one in the JSON and in the `fields` of the schema. Join the associations before it
  with a `.`. A path through a hasMany or many-to-many, such as `items.order.customer.name`, cannot be used, as it
  leads to no single target.
- **A column whose name has a `.` in it, as with `#[serde(rename = "owner.number")]`, cannot be given.** It is read
  as the column `number` of the association `owner`: if there is one, the rows are ordered by that column, without
  an error. Pass the column to the typed `order_by`, or give it a name without a `.`. The same goes for
  `filter_path`, with `filter` as the typed one.
- As with `order_by_related`, no row is dropped. A row is also ordered as NULL if a target on the way does not
  exist or cannot be read.
- A name that does not exist or cannot be used, an association that this user cannot use and a column that this
  user cannot see are the same error, `UnknownPath`: the order of the rows would tell the values of the hidden
  column. A column with only `#[serde(skip_serializing)]` can be ordered by, so use `hidden` for one whose values
  must not be known.
- **Keep the list of the names to choose from in the application.** A path takes up to 10 associations, and the
  database looks up more targets with each one.

### Filtering with "or", and by columns chosen by name

To join whether there are rows of an association with "and" and "or", such as the orders without an item or of a
certain customer, build a `PathFilter` and give it to `filter_path`. It takes the names of the associations and
the columns, as `order_by_path` does. Here, `name` is the `String` that the page sent:

```rust
use sea_orm::ExprTrait;

let filter = PathFilter::any()
    .column("customer.name", move |column| column.eq(name.as_str()))
    .doesnt_have("items", PathFilter::all())
    .has(
        "items",
        PathFilter::all()
            .column("name", |column| column.eq("Pen"))
            .column("seq", |column| column.gt(1)),
    );
let rows = orders.find().filter_path(filter).all().await?;
```

These are the orders whose customer has the name, those without an item, and those with "Pen" as their second item
or a later one.

- `PathFilter::all()` joins with "and", `PathFilter::any()` with "or". Without a condition, `all` keeps every row and
  `any` none. `nest` puts one in another. The `filter`, the `has` and a second `filter_path` of the query must be
  met as well.
- **Put the conditions on one item in one `has`.** `.column("items.name", ..).column("items.seq", ..)` side by side
  mean "has a Pen" and "has a second item", which two different items can meet.
- A row without a target does not meet a condition on it, not even `is_null`. To keep such rows too, add a
  `doesnt_have` to an `any`.
- As with `has`, only the targets that the user can read count. An order whose items the user cannot see meets
  `doesnt_have`.
- A name that does not exist, an association that this user cannot use and a column that this user cannot see are
  the same error, `UnknownPath`: the rows found would tell the values of the hidden column. A column with only
  `#[serde(skip_serializing)]` can be filtered by, so use `hidden` for one whose values must not be known.
- Convert a value to the type of the column first. With another type, PostgreSQL returns a `Db` error, and MySQL can
  find other rows without one: the number 0 equals the text `"abc"`. For a column that is an `ENUM` in the database,
  write `column.eq(ActiveEnum::as_enum(&State::Signed))`, with `sea_orm::ActiveEnum`. `State::Signed.as_enum()` is
  the method of `ExprTrait` with that name and does not compile.
- **To find the rows without a value, use `is_null()`.** Unlike in the typed `filter`, `column.eq(None)` and
  `column.ne(None)` meet no row, without an error.
- **Keep the list of the names to choose from in the application.** Up to 10 associations can follow each other,
  counted through nested `has`. cakedome does not stop a slow search within that.
- **Limit how many conditions a user may add as well.** MySQL can be slow in a search with seven or more conditions on
  associations side by side in an `all`. From there on, each further one can take ten times as long, as with a
  many-to-many, so that a search with about ten may never end. Those on one item belong in one `has`, which avoids it.
  Set `max_execution_time` of MySQL too, which ends a search that takes too long with a `Db` error.
- A search takes at most 100 conditions, and one with more is the error `TooManyConditions`, as it could overflow the
  stack and end the process. Each `column`, `has`, `doesnt_have` and `nest` counts as one, those inside another too,
  and so do those of every `filter_path` of the query. A `filter_path` without a condition counts as one. To look for
  one of many values, use one `column` with `is_in`. On SQLite, fewer than 100 can be a `Db` error when associations
  are nested several levels deep, as SQLite limits the depth of an expression.

### Reading many rows in parts

`chunk_by_id` reads a large table a part at a time, such as for an export or a batch. It goes by the
primary key, so no row is skipped or read twice when rows are deleted on the way:

```rust
let mut chunks = orders.find().contain(OrdersDome::ITEMS).chunk_by_id(500)?;
while let Some(page) = chunks.next_page().await? {
    for order in &page {
        // ...
    }
}
```

An `order_by`, `limit` or `offset` of your own is a `Usage` error with it.

### Sums, groups and a part of the columns

Write what `Find` does not do with SeaORM. `into_select` returns the `Select` of SeaORM, narrowed to the
visible rows. The number of orders per customer, and two columns only for a list of choices:

```rust
let per_customer: Vec<(i64, i64)> = orders
    .find()
    .into_select()
    .await?
    .select_only()
    .column(orders::Column::CustomerId)
    .column_as(orders::Column::Id.count(), "orders")
    .group_by(orders::Column::CustomerId)
    .into_tuple()
    .all(&ctx.conn())
    .await?;

#[derive(Debug, DerivePartialModel)]
#[sea_orm(entity = "orders::Entity")]
struct Choice {
    id: i64,
    title: String,
}

let choices: Vec<Choice> = orders
    .find()
    .into_select()
    .await?
    .order_by_asc(orders::Column::Title)
    .into_partial_model()
    .all(&ctx.conn())
    .await?;
```

`into_select` checks `can(View)` and adds `row_access(View)`, the soft delete, `before_find` and the conditions of
the `Find`, such as `filter`, `has` and `only_deleted`. A `filter` you add later cannot widen them. The order,
`limit`, `offset` and lock are left out: write them on the `Select`. From there on it is a query of SeaORM:

- **The rows of a table you `join` are not narrowed by its Dome**, so the name of a customer the user cannot see
  could be read. Add the `scope(Action::View)` of that Dome:

  ```rust
  let to_customer: RelationDef = orders::Entity::belongs_to(customers::Entity)
      .from(orders::Column::CustomerId)
      .to(customers::Column::Id)
      .into();
  let visible = ctx.repo::<CustomersDome>().scope(Action::View).await?;
  let titles_and_names: Vec<(String, String)> = orders
      .find()
      .into_select()
      .await?
      .join(JoinType::InnerJoin, to_customer)
      .filter(visible)
      .select_only()
      .column(orders::Column::Title)
      .column(customers::Column::Name)
      .into_tuple()
      .all(&ctx.conn())
      .await?;
  ```

- **`scope` does not narrow a table joined under another name.** Its condition names the columns of the table
  under its own name. Where a table is joined to itself, as employees to their bosses, it narrows only the
  employees, and the name of a boss the user cannot see could be read. Get the primary keys of the visible rows
  with `subquery`, and narrow the other name by them:

  ```rust
  use sea_orm::sea_query::{Expr, ExprTrait};

  let to_boss: RelationDef = employees::Entity::belongs_to(employees::Entity)
      .from(employees::Column::BossId)
      .to(employees::Column::Id)
      .into();
  let staff = ctx.repo::<EmployeesDome>();
  let visible = staff.find().subquery(employees::Column::Id).await?;
  let names_and_bosses: Vec<(String, String)> = staff
      .find()
      .into_select()
      .await?
      .join_as(JoinType::InnerJoin, to_boss, "boss")
      .filter(Expr::col(("boss", employees::Column::Id)).in_subquery(visible))
      .select_only()
      .column(employees::Column::Name)
      .column_as(Expr::col(("boss", employees::Column::Name)), "boss_name")
      .into_tuple()
      .all(&ctx.conn())
      .await?;
  ```

- The permissions of the columns (`column_access`) do not apply, as for the rows that `all` returns.
- **The type of the `sum` of integers depends on the database and the column.** On MySQL, and for a `BIGINT` column of PostgreSQL,
  it is a decimal: read it as a `Decimal`. On SQLite, and for a `SMALLINT` or `INT` column of PostgreSQL, it is an integer: read
  it as an `i64`, as a `Decimal` does not work. With `cast_as("BIGINT")` (`"SIGNED"` on MySQL) it is an `i64` everywhere. It is NULL
  without a row, so read it as an `Option`.

### Deleted rows

To show the deleted rows, such as in a trash page:

```rust
let trash = orders.find().only_deleted().all().await?; // only the deleted ones
let all = orders.find().with_deleted().all().await?; // the deleted ones too
```

Both keep `can(View)`, `row_access(View)` and `before_find`, and only affect the rows of this table: the
rows you `contain`, count or filter by still leave out their own deleted ones. The JSON of a row has the
soft-delete flag like any other column, which tells the deleted rows; `hidden` leaves it out. On a table
without soft delete both are an error when the query runs. To put a row back, see `restore` in
[section 9](#9-deleting-and-restoring).

### A default set of associations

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

### Associations chosen by name

On a page where the user chooses what a list shows, give the names of the associations to
`contain_path`. Join the name of an association of an association with a `.`. Here, `chosen` is the
`Vec<String>` that the page sent:

```rust
/// The associations that this list offers.
const CHOICES: [&str; 3] = ["customer", "items", "items.product"];

let mut listed = orders.find();
for path in chosen.iter().filter(|path| CHOICES.contains(&path.as_str())) {
    listed = listed.contain_path(path);
}
let rows = listed.all().await?;
```

- `related` and `to_json` give what was read, as after `contain`.
- Paths that overlap, such as `items` and `items.product`, are read once, also when they overlap with
  `contain_default`. A path that starts with an association of a `contain` is a `Usage` error: use one of the
  two for it.
- A name that does not exist and an association that this user cannot use are the same error, `UnknownPath`.
  `contain` returns `Forbidden` for the second, but a user who chooses the name would learn from it that the
  association exists.
- **Keep the list of the names to choose from in the application.** A path takes up to 10 associations, and more are
  `UnknownPath`. Without a list, a user can still choose associations that refer to each other, such as
  `items.order.items.order`, and use up the memory: every parent has its own copy of the rows, so each name
  multiplies them.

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

`insert(am)` adds a row, also one whose primary key you set. If the key is a string or has several
columns and is already in use, it is a `unique` error. `update(id, changes)` changes an existing row. Leave the primary key in `changes` unset
or supply the same key: a different one is `ManagedColumn`. A missing or out-of-scope row is `NotFound`.
Neither turns into the other, so an add never overwrites a row.

Both check the permissions, run `before_save`, then `validate`, unique and reference checks on the values
they will write, and `after_save`, and set `created`, `modified` and the soft-delete flag. A `created` or
`modified` that you give is saved instead of the current time, as when you import old rows, cut to
microseconds. The flag of a deleted row is `ManagedColumn`; that of a row in use (true for `is_active`) changes
nothing, so you can insert a copy of a row you read. Set the primary key, `created` and `modified` of the copy to
`NotSet`, or it keeps the times of the first row. Errors are `RepoError`: `Validation(errors)`, `Forbidden`,
`NotFound`, `Duplicate` and so on ([Errors](#errors)).

**An update writes only the values that differ from the current row**, whether it is `update`,
`update_if` or an association operation. It checks every column you set against the column access, also
one equal to the current row, and then leaves out the equal ones. If none differ, nothing more runs:
no `before_save`, validation, UPDATE, `after_save` or observer, and `modified` stays. To move only the
update time, call `touch(id)`.

### Associations of a row

`insert` and `update` write only the row itself. Children, join rows and a belongsTo foreign key
are written by operations the application calls. To keep or undo what they write as one, call them on
the Repo of a transaction:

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

If a `?` returns early, the transaction is dropped and every operation in it is rolled back. Without a
transaction, an operation that fails partway leaves the rows it has written
([section 8](#8-transactions-and-locks)).

When the join table has columns of its own, such as an order or a role, `attach_with` and `sync_with` take
their values along with the id of the target:

```rust
let seq_5 = setting_order_tags::ActiveModel {
    seq: Set(5),
    ..Default::default()
};
tags.attach_with(vec![(tag.id, seq_5)]).await?;
```

A target that is linked already changes only in the columns given. `attach_with` keeps the targets that are
not given and `sync_with` detaches them; that is the only difference.

| Kind | Handle | Operations |
|---|---|---|
| belongsTo | `belongs_to(A, id)` | `select(target)`, `clear()` |
| hasOne | `has_one(A, id)` | `insert(am)`, `update(changes)`, `delete()`, `nullify()` |
| hasMany | `has_many(A, id)` | `insert(am)`, `update(id, changes)`, `delete(id)`, `delete_all()`, `nullify(id)` |
| many-to-many | `belongs_to_many(A, id)` | `attach(ids)`, `detach(ids)`, `detach_all()`, `sync(ids)`, `attach_with(pairs)`, `sync_with(pairs)`, `update_join(target, changes)` |

- Rows an operation does not name are kept. A child is deleted only by `delete` or `delete_all`.
  `sync` deletes join rows only; the tags themselves are kept.
- An operation on children or join rows needs only the parent's View: `can(View)` and the parent
  within `row_access(View)`, otherwise `Forbidden` or `NotFound`. The parent is only read, neither
  written nor locked: its Edit, its save hooks and its `modified` are not involved. To change the
  parent as well, call `update`, `update_if` or `touch` on it in the same transaction.
- A rule such as "no items on a confirmed order" belongs to the application: check the order in
  the item Dome's `before_save`, or in your service, since the order's hooks do not run.
- cakedome sets the child's foreign key and the join row's two keys from the parent. You may set
  them to the same values; another one is `ManagedColumn`. A child of another parent is `NotFound`, and a target that cannot be
  selected is `invalid_ref`. A `before_save` of the child or join Dome may still change those keys;
  the row is then validated and saved with its values.
- **Declare a belongsTo on a foreign key that the database can choose.** If the key of a child or a join row is a
  generated column, a change of the column it is computed from can move the row to another parent, or make the key NULL,
  also in an operation of the association with the first parent. So can a delete, if the key is computed from the soft delete
  flag. The same goes for a new row whose key a `before_save` sets back to `NotSet`: a default, a generated column or
  AUTO_INCREMENT then chooses the parent. This is no error by itself. With a belongsTo on the column, the save is
  `invalid_ref` if the user cannot view the row that the key refers to: the check comes after the write, so roll back the
  transaction. Without one nothing is checked.
- A trigger of the database that replaces a foreign key as it is saved is not supported. An association operation and a plain
  save succeed without a check that the new value refers to the row you gave, or to one that the user can view. If you write
  such a trigger, make sure in it that the key does not refer to a deleted row.
- In an association with a `binding_key` or `target_binding_key`, an operation reads the value of that column once, when it
  begins. Do not give the value to another row in a hook that runs in the operation, nor soft-delete the row and add one with
  the same value there: the operation succeeds, and the row it wrote refers to that other row instead of the one whose id you
  gave. Do so before or after the operation.
- To keep rows from being moved to another parent, make the foreign key `read_only` in the
  `column_access` of the child or join Dome. `insert`, `attach` and `sync` still set it, while
  `nullify` is `Forbidden`, like `select` and `clear` of a belongsTo. If the foreign key is a generated column, make the
  columns it is computed from `read_only`: whoever may write those can move the row.
- Each child and join row is written through its own Repo, with the permissions, column access,
  validation, hooks and observers of its Dome.
- belongsTo `select` and `clear` update the row holding the foreign key, with its Edit permission
  and column access, like `update`. The target row is not changed.
- `nullify` keeps the child and sets its foreign key to NULL. If the column is not nullable, or its
  Rust type takes no NULL, such as an `i64` that is not an `Option`, it is a `required` error; the child is not
  deleted instead.
- `delete_all`, `detach_all`, `sync` and `sync_with` need every row of the parent to be visible to the user
  (`Forbidden` otherwise, before anything is changed). `detach_all` also detaches join rows whose
  target is soft-deleted or missing. They act on the rows of the start: a row a hook of an earlier
  row moved away is a `Usage` error and one it deleted is `NotFound`, while rows a hook adds are kept.
- Every operation of a hasOne is `Forbidden` if the user cannot see the current row of the parent, unlike
  the hasMany operations on one row, which are `NotFound` for a hidden child. Without a current row,
  `update`, `delete` and `nullify` are `NotFound`.
- An id passed twice to `attach`, `detach` or `sync` counts once. In `attach_with` and `sync_with` it is not
  known which of the values to take: the later positions are a `duplicate` error, and nothing is written.
- `attach`, `sync`, `attach_with` and `sync_with` check the ids before they write anything. When the validation then
  refuses a row, the rows after it are still written, so that the error names every row that was refused. Any other
  error ends the operation at that row. Without a transaction, what was written stays.
- `attach_with` and `sync_with` add rows with the Add permission of the join Dome and change rows with its
  Edit. A pair given without a value is not written and needs no Edit. A pair given a value whose target
  the user cannot see is `invalid_ref`.
- In a many-to-many with a `target_binding_key`, `attach`, `sync`, `attach_with` and `sync_with` always refuse a
  target that the user cannot see as `invalid_ref`, also when its pair exists and no value is given. Any other
  answer would tell the user its value of that column.
- `attach` and `sync`, like `attach_with` and `sync_with`, check together, before they write any join
  row, that the targets can be selected. If the join Dome has a belongsTo to the parent, they check the
  parent too, once before they add the first pair (in `sync`, after the pairs to remove are gone). When a
  hook of a join row then soft-deletes the parent or a target, or takes it out of the user's view, the
  other pairs are still added. Do that after the operation. To have each pair checked, `insert` the rows one by one with
  the Repo of a join Dome that has a belongsTo to both. There is an exception for the targets: if the
  `target_binding_key` is no column of the target's primary key and the join Dome has a belongsTo to the target, the
  target is checked again when the row is added, and is `invalid_ref`.
- With a soft delete on the join table, the row of a detached pair is still there. If the pair is the primary key,
  as in `post_tags(post_id, tag_id)`, another `attach` or `sync` of it is a `unique` error. Bring the row back with
  `restore((post_id, tag_id))` of the join table's Repo ([section 9](#restoring-a-row)).
- Errors of a single row (`insert`, `update`, `update_join`) are a `Validation` keyed by column
  name. `attach`, `sync`, `attach_with` and `sync_with` return the errors of their inputs as
  `RepoError::IndexedValidation`, with the position in the ids passed (in `attach` and `sync`, the first
  one of a repeated id) and, for a join row, the column; a form builds names such as
  `tags.1._joinData.note` from them. An error of the whole association stays a `Validation` keyed by the
  association name.
- To change the order of children, update their order column yourself; the declared
  `order_column` is still used as the default order when reading.

### Writing many rows at once

Changing many rows with one statement is also written with SeaORM. `scope(action)` returns the condition of the rows
the user may do it to. This moves the items of an order from the second on down by one:

```rust
use sea_orm::sea_query::{Expr, ExprTrait};

let editable = ctx.repo::<OrderItemsDome>().scope(Action::Edit).await?;
let moved = order_items::Entity::update_many()
    .col_expr(
        order_items::Column::Seq,
        Expr::col(order_items::Column::Seq).add(1),
    )
    .filter(editable)
    .filter(order_items::Column::OrderId.eq(order.id))
    .filter(order_items::Column::Seq.gte(2))
    .exec(&ctx.conn())
    .await?; // moved.rows_affected
```

Add 1 to a stock or a number of views in this way too. If you read the row, add 1 and call `update`, one of two changes
at the same time is lost.

`scope` checks `can(action)` (`Forbidden`) and returns the `row_access` of the action, the soft delete and `before_find`.
Rows to add do not exist yet and have no condition, so only ask `can` (`scope(Action::Add)` is `Usage`):

```rust
if !ctx.repo::<OrderItemsDome>().can(Action::Add).await? {
    return Err(RepoError::Forbidden);
}
order_items::Entity::insert_many(rows)
    .exec_without_returning(&ctx.conn())
    .await?;
```

SeaORM writes the rows, so the following does not happen. Where you need it, call `update` or `delete` for each row.

- No hook, `validate`, check of references and `unique` groups or observer runs.
- The creation and update times, the values of `default` and the soft-delete flag are not set. Set them yourself.
- **`delete_many` deletes the rows for good, also in a table with soft delete.** To delete them softly, change the flag
  with `update_many`.
- The permissions of the columns (`column_access`) do not apply.
- On MySQL, a `row_access` or `before_find` with a subquery on the table being written is a `Db` error (1093).

### Errors

| `RepoError` | What happened | Usual response |
|---|---|---|
| `Validation`, `IndexedValidation` | The input is refused | 422 with the errors |
| `Forbidden` | The user may not do this | 403 |
| `NotFound` | The row is missing, deleted or out of the user's reach | 404 |
| `UnknownPath` | An association or a column chosen by name does not exist, or this user cannot use it | 400 |
| `TooManyConditions` | The `filter_path` of a search have more than 100 conditions together | 400 |
| `Conflict`, `Duplicate`, `Restricted` | The condition of `update_if` is false, a unique index refuses the value, or the row is still in use | 409 |
| `App` | An error of your own, returned by a hook | up to you |
| `Db` | The database refused a statement or cannot be reached | 500 |
| `Usage`, `NotRegistered`, `ManagedColumn`, `BeforeFindReentered` | A mistake in the application, such as an association contained twice, a declaration that is not registered or a permission method that reads its own Dome. No input of a user causes it, unless the names to choose for `contain_path` include an association of a `contain`. Also `Usage`: another connection moved a row away during an association operation | 500, and fix the code |

`RepoError` can grow, so end a `match` with a `_` arm.

Do not show the user the text of an error that becomes a 500. That of `Db` comes from the database and can name
tables, columns and constraints, and may contain values. Log it, and return a text of your own:

```rust
let saved = orders.insert(am).await;
if let Err(RepoError::Db(error)) = &saved {
    tracing::error!(%error, "could not save the order"); // the user sees only "could not be saved"
}
```

When a hook fails for a reason of its own, return it with `RepoError::app`. It ends the save like any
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

## 8. Transactions and locks

`ctx.begin()` returns a `Transaction`, which is used like the `Context` it was begun from:

```rust
let tx = ctx.begin().await?;
tx.repo::<OrdersDome>().update(order.id, changes).await?;
tx.repo::<OrderItemsDome>().delete(item.id).await?;
tx.commit().await?;
```

Saves, deletes, `touch` and association operations run in the transaction they are called on. `commit`
keeps what they wrote, with what their hooks and observers wrote through the `Context` they receive.
`rollback`, or dropping the `Transaction`, undoes all of it.

**cakedome begins no transaction on its own.** Outside one, each statement takes effect at once, and what
was written before an error stays. Begin one

- when several operations belong together, such as an order and its items;
- for an operation on several rows, such as `sync` or `delete_all`, which can fail in the middle;
- for a save whose hooks or observers write other rows, lock a row, or can fail after the write;
- for a save of a table in which the database sets a foreign key that has a belongsTo.

A row that is refused by a permission, by the validation or for a foreign key that the user sent is not written
either way: these checks come before the write. Only two checks of a save come after it: whether the user can select
the target of a foreign key that the database filled in, and whether the row was saved under the key it was given.
A value that the database rounded and that cannot be read back is a `Db` error after the write too.

What a transaction can still do after an error depends on the error:

| In the transaction | Afterwards |
|---|---|
| A statement failed, also one of a read, of a hook, through `ctx.conn()`, or refused by an index or a constraint | Only `rollback`. Every later read, write and `commit` is an error (`Db`) |
| An operation was cancelled while a statement ran | The same |
| A row written through `ctx.repo` cannot be read back, such as a time that the database rounded to `24:00:00` | The same |
| A write was refused without that: a validation error, `Forbidden`, `NotFound`, `Conflict`, an `Err` of a hook | It goes on, and can be committed |

A hook that ignores a failed statement does not change this: in a transaction, its save fails too.
**Roll back after any error unless you know what was written.** The error does not tell whether a hook had
written another row, or whether the row itself was refused only after its write. Usually `?` is all it takes,
since it drops the transaction. After a deadlock, run the transaction again from its start.

When SeaORM writes a row through `ctx.conn()` and cannot read it back, cakedome does not see it, and `commit`
succeeds. The row then stays, and every list with it fails. Do not ignore the error of SeaORM: return it with `?`,
also from a hook to its caller, or give it to `finish`:

```rust
let tx = ctx.begin().await?;
let result = order.insert(&tx.conn()).await;
let order = tx.finish(result).await?; // commits an Ok, rolls back an Err
```

To skip the rows that the validation refuses, and save the others. This is for a table whose hooks write no
other row, with no error from `after_save` or an observer, and without a belongsTo on a foreign key that the
database sets. Otherwise something of a refused row can be left:

```rust
let tx = ctx.begin().await?;
let mut skipped = Vec::new();
for name in names {
    let customer = customers::ActiveModel {
        name: Set(name),
        ..Default::default()
    };
    match tx.repo::<CustomersDome>().insert(customer).await {
        Ok(_) => {}
        Err(RepoError::Validation(errors)) => skipped.push(errors),
        Err(error) => return Err(error),
    }
}
tx.commit().await?;
```

Transactions do not nest: `begin` inside one is an error and changes nothing. So do not call it in a hook, which
would fail when the application has begun a transaction. To undo only a part, use one transaction after another.

Operations on one transaction may overlap, as with `tokio::join!`, but a write runs alone, with its hooks, and the other
writes and statements wait for it. Of a read, only the SQL waits: its `can`, `row_access` and `before_find` can run
before the save has ended. Await the save first if the read depends on it. If a statement fails in a write, those
that wait fail too. One that is cancelled while it still waits has done
nothing, and the transaction can go on. Await all of them to their end, as `join!` does, or drop them: one that you keep
without awaiting it, such as a `&mut` future that `select!` leaves unfinished, can have its turn, and the next operation then
waits forever. In a hook, read and save through the `Context` it receives: one on the `Transaction` itself waits
for the save that runs the hook.

Do not run `BEGIN`, `COMMIT`, `ROLLBACK` or, on MySQL, DDL through `ctx.conn()`. cakedome cannot
tell that they ended the transaction, and what follows runs outside it.

### Refusing a save that is out of date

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
again in the `WHERE` of the UPDATE. A false condition is `Conflict` and the row is not written. The first
check refuses a save that is already out of date before any hook or validation runs. `before_save` has
run only if the condition stops holding between the two checks: another connection wrote the row, or
your own hook did. What the hook wrote then stays unless you roll back. `update` checks no condition.

What it protects depends on the condition:

- **To not overwrite the save of someone else**, use a value that every save changes: a version column
  (`Column::Version.eq(read)`, with the next version set in `changes`) or the `modified` value read from the
  database. Of two saves that read the same value, one is a `Conflict`. If no column of the row
  changes, `update_if` checks the condition but writes nothing, and does not hold back a save at the same
  time. When only the items change, use the steps below. Use `modified` only if its column keeps
  microseconds. In a column of whole seconds (`TIMESTAMPTZ(0)` on PostgreSQL, `DATETIME` on MySQL) it does not
  change between two saves in the same second, and the later one overwrites. To be sure, use a version column, and
  increase it wherever the row is changed.
- **A business rule** such as `Column::Status.eq("draft")` only keeps the row from changing once the
  rule no longer holds. Two saves that both leave it a draft both succeed, and the later one overwrites.

Join several with `Condition::all()`.

**When only the items change**, lock the order first and compare the `modified` of the locked row. Then
`touch` the order to move `modified`. With only `update_if` and a `touch` after it, two users who read the
same `modified` both succeed, and the later one overwrites. In a column of whole seconds, `touch` can leave
`modified` as it was, so these steps do not help either: use a version column.

```rust
let tx = ctx.begin().await?;
let in_tx = tx.repo::<OrdersDome>();
let current = in_tx
    .find()
    .filter(orders::Column::Id.eq(order_id))
    .lock_exclusive()
    .first()
    .await?
    .ok_or(RepoError::NotFound)?;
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

### Locking rows

**cakedome locks no row on its own; lock where you need it.** It reads the row within `row_access`,
runs your hooks and writes the row by its primary key. Another connection can change the row in
between. Where that matters, read the row with `find().lock_exclusive()` (`SELECT … FOR
UPDATE`) first in the transaction. Others then wait with their changes until it ends:

```rust
let tx = ctx.begin().await?;
let in_tx = tx.repo::<OrdersDome>();
in_tx
    .find()
    .filter(orders::Column::Id.eq(order.id))
    .lock_exclusive()
    .first()
    .await?
    .ok_or(RepoError::NotFound)?; // nothing was locked
in_tx.update(order.id, changes).await?;
tx.commit().await?;
```

Or lock it in a hook, and the rule holds for every save that is called in a transaction. The `ctx` of a hook is
in that transaction, so the lock lasts until it ends. Outside one, it ends before the row is written:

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
    let current = ctx
        .repo::<OrdersDome>()
        .find()
        .filter(orders::Column::Id.eq(before.id))
        .lock_exclusive()
        .first()
        .await?;
    match current {
        Some(order) if !order.title.starts_with("closed") => Ok(()),
        _ => Err(RepoError::Forbidden),
    }
}
```

- Decide on the row read here. The `before` of the hook was read earlier, without the lock.
- `find` applies `can(View)` and `row_access(View)`. A row the user cannot see is not returned, and
  need not be locked, although `row_access(Edit)` may still let the user update it: **always check that the
  row came back**. To lock rows the user cannot see, query through `ctx.conn()`.
- PostgreSQL refuses the lock unless the database role has the `UPDATE` privilege on at least one
  column of the table.
- Rows that are not returned can be locked too, and a save of them waits until this transaction ends. When you know
  the row, filter by its primary key.
  - PostgreSQL also locks the rows that `offset` skips.
  - MySQL locks the rows it reads to find the result. Without an index for the order, these are also the rows
    that `limit` and `offset` leave out. In REPEATABLE READ, the default of MySQL, `offset` locks the rows it skips
    also with an index. Without an index for the conditions, the rows that a condition leaves out, such as that of
    `row_access`, are then locked too.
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
- a save can be `invalid_ref` on a foreign key that the user did not send, if the other transaction has just changed that key
  to a row the user cannot view. Roll back, read the row again and repeat the save;
- a save goes through although the target of its foreign key, or the parent of the association, has left the user's
  `row_access` after it was checked. Lock that row first to prevent it;
- a child or a join row that the other transaction has just moved to another parent is still updated by an operation of the
  association with the first one, and stays with the new parent. Lock the row first to prevent it;
- a child can be added after `before_delete` counted them, and a parent can be soft-deleted while a
  child is added to it. A foreign key constraint stops only physical deletes;
- two `sync` calls on the same parent can mix their results.

To put such transactions in order, lock the parent in each of them, as its first read. On MySQL,

- an operation in a transaction that has already read something sees the rows as they were at that
  first read, unless the transaction is READ COMMITTED ([Setup](#1-setup));
- with a foreign key constraint, two transactions that each add a child and then update the same
  parent end in a deadlock, unless they lock the parent first.

### Notes for each database

To read several things as of one point in time, such as orders and the counts of their items, begin
with an isolation level. It is an error inside a transaction and on SQLite:

```rust
let tx = ctx.begin_with(sea_orm::IsolationLevel::RepeatableRead).await?;
let rows = tx.repo::<OrdersDome>().find().with_count(OrdersDome::ITEMS).all().await?;
tx.commit().await?;
```

On MySQL, drop a transaction after one of its operations was cancelled partway (its future was
dropped, as `tokio::time::timeout` and `select!` do) instead of awaiting `rollback`. sqlx-mysql
(seen with 0.9.1) can lose track of the connection when a statement is cancelled, and the rollback
may then never return. A `begin` can be cancelled on Tokio. On another async runtime, always await it to its
end: otherwise a later save of someone else can be lost.

On SQLite, a write waits for another connection to finish writing (up to the busy timeout, 5 seconds by
default). A transaction from `begin` takes the write lock only at its first write. If it has read something by
then and another connection has written since, it fails at once with `database is locked`. A save reads before it
writes, so begin a transaction that saves with `begin_immediate`:

```rust
let tx = ctx.begin_immediate().await?;
let current = tx.repo::<OrdersDome>().get(order.id).await?;
// decide from `current`, then save through `tx`
tx.commit().await?;
```

On PostgreSQL and MySQL it is the same as `begin`. While a transaction holds the
lock, write through its own `Context`, also in hooks: a write on another connection waits for it.

## 9. Deleting and restoring

| Method | `SoftDelete` | `HardDelete` |
|---|---|---|
| `delete(id)` | flags the row as deleted | deletes the row |
| `purge(id)` | deletes the row (also when already soft-deleted) | deletes the row |
| `restore(id)` | flags a deleted row as in use again | is an error |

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
happen, lock the order first ([section 8](#locking-rows)), both before this delete and wherever items are
added.

To delete a parent with its children, release them first in the same transaction. **This does not work for the `purge` of a
parent that is soft-deleted already**, for which the association operations are `NotFound`: read its children through their own
Repo by the foreign key, and remove them one by one. If their table soft-deletes, read them with `with_deleted()` and use
`purge`: a `delete` leaves their rows in the table, and is `NotFound` for one that is deleted already.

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

### Restoring a row

`restore(id)` puts a soft-deleted row back and returns it:

```rust
let restored = orders.restore(order.id).await?;
```

- It needs the same permissions as `delete`: whoever may delete an order may bring it back. A row that is
  not deleted is `NotFound`. Of two restores at the same time one succeeds and the other is `NotFound`,
  as with `delete`.
- Where the primary key of a hasOne row is also its foreign key, or the primary key has several columns as in
  `post_tags(post_id, tag_id)`, bring the deleted row back with `restore`. The key is still taken, so `insert` cannot add another one.
- If another row took a value of a `unique` group in the meantime, such as the code of the order, it is a
  `Validation` error with the code `unique`, and the row stays deleted.
- It runs `before_restore` and `after_restore`, not the hooks of a save, `validate` or the check of the
  rows it refers to: no other column changes. Only a foreign key that is a generated column and changes with the restore
  is checked. If `after_delete` returned the stock of an order, take it
  again in `after_restore`.
- It does not restore the children, as `delete` does not delete them. Do so in the same transaction if
  the application deleted them together. `delete` leaves no mark of which ones went with the parent, so
  keep one if some were deleted before.

## 10. Saving request data

`patch` turns the columns and values of one row, a `serde_json::Map`, into an ActiveModel with the
first-stage validation. The `Deserialize` of the Model reads the values ([section 3](#the-json-of-a-column)).
It saves nothing: pass the result to `insert` for a new row and to `update`
for an edit:

```rust
let mut columns = Map::new();
columns.insert("title".into(), json!("Third"));
let am = orders.patch(Some(order.id), &columns).await?; // set or change columns of `am` as needed
let saved = orders.update(order.id, am).await?;
```

`None` adds a row and `Some(id)` edits one. On an edit the key is not among the columns (`patch` sets
it in `am`). An add takes the key only if it is a string or has several columns. An omitted column is kept and a `null` sets NULL.

To save only if the row is unchanged, pass a condition to `update_if`. A false one returns `Conflict`
without reading the row again:

```rust
let am = orders.patch(Some(order.id), &columns).await?;
let saved = orders
    .update_if(order.id, am, orders::Column::Modified.eq(read_at))
    .await?;
```

**Every key is the name of a column in JSON.** Whatever a value looks like, `patch` never takes it as an
association or an option. Take the request apart before the call: pass the columns of the row, turn a
time of the last read into the condition of `update_if`, and save associations with the operations
of [section 7](#7-writing), after the row and in the same transaction if they belong together. The
name of an association or of no column is an `unknown` field error, and `modified` is `read_only`, so
nothing the client sends is dropped silently.

Dates and times outside the years 1 to 9999 (in UTC), the leap second `23:59:60`, a NaN or infinite number, as a
`deserialize_with` can make from a string, and strings or JSON with a NUL character are a `type` error, since not every database can store them. So is a time that a `TIMESTAMP` of MySQL
does not hold ([section 1](#column-types)), and a decimal with more digits than the Rust type `Decimal` holds
(about 28), which is not rounded. Only a `Decimal` inside your own type in a JSON column is rounded, by serde: use a
`String` there if every digit counts. In a JSON column so are arrays and objects nested more than 100 levels deep,
the most that MySQL stores. A `Vec` of your own type is one
level itself. An object with the key `$serde_json::private::RawValue` or `$serde_json::private::Number` is a `type`
error too: serde_json uses these names itself, and may not read the object back from the database. A value that your
own type does not read back from what it writes, such as one that
`skip_serializing_if` leaves out of a field without a `default`, is a `type` error too. In two cases SeaORM
panics instead: on a value that the type reads but cannot write, such as an enum variant with
`skip_serializing`, and in a `Vec` of the type if the column has a `deserialize_with` or the `Vec` is in a type
with `DeriveValueType`. Put the `Vec` in a type with `FromJsonQueryResult` there. A type that reads back another value without an
error is not found: a `bool` with `default = "yes"` and `skip_serializing_if = "is_false"` turns a `false` into `true`.
Leave out only the value that the `default` gives. Values you set in Rust are not
checked for this. `patch` checks what this section and [section 1](#column-types) say, and no more: a value that the
database refuses for another reason passes `patch`, and the save is a `Db` error.

An empty string is saved as it is, also in a column that allows NULL, and `required` means a missing
value or null. Refuse an empty title in `validate`, as `OrdersDome` does ([section 3](#3-domes)). If a
form sends an empty string for a blank field that has to be NULL, turn it into null before you call
`patch`. Examples are an optional email in a `unique` group, and the choice of "none" for an optional
foreign key: an empty string is `invalid_ref` for a string key and `type` for any other. In an enum it
is `invalid_choice`.

A string longer than the length in the entity is a `max_length` error; a `String` without one is not checked
([section 1](#column-types)). For a `Text` column that is 65,535 bytes on
MySQL, and there is no limit on PostgreSQL and SQLite. For the longer types of MySQL, write the type in
the entity, as sea-orm-cli does: `#[sea_orm(column_type = "custom(\"MEDIUMTEXT\")")]`, or `LONGTEXT` or
`TINYTEXT`. Their limit is that of the type.

The other types are checked like this:

- Decimals: more digits than in the entity are a `decimal_places` or `max_digits` error, and nothing is
  rounded. Zeros at the end do not count. A JSON number with a fraction is exact up to 15 digits, as the app that reads the
  JSON makes an `f64` of it. A longer one can change before `patch` gets it, without an error, and so can an integer over
  `u64::MAX` (18446744073709551615) or under `i64::MIN`: send it as a string, the form in which `to_json` returns a
  `Decimal`.
- Times and datetimes are cut to microseconds.
- Bytes: more than the length in the entity are a `max_length` error, whose `params` have `"unit": "bytes"`. A
  `BLOB` takes 65,535 bytes on MySQL, and a `custom("TINYBLOB")`, `custom("MEDIUMBLOB")` or `custom("LONGBLOB")` the
  limit of its type. sea-orm-cli writes a `BLOB` as `Binary(255)`, so that length counts as a `BLOB` and not as 255
  bytes.
- Enums: one of the names in JSON. Any other value is an `invalid_choice` error with the `choices` in its
  `params`.
- Arrays: one wrong element is the error of the column, with its position as `index` (from 0) in the
  `params`: the first of a wrong type, or else the first over a limit, such as a length.

A value of a wrong type is a `type` error. Its `params` have the message of serde as `detail`, such as
`invalid type: string "3", expected i32`, or that of your own `deserialize_with`.

An add without a column that does not allow NULL is a `required` error, unless the entity has its default in the
database, such as `#[sea_orm(default_value = 0)]`.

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

If the user may write the foreign key, `patch` requires it (unless it may be NULL), and on `insert`
of the association a value other than the parent's is a `ManagedColumn`, which stands for a mistake in the
application. Where the user chooses the parent, save the row with its own Repo,
`ctx.repo::<OrderItemsDome>()`, and declare the belongsTo to the parent on its Dome, so that the save
checks the parent.

A column the user may not write is refused even when the hook would overwrite it:
`read_only` for a read-only column and `unknown` for a hidden one. If the form sends only unchanged
values, the update writes nothing ([section 7](#7-writing)).

`patch` returns a `RepoError`, like `insert`: `Validation(FieldErrors)` for input that is refused.
`FieldErrors` serializes as
`{"title": [{"code": "required", "message": "This field is required"}]}`; errors with values add
`params` (for example `{"max": 50, "unit": "chars"}`).

**A column that no form sets, but your code does**, such as the status of a request. `read_only` in
`column_access` also refuses what the code of the application writes, so the code that approves a request would be
`Forbidden` too. Put `#[serde(skip_deserializing)]` on the column of the Entity instead. `patch` refuses it with
`read_only`, the JSON of the row and the schema still have it, and your code can write it:

```rust
// in the Entity
#[serde(skip_deserializing)]
pub status: String,

// where a request is added
let mut am = requests.patch(None, &columns).await?;
am.status = Set("pending".into());
let request = requests.insert(am).await?;

// where it is approved
let approved = requests::ActiveModel {
    status: Set("approved".into()),
    ..Default::default()
};
let request = requests.update(request.id, approved).await?;
```

This is the same for every user. The type of the column needs a `Default`. `DomeConfig::default` does not take such a
column, so set its first value in your code or in `before_save`. If it depends on the user, write it in
`column_access`, and allow it for a mark that only the code that approves puts on its `Context` with
`with_extension`.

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

## 11. Hooks and observers

| Hook | When |
|---|---|
| `before_find` | Before rows are read: add conditions and ordering |
| `before_save` | After the permission, row, column and condition checks, before validation: change the values to write, or refuse with `Err(RepoError::Forbidden)` |
| `after_save` | After the write, before the observers |
| `before_delete` | After the row is found within `row_access(Delete)`: refuse with `Err(RepoError::Forbidden)`, or `Restricted` when it is still in use |
| `after_delete` | After a delete or purge, before the observers |
| `before_restore` | After the deleted row is found within `row_access(Delete)`: refuse with `Err(RepoError::Forbidden)` |
| `after_restore` | After a restore, before the observers |

`validate` (business rules on every save) is not a hook but runs in the same order. A save first
refuses the soft-delete flag of a deleted row (`ManagedColumn`), whoever the caller is. Then it runs:

1. `can(Add)` or `can(Edit)`.
2. For an update, the current row within `row_access(Edit)`, soft delete and `before_find`
   (`NotFound` otherwise).
3. `column_access` on the columns the caller writes, even if the value is unchanged.
4. The condition of `update_if` (`Conflict`). An update then ends here if every value is equal to the
   current row.
5. `before_save`.
6. For an insert, the key from `new_key` if there is none yet. Then `validate`, reference and unique checks, on the
   values from `before_save` too.
7. The write, with `created` and `modified` set by cakedome. An UPDATE checks the condition of step 4 again. The reference
   of a foreign key that the database filled in is checked right after the write.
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
never from another input column. Changing the primary key of an update or setting the soft-delete
flag of a deleted row is a `ManagedColumn`. A `created` or `modified` value that the caller or the hook sets is written as set.
An update without a column to write runs none of steps 5 to 8. If `before_save` leaves no
column `Set`, as when it puts the row back with `*am = before.clone().into()`, and the table has no `modified`
column, nothing is written and step 8 does not run. With a `modified` column, the update writes the time
and runs step 8. When a save is tried again after
a validation error, `before_save` runs again, so keep it free of side effects outside the
database.

**The hooks of SeaORM.** Do not change values in the `ActiveModelBehavior::before_save` of an entity. It runs
just before the write, so the values it sets pass neither the validation nor the permissions. If it sets the
soft-delete flag back, `delete` succeeds and the row stays. Change values in `Dome::before_save`. cakedome does not call
the `before_delete` and `after_delete` of `ActiveModelBehavior`: refuse the delete of a row in use in `Dome::before_delete`.

**Hooks and association operations.** Saving a row runs only its own hooks. An association
operation runs the hooks and observers of each child or join row it writes, never the parent's.

**After the commit.** cakedome runs no hook after a commit. Send mail and other notifications
from the application after the transaction commits. A failed notification cannot undo
a committed save. Record changes that must roll back with the save, such as an audit trail, in an
observer.

Observers run for every entity's saves and deletes, in the same transaction as the hooks:

```rust
struct AuditLog;

#[async_trait]
impl ChangeObserver for AuditLog {
    fn name(&self) -> &'static str {
        "audit"
    }

    async fn on_change(&self, _ctx: &Context, change: &Change<'_>) -> Result<(), RepoError> {
        tracing::info!(dome = change.dome, id = %change.id, kind = change.kind.as_str());
        Ok(())
    }
}
```

To leave out some entities, look at `change.dome`, the name of the Dome (its table by default), and
return early: `if change.dome == "sessions" { return Ok(()); }`.

`change.kind` is `Add`, `Edit`, `Delete` (also for a purge) or `Restore`. `change.before` and
`change.after` hold the row as JSON, without the `hidden` columns, so that a password does not end up in
the log. An add and a restore have no `before`, and a delete has no `after`. When only a hidden column changes, the two are therefore the same. To record
that change, compare the columns in `after_save`, which gets both rows with every column. Write with SeaORM directly inside an
observer; writing through a Repo would call the observers again.

Hooks and observers run in the transaction the save was called in. A statement that fails in one makes
the save fail there, even if the hook ignores the error. Outside a transaction, the row and what the
hooks wrote before an error stay. To keep a row and its log together, begin a transaction around the save
([section 8](#8-transactions-and-locks)). The same goes for what `before_find`, a permission method, a `finder` or a
virtual field writes in a read that fails afterwards.

## 12. Messages

Validation errors carry a `code`, `params` and a `message`. Default messages are English; pass a
table to change them:

```rust
registry.set_messages(&[("required", "必須です"), ("max_length", "{max} 文字以内")]);
```

`cakedome::messages::DEFAULTS` lists every key and its template. Keys you leave out keep the
default.

## 13. Values on the Context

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

## 14. Schema

`repo.schema().await?` gives you a `cakedome::schema::Schema`: the fields, foreign keys, associations
and permissions of one entity for the current user. A user with View, Add or Edit gets it, and anyone
else `Forbidden`. It reads no rows and is the same for a list, a new row and an edit. The schema
types do not implement `Serialize`: the application chooses the JSON keys, type names and labels.

| Field | Content |
|---|---|
| `entity` | The name of the Dome, and for each column of its primary key the kind (`key`) and, if it is in `fields`, the name (`primary_key`) |
| `fields` | The readable columns, then the virtual fields. `column_type` is SeaORM's `ColumnType`, with the length of a string and the digits of a decimal |
| `foreign_keys` | The columns with a reference check, once each, with the Dome and column they refer to |
| `relations` | Every usable association, in registration order, with its target and the columns it joins on. It does not depend on `default_contain` |
| `permissions` | Whether the user may view, add, edit and delete |

- `insertable` and `updatable` of a field tell whether `patch` takes the column on an add and on an
  edit. A string primary key and one of several columns are only `insertable`; managed and read-only columns and virtual fields are
  neither. They do not promise that a value or a save is accepted: `row_access(Edit)`, the reference
  check and the validation run on the save.
- An add can leave out a column with a default even if its `nullable` is false. The schema does not tell which
  columns have one, so decide in the application which inputs to mark as required.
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
        ColumnType::Boolean => ("boolean", None),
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
        "choices": choices,
    }))
}
```

The values of an `ENUM` of the database are the `variants` of its `ColumnType::Enum`, and the type of the elements
of an array is in its `ColumnType::Array`. The names in JSON can differ from the `variants`, so make the choices of
such a form from your own enum.

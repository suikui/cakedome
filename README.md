# cakedome

[日本語](README.ja.md)

An ORM layer on [SeaORM](https://www.sea-ql.org/SeaORM/) that puts every read and write of an
entity through its permissions.

A `Dome` covers one Entity: its configuration, permissions, validation and hooks. Every read and
write of the Entity's rows goes through it, by way of the `Repo` that `ctx.repo::<D>()` returns.

Inspired by the [CakePHP](https://cakephp.org/) ORM: table classes with associations, `contain`
for eager loading, and request data marshalled into entities with validation. The same ideas are
written for Rust with typed declarations.

Status: 0.x. The API may change between minor versions. A patch version may add a check at startup, or a limit that
keeps the process from ending. The changelog has these in bold.

All code in this repository, including the tests and documentation, is written by AI (Anthropic's
Claude) under the maintainer's direction.

## Features

- **Every read and write goes through the Dome's permissions.** `can` decides whether an action
  is allowed, `row_access` which rows can be seen or changed and `column_access` which columns can
  be read or written. `can` is always written: a Dome without it does not compile. `before_save`
  and `before_delete` refuse single rows. Nothing skips these checks, not even a batch. cakedome has
  no user, role or permission of its own: the methods read your user from the `Context`.
- **Keys.** The primary key of an entity is an integer (`i64`, `i32`, `u64`, `u32`), `Uuid` or `String`, or 2 to 12
  of them such as `(post_id, tag_id)`. Associations join on one column. Foreign keys and alternate
  binding keys use the same type as the column they reference. String keys match exactly, so their
  columns must compare that way in the database too (on MySQL, `VARCHAR` with the collation
  `utf8mb4_0900_bin`). The guide lists the settings of each database.
- **Typed associations.** `BelongsToOf`, `HasManyOf`, `HasOneOf` and `ManyToManyOf` are declared
  as constants with typed columns, so a wrong foreign key does not compile. They load with one
  `IN` query per association (one per 30,000 rows), two for a many-to-many (`load`, `contain`), and rows can be filtered,
  counted and ordered by them (`has`, `with_count`, `order_by_related`). `contain_path`, `order_by_path` and
  `filter_path` take the name in a string, for pages where the user chooses. Saving a row never writes its associations: the
  application calls each operation explicitly (`has_many(..).insert`, `belongs_to_many(..).sync`), in
  a transaction for several at once.
  An operation on children needs only the parent's View and never writes the parent.
- **Table lifecycles.** Each Dome names its soft-delete flag and its timestamp columns,
  which cakedome then manages; nothing is guessed from column names. Deleted rows can be listed
  (`only_deleted`, `with_deleted`) and put back (`restore`) within the same permissions.
- **JSON in and out.** Request data becomes an ActiveModel with validation errors as codes and
  parameters (`required`, `max_length {max}`, …); rows become JSON with only the columns the user may read.
  Default messages are English; pass your own table to translate them.
- **Hooks and observers.** `before_find`, `before_save`, `after_save`, `before_delete`,
  `after_delete`, `before_restore` and `after_restore`, and observers for every change. Values set in `before_save` are validated
  before they are written.
- **Virtual fields.** Values computed per row, typed by their Rust type, such as a full name from
  two columns. They are output in JSON and follow `column_access` like columns. A hidden one is not computed, and none is ever written.
- **Conditional updates.** `update_if(id, changes, Column::Version.eq(3))` updates only while the condition
  holds, checked again as the row is written, for optimistic locking or business rules such as "only
  drafts".
- **SQLite, PostgreSQL and MySQL.** The test suite runs on all three.

## What cakedome does and what you write

cakedome does:

- Checks the permissions on every read and write, and reuses the answers of `can`, `row_access`
  and `column_access` within a `Context`.
- Reads and writes rows through SeaORM with soft delete, timestamps, conditional updates and,
  when you begin one, a transaction. It begins none on its own.
- Loads and filters across associations, and runs the association operations the application
  chooses, checking ownership and permissions.
- Turns request data into ActiveModels and rows into JSON with the serde of your Models, returns every
  error of an input at once, checks lengths and digits, and checks unique
  groups and references on every save.
- Checks the registrations at startup (association keys, defaults, the JSON of the Models), and each
  default `contain` path when it is used.

You write:

- SeaORM entities with `Serialize` and `Deserialize`, which sea-orm-cli can generate
  (`--with-serde both`), and the database schema (migrations). The guide lists
  the [column types](docs/guide.md#column-types). cakedome does not create tables. Values
  that must stay single need a unique index: cakedome's own checks cannot see what another
  transaction is about to write (see the [guide](docs/guide.md#2-table-settings)).
- A Dome per entity (`impl Dome`): lifecycle, managed columns, defaults, unique groups,
  associations, permissions, validation and hooks. Share your conventions with a function each Dome
  calls, or one generic Dome for the tables with the same rules.
- Your user type, and in `can` what each user may do. Refusing a caller who is not logged in is up
  to `can`.
- Startup: build the `Registry`, optionally add translated messages (`set_messages`) and
  observers, then call `verify()`.
- Per request: create a `Context` with the DB connection to use, and add the user and any other
  values your permission checks need (`with_extension`).
- Transactions, for several operations and for a save whose hooks write too: begin one, call the operations on its
  Repos and commit. Without one, what was written before an error stays (see the
  [guide](docs/guide.md#8-transactions-and-locks)). Send notifications such as mail after the commit.
- Everything around the ORM: HTTP, authentication and sessions, mapping `RepoError` to responses,
  and a generic JSON API if you want one.
- Row locks (`lock_exclusive`), where another transaction must not change a row between the check
  and the write (see the [guide](docs/guide.md#locking-rows)).
- Deciding whether a parent with children may be deleted: with a foreign key constraint, whose
  refusal is `Restricted`, or in `before_delete`.

## Example

```rust
use std::sync::Arc;

use cakedome::prelude::*;
use sea_orm::Set;
use sea_orm::entity::prelude::*;

/// The user of the request, a type of your own.
struct User {
    admin: bool,
}

/// Only admins delete, and nobody does anything without logging in.
fn allowed(ctx: &Context, action: Action) -> bool {
    ctx.extension::<User>()
        .is_some_and(|user| user.admin || action != Action::Delete)
}

struct CustomersDome;

#[async_trait]
impl Dome for CustomersDome {
    type Entity = customers::Entity;

    // Each Dome names its lifecycle and managed columns.
    fn initialize(e: DomeConfig<'_, customers::Entity>) -> DomeConfig<'_, customers::Entity> {
        e.soft_deleted_when_false(customers::Column::IsActive)
            .created_column(customers::Column::Created)
            .modified_column(customers::Column::Modified)
    }

    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        Ok(allowed(ctx, action))
    }
}

struct OrdersDome;

impl OrdersDome {
    const CUSTOMER: BelongsToOf<Self, CustomersDome> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
}

#[async_trait]
impl Dome for OrdersDome {
    type Entity = orders::Entity;

    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.soft_deleted_when_false(orders::Column::IsActive)
            .created_column(orders::Column::Created)
            .modified_column(orders::Column::Modified)
            .association(Self::CUSTOMER)
    }

    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        Ok(allowed(ctx, action))
    }
}

async fn run(db: DatabaseConnection) -> Result<(), RepoError> {
    let mut registry = Registry::new();
    registry.add(CustomersDome);
    registry.add(OrdersDome);
    registry.verify();
    let registry = Arc::new(registry);

    // One Context per request: who is asking, and which connection to use.
    let ctx = Context::new(db, registry).with_extension(User { admin: false });

    let customer = ctx
        .repo::<CustomersDome>()
        .insert(customers::ActiveModel {
            name: Set("Acme".into()),
            ..Default::default()
        })
        .await?;
    let orders = ctx.repo::<OrdersDome>();
    orders
        .insert(orders::ActiveModel {
            customer_id: Set(customer.id),
            title: Set("First order".into()),
            ..Default::default()
        })
        .await?;

    let rows = orders.find().contain(OrdersDome::CUSTOMER).all().await?;
    let json = orders.to_json(&rows).await?; // [{"id": 1, "title": …, "customer": {…}}]
    println!("{}", serde_json::to_string_pretty(&json).unwrap());
    Ok(())
}
```

`customers` and `orders` are ordinary SeaORM entities with `Serialize` and `Deserialize`, and with
`is_active`, `created` and `modified` columns; [`examples/basic.rs`](examples/basic.rs) is the complete program.

See the [guide](docs/guide.md) for every step: table settings, Domes, permissions, reading,
writing, transactions, deleting, saving request data, hooks and messages.

## Concepts

| | |
|---|---|
| `Dome` | Per-entity configuration, permissions (`can`, `row_access`, `column_access`), validation and hooks |
| `Repo` | Reads and writes the rows of a Dome's entity through its permissions; returned by `ctx.repo::<D>()` |
| `Registry` | All Domes, built once at startup and checked with `verify()` |
| `Context` | The connection of one request and your values, such as the user; `ctx.repo::<D>()` returns a `Repo` |

## Database notes

- On MySQL use `DATETIME(6)` for timestamp columns; `TIMESTAMP` and `DATETIME` round to seconds,
  so an `update_if` on `modified` cannot tell two saves in the same second apart, and a `TIMESTAMP`
  holds no time after 2038. Use the isolation level READ COMMITTED (see the
  [guide](docs/guide.md#1-setup)).
- SQLite has no row locks, only one write lock. A write waits for it. Begin a
  transaction that saves with `begin_immediate`; with `begin` it can fail with
  `database is locked` when another connection writes at the same time.

## Development

`cargo test` runs the DB tests on SQLite and needs no setup. `CAKEDOME_TEST_DB` runs the same tests on
PostgreSQL or MySQL, without building them again; each test creates its own `cakedome_test_*` schema
or database:

```sh
CAKEDOME_TEST_DB=postgres CAKEDOME_TEST_PG_URL=postgres://user:pass@localhost:5432/postgres \
cargo test --test 'db_*'
CAKEDOME_TEST_DB=mysql CAKEDOME_TEST_MYSQL_URL=mysql://root:pass@localhost:3306/mysql \
cargo test --test 'db_*'
```

## Contributing

Issues are welcome. Pull requests are not accepted, and only collaborators can open one; please open an
issue instead. Replies may take a while. See [CONTRIBUTING.md](CONTRIBUTING.md), and
[SECURITY.md](SECURITY.md) for reporting a vulnerability.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
this crate by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without
any additional terms or conditions.

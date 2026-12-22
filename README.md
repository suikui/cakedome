# cakedome

[日本語](README.ja.md)

An ORM layer on [SeaORM](https://www.sea-ql.org/SeaORM/) that puts every read and write of an
entity through its permissions.

A `Dome` covers one Entity: its configuration, permissions, validation and hooks. Every read and
write of the Entity's rows goes through it, by way of the `Repo` that `ctx.repo::<D>()` returns.

Inspired by the [CakePHP](https://cakephp.org/) ORM: table classes with associations, `contain`
for eager loading, and request data marshalled into entities with validation. The same ideas are
written for Rust with typed declarations.

Status: 0.x. The API may change between minor versions.

All code in this repository, including the tests and documentation, is written by AI (Anthropic's
Claude) under the maintainer's direction.

## Features

- **Every read and write goes through the Dome's permissions.** `can` decides whether an action
  is allowed, `row_access` which rows can be seen or changed and `column_access` which columns can
  be read or written. A Dome that overrides none of them still requires `entity.<name>.<action>`.
  `before_save` and `before_delete` refuse single rows. Nothing skips these checks: seeds and
  batches use a `Context` with `BasicIdentity::system()`, which holds every permission string but
  still meets the Dome's own rules.
- **Keys.** Each entity has one `i64`, `Uuid` or `String` primary key. Foreign keys and alternate
  binding keys use the same type as the column they reference. String keys match exactly, so
  `Registry::verify_keys` checks on each connection that the key columns compare that way (on
  MySQL, `VARCHAR` with the collation `utf8mb4_0900_bin`). For string keys on SQLite, enable
  cakedome's `sqlite` feature and use the built-in `BINARY` collation for the columns and their
  entries in primary keys and unique indexes.
- **Typed associations.** `BelongsToOf`, `HasManyOf`, `HasOneOf` and `ManyToManyOf` are declared
  as constants with typed columns, so a wrong foreign key does not compile. They load with one
  `IN` query per association (`load`, `contain`) and filter across associations. Saving a row
  never writes its associations: the application calls each operation explicitly
  (`has_many(..).insert`, `belongs_to_many(..).sync`), in a transaction for several at once.
  An operation on children needs only the parent's View and never writes the parent.
- **Table lifecycles.** Each Dome names its soft-delete or activatable flag and its timestamp
  columns, which cakedome then manages; nothing is guessed from column names.
- **JSON in and out.** Request data becomes an ActiveModel with validation errors as codes and
  parameters (`required`, `max_length {max}`, …); rows become JSON with only the columns the identity may read.
  Default messages are English; pass your own table to translate them.
- **Hooks and observers.** `before_find`, `before_save`, `after_save`, `before_delete` and
  `after_delete`, and observers for every change. Values set in `before_save` are validated
  before they are written.
- **Virtual fields.** Values computed per row, typed by their Rust type, such as a full name from
  two columns. They are output in JSON and used as display names, and follow `column_access` like
  columns. A hidden one is not computed, and none is ever written.
- **Conditional saves.** `save_if(am, Column::Version.eq(3))` locks the row and saves only while
  the condition holds, for optimistic locking or business rules such as "only drafts".
- **SQLite, PostgreSQL and MySQL.** The test suite runs on all three.

## What cakedome does and what you write

cakedome does:

- Checks the permissions on every read and write, and reuses the answers of `can`, `row_access`
  and `column_access` within a `Context`.
- Reads and writes rows through SeaORM with soft delete, timestamps, conditional saves and
  transactions (savepoints when nested).
- Loads and filters across associations, and runs the association operations the application
  chooses, checking ownership and permissions. Deleting a parent that still has children or
  links fails with `Restricted`; release them first in the same transaction.
- Turns request data into ActiveModels (type and length checks, unique and reference checks) and
  rows into JSON.
- Checks the registrations at startup (column and Rust types, association keys), and each
  default `contain` path when it is used.

You write:

- SeaORM entities and the database schema (migrations). cakedome does not create tables. Values
  that must stay single need a unique index: cakedome's own checks cannot see what another
  transaction is about to write (see the [guide](docs/guide.md#2-table-settings)).
- A Dome per entity (`impl Dome`), or `DefaultDome` when the defaults are enough: lifecycle,
  managed columns, labels, defaults, unique groups, associations, permissions, validation and
  hooks. Share your conventions with a function each Dome calls.
- Your user type (`impl Identity`), or `BasicIdentity` with permission strings.
- Startup: build the `Registry`, optionally add translated messages (`set_messages`) and
  observers, then call `verify()`.
- Per request: create a `Context` with the identity, the DB connection to use and any values your
  permission checks need (`with_extension`).
- Transactions that group several operations: begin one, call the operations on its Repos and
  commit. Send notifications such as mail after the commit.
- Everything around the ORM: HTTP, authentication and sessions, mapping `RepoError` to responses,
  and a generic JSON API if you want one (`layer` has the building blocks).

## Example

```rust
use std::sync::Arc;

use cakedome::policy::{AuthzMark, BasicIdentity, PermissionSet};
use cakedome::prelude::*;
use sea_orm::Set;
use sea_orm::entity::prelude::*;

type CustomersDome = DefaultDome<customers::Entity>;

struct OrdersDome;

impl OrdersDome {
    const CUSTOMER: BelongsToOf<Self, CustomersDome> =
        BelongsToOf::new("customer", orders::Column::CustomerId);
}

#[async_trait]
impl Dome for OrdersDome {
    type Entity = orders::Entity;

    // Each Dome names its lifecycle and managed columns.
    fn initialize(e: DomeConfig<'_, orders::Entity>) -> DomeConfig<'_, orders::Entity> {
        e.soft_delete(orders::Column::IsActive)
            .created_column(orders::Column::Created)
            .modified_column(orders::Column::Modified)
            .association(Self::CUSTOMER)
    }

    // Logged-in users may do anything but delete.
    async fn can(&self, ctx: &Context, action: Action) -> Result<bool, RepoError> {
        Ok(action != Action::Delete && ctx.identity().is_authenticated())
    }
}

async fn run(db: DatabaseConnection) -> Result<(), RepoError> {
    let mut registry = Registry::new(&[], &[]);
    registry
        .add(CustomersDome::new())
        .soft_delete(customers::Column::IsActive)
        .created_column(customers::Column::Created)
        .modified_column(customers::Column::Modified);
    registry.add(OrdersDome);
    registry.verify();
    let registry = Arc::new(registry);

    // One Context per request: who is asking, and which connection to use.
    let identity = BasicIdentity::user(1, None, PermissionSet::new(["entity.customers.*"]));
    let ctx = Context::new(identity, db, AuthzMark::default(), registry);

    let customer = ctx
        .repo::<CustomersDome>()
        .save(customers::ActiveModel {
            name: Set("Acme".into()),
            ..Default::default()
        })
        .await?;
    let orders = ctx.repo::<OrdersDome>();
    orders
        .save(orders::ActiveModel {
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

`customers` and `orders` are ordinary SeaORM entities with `is_active`, `created` and `modified`
columns; [`examples/basic.rs`](examples/basic.rs) is the complete program.

See the [guide](docs/guide.md) for every step: table settings, Domes, permissions, reading,
writing, saving request data, hooks and messages.

## Concepts

| | |
|---|---|
| `Dome` | Per-entity configuration, permissions (`can`, `row_access`, `column_access`), validation and hooks |
| `Repo` | Reads and writes the rows of a Dome's entity through its permissions; returned by `ctx.repo::<D>()` |
| `Registry` | All Domes, built once at startup and checked with `verify()` |
| `Context` | The identity, connection and your values of one request; `ctx.repo::<D>()` returns a `Repo` |
| `Identity` | Your user type; `BasicIdentity` checks permission strings like `entity.orders.edit` |
| `AuthzMark` | Records that an operation passed authorization, so a request handler can verify it |
| `layer` | Building blocks for layers on top of the ORM, such as a JSON API |

## Database notes

- On MySQL use `DATETIME(6)` for timestamp columns; `TIMESTAMP` and `DATETIME` round to seconds,
  so a `save_if` on `modified` cannot tell two saves in the same second apart. Use the isolation
  level READ COMMITTED (see the [guide](docs/guide.md#1-setup)).
- SQLite has no row locks, only one write lock. A single save or delete waits for it. Begin a
  transaction that reads before it writes with `begin_immediate`; with `begin` it can fail with
  `database is locked` when another connection writes at the same time.

## Development

`cargo test` runs the SQLite suite and needs no setup. The PostgreSQL and MySQL suites run the same
DB tests and are behind features; each test creates its own `cakedome_test_*` schema or database:

```sh
CAKEDOME_TEST_PG_URL=postgres://user:pass@localhost:5432/postgres \
CAKEDOME_TEST_MYSQL_URL=mysql://root:pass@localhost:3306/mysql \
cargo test --all-features
```

## Contributing

Issues are welcome. Pull requests are not accepted and are closed automatically; please open an
issue instead. Replies may take a while. See [CONTRIBUTING.md](CONTRIBUTING.md), and
[SECURITY.md](SECURITY.md) for reporting a vulnerability.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
this crate by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without
any additional terms or conditions.

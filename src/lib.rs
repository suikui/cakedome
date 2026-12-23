//! An ORM layer on SeaORM that runs every read and write of an entity through its permissions.
//!
//! A `Dome` covers one Entity: its configuration, permissions, validation and hooks. Every read
//! and write of the Entity's rows goes through it, by way of the `Repo` that `ctx.repo::<D>()`
//! returns.
//!
//! Implement `Dome` for each entity, register the Domes in a `Registry`, and make a `Context` per
//! request. `prelude` imports the common items.

pub mod association;
pub mod clock;
pub mod context;
pub mod dome;
mod field_kind;
pub(crate) mod json;
pub mod key;
pub mod marshal;
pub mod messages;
pub mod meta;
pub mod observer;
pub mod patch;
pub mod policy;
pub mod prelude;
pub mod registry;
pub mod repo;
pub(crate) mod row;
pub mod schema;
pub mod validate;

pub use context::{Context, Transaction};
pub use dome::Dome;
pub use repo::Repo;

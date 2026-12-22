//! The schema of an entity for the current Identity: the fields, associations and permissions it
//! may use, as typed values.
//!
//! A `Schema` holds the entity (`EntityInfo`), its fields (`FieldSchema`, with SeaORM's
//! `ColumnType`), the belongsTo associations on its foreign keys (`BelongsToSchema`), the contained
//! associations of the other kinds (`RelationSchema`, with the schema of a child or join table as
//! `NestedSchema`) and the actions this Identity may do (`Permissions`). cakedome does not turn it
//! into JSON: the application decides the keys, the display names, the names of the types and the
//! shape of its response.
//!
//! `Repo::schema` and `new_schema` build it for typed code, `layer::schema_for_response`
//! for a layer's response, and `field_schemas` builds the field part alone.

mod field;
mod permission;
mod relation;

pub use field::field_schemas;

use std::marker::PhantomData;
use std::sync::Arc;

use sea_orm::ColumnType;

use self::field::{field_schemas_for, virtual_field_schemas};
use self::permission::permissions_of;
use self::relation::{belongs_to_schemas, relation_schema};
use crate::association::{Association, Loadable, registered};
use crate::context::Context;
use crate::dome::Dome;
use crate::json::{default_contain_tree, ops_of};
use crate::key::KeyKind;
use crate::policy::Action;
use crate::policy::columns::{table_readable, table_writable};
use crate::registry::EntityMeta;
use crate::repo::{Repo, RepoError};

/// Whether this Identity may do each action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Permissions {
    pub view: bool,
    pub add: bool,
    pub edit: bool,
    pub delete: bool,
}

/// The schema of an entity.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Schema {
    pub entity: EntityInfo,
    pub fields: Vec<FieldSchema>,
    /// The usable belongsTo associations on the foreign keys in `fields`, in registration order,
    /// whether contained or not.
    pub belongs_to: Vec<BelongsToSchema>,
    /// The contained hasMany, hasOne and many-to-many associations.
    pub relations: Vec<RelationSchema>,
    pub permissions: Permissions,
}

#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct EntityInfo {
    pub name: String,
    pub display_field: String,
    /// The kind of the primary key.
    pub key: KeyKind,
}

/// The schema of one field: a column, or a virtual field after the columns.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct FieldSchema {
    pub name: String,
    /// The type in the Entity, or for a virtual field the type SeaORM gives its Rust value type.
    pub column_type: ColumnType,
    pub nullable: bool,
    pub read_only: bool,
    /// Computed per row: not a DB column, so it cannot be filtered or sorted by.
    pub is_virtual: bool,
}

/// The schema of a belongsTo association: `foreign_key`, a column of the row, points at one target
/// row.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct BelongsToSchema {
    pub name: String,
    pub foreign_key: String,
    /// The Dome name of the target.
    pub target: String,
    /// The target column the foreign key holds; `None` for the primary key.
    pub binding_key: Option<String>,
}

/// The schema of a hasMany, hasOne or many-to-many association. `target` is the Dome name of the
/// target.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum RelationSchema {
    /// Any number of target rows per parent row; `schema` leaves out the foreign key.
    #[non_exhaustive]
    HasMany {
        name: String,
        foreign_key: String,
        target: String,
        schema: NestedSchema,
    },
    /// Zero or one target row per parent row; `schema` leaves out the foreign key.
    #[non_exhaustive]
    HasOne {
        name: String,
        foreign_key: String,
        target: String,
        schema: NestedSchema,
    },
    #[non_exhaustive]
    ManyToMany {
        name: String,
        target: String,
        /// The Dome name of the join table.
        through: String,
        /// The join table schema (the shape of `_joinData`), without the two foreign keys.
        join_schema: NestedSchema,
    },
}

/// The schema of a child or join table, without `display_field` and `relations`.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct NestedSchema {
    pub entity: NestedEntityInfo,
    pub fields: Vec<FieldSchema>,
    /// As in `Schema`. `fields` has no foreign key to the parent, nor to the target in a join
    /// table, so the belongsTo associations on them are left out.
    pub belongs_to: Vec<BelongsToSchema>,
    pub permissions: Permissions,
}

#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct NestedEntityInfo {
    pub name: String,
}

type Lookup = fn(&Context, &str) -> Result<Arc<dyn Association>, RepoError>;

/// Builds the schema of `D`, returned by `Repo::schema` and `new_schema`.
pub struct SchemaBuilder<'c, D: Dome> {
    ctx: &'c Context,
    adding: bool,
    // `None` until `contain` is called; then the associations are looked up by `build`.
    contains: Option<Vec<(&'static str, Lookup)>>,
    _dome: PhantomData<fn() -> D>,
}

impl<'c, D: Dome> Repo<'c, D> {
    /// Starts the schema of existing rows and lists; `build` checks `can(View)`.
    ///
    /// The fields, permissions and associations follow the Identity. Building a schema reads no
    /// rows (a permission method may still read the DB).
    pub fn schema(&self) -> SchemaBuilder<'c, D> {
        self.schema_builder(false)
    }

    /// Starts the schema of a new row; `build` checks `can(Add)`, and a string primary key is
    /// enterable.
    ///
    /// Follows the Identity like `schema`.
    pub fn new_schema(&self) -> SchemaBuilder<'c, D> {
        self.schema_builder(true)
    }

    fn schema_builder(&self, adding: bool) -> SchemaBuilder<'c, D> {
        SchemaBuilder {
            ctx: self.context(),
            adding,
            contains: None,
            _dome: PhantomData,
        }
    }
}

impl<'c, D: Dome> SchemaBuilder<'c, D> {
    /// Adds a hasMany, hasOne or many-to-many association to `relations`, in call order; a repeated
    /// name is dropped. A belongsTo is only checked and adds nothing: `belongs_to` always has the
    /// usable ones.
    ///
    /// Without `contain`, the top level of `Dome::default_contain` is used, up to the levels the
    /// Identity can use. `build` fails with `RepoError::Db` if the association is not the
    /// registered one, and with `Forbidden` if it is not usable.
    pub fn contain<A: Loadable<D> + Association>(mut self, association: A) -> Self {
        let lookup: Lookup = registered::<D, A>;
        self.contains
            .get_or_insert_with(Vec::new)
            .push((association.name(), lookup));
        self
    }

    /// Checks the action and builds the schema.
    ///
    /// Fails with `NotRegistered`, or `Forbidden` (`Unauthenticated` when not logged in) without
    /// the action.
    pub async fn build(self) -> Result<Schema, RepoError> {
        let ctx = self.ctx;
        let action = if self.adding {
            Action::Add
        } else {
            Action::View
        };
        ctx.repo::<D>().check(action).await?;
        let relations = match self.contains {
            None => {
                let meta = ctx.registry().registered_meta::<D>()?;
                default_contain_tree(ctx, meta).await?.top_relations()
            }
            Some(contains) => {
                let mut relations: Vec<Arc<dyn Association>> = Vec::new();
                for (name, lookup) in contains {
                    let relation = lookup(ctx, name)?;
                    if relations.iter().any(|r| r.name() == relation.name()) {
                        continue;
                    }
                    if !relation.usable(ctx).await? {
                        return Err(RepoError::Forbidden);
                    }
                    relations.push(relation);
                }
                relations
            }
        };
        build_schema::<D>(ctx, self.adding, &relations).await
    }
}

fn primary_key_name(meta: &EntityMeta) -> &'static str {
    meta.fields
        .iter()
        .find(|f| f.primary_key)
        .map_or("", |f| f.name)
}

/// Builds the schema of `D` with `relations` as its associations; no action is checked here.
///
/// Field access and `permissions` follow `Dome::can` and `Dome::column_access`; the readable virtual
/// fields follow the columns. A belongsTo in `relations` adds nothing. `adding` makes a string
/// primary key enterable.
pub(crate) async fn build_schema<D: Dome>(
    ctx: &Context,
    adding: bool,
    relations: &[Arc<dyn Association>],
) -> Result<Schema, RepoError> {
    let meta = ctx.registry().registered_meta::<D>()?;
    let ops = ops_of::<D>();
    let access = ctx.repo::<D>().column_access().await?;
    let mut fields = field_schemas_for(
        adding,
        &meta.fields,
        |f| table_readable::<D::Entity>(&access, f),
        |f| table_writable::<D::Entity>(&access, f),
    );
    let belongs_to = belongs_to_schemas(ctx, meta, &fields).await?;
    fields.extend(virtual_field_schemas(&meta.virtual_fields, |name| {
        access.can_read_named(name)
    }));
    // A display field that is not output would reveal a hidden or unreadable field.
    let display_field = if fields.iter().any(|f| f.name == meta.display_field) {
        meta.display_field
    } else {
        primary_key_name(meta)
    };
    let mut schemas = Vec::new();
    for a in relations {
        if let Some(relation) = relation_schema::<D>(ctx, a.as_ref()).await? {
            schemas.push(relation);
        }
    }
    Ok(Schema {
        entity: EntityInfo {
            name: meta.name.clone(),
            display_field: display_field.to_string(),
            key: meta.key,
        },
        fields,
        belongs_to,
        relations: schemas,
        permissions: permissions_of(ctx, &*ops, meta.lifecycle).await?,
    })
}

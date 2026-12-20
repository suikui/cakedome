//! The schema of an entity for the current Identity: the fields, associations and permissions it
//! may use, as typed values.
//!
//! A `Schema` holds the entity (`EntityInfo`), its fields (`FieldSchema`, with the kind of each
//! value as `FieldSchemaKind`), its associations (`RelationSchema`, with the schema of a child or
//! join table as `NestedSchema`) and the actions this Identity may do (`Permissions`). cakedome does
//! not turn it into JSON: the application decides the keys, the names of the kinds and the shape
//! of its response.
//!
//! `Repo::schema` and `new_schema` build it for typed code, `layer::schema_for_response`
//! for a layer's response, and `field_schemas` builds the field part alone.

mod field;
mod permission;
mod refs;
mod relation;

pub use field::field_schemas;
pub use refs::SchemaRefs;

use std::marker::PhantomData;
use std::sync::Arc;

use self::field::{field_schemas_for, mark_references, virtual_field_schemas};
use self::permission::permissions_of;
use self::relation::relation_schema;
use crate::association::{Association, Loadable, registered};
use crate::context::Context;
use crate::dome::Dome;
use crate::json::{default_contain_tree, ops_of};
use crate::key::KeyKind;
use crate::meta::{FieldKind, VirtualKind};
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
    pub relations: Vec<RelationSchema>,
    pub permissions: Permissions,
}

#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct EntityInfo {
    pub name: String,
    pub label: String,
    pub display_field: String,
    /// The kind of the primary key.
    pub key: KeyKind,
}

/// The schema of one field: a column, or a virtual field after the columns.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct FieldSchema {
    pub name: String,
    /// The length of a string and the digits of a decimal are read from the kind.
    pub kind: FieldSchemaKind,
    pub label: String,
    pub required: bool,
    pub nullable: bool,
    pub read_only: bool,
    /// The association the field is chosen from: the belongsTo `Dome::schema_refs` chooses for the
    /// foreign key, or the only one on it, when it is usable and has no `binding_key`.
    pub reference: Option<FieldRef>,
}

/// Whether the field is a column or a virtual field, and the kind of its value in the row JSON.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FieldSchemaKind {
    Column(FieldKind),
    /// Computed per row. Never written.
    Virtual(VirtualKind),
}

/// The association a field is chosen from, and its target.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct FieldRef {
    /// The Dome name of the target.
    pub target: String,
    /// The name of the belongsTo association used for this field.
    pub relation: String,
}

/// The schema of an association. `target` is the Dome name of the target.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum RelationSchema {
    /// One target row per row, referred to by `foreign_key`, a column of the row.
    #[non_exhaustive]
    BelongsTo {
        name: String,
        label: String,
        foreign_key: String,
        target: String,
    },
    /// Any number of target rows per parent row; `schema` leaves out the foreign key.
    #[non_exhaustive]
    HasMany {
        name: String,
        label: String,
        foreign_key: String,
        target: String,
        /// The first column of the order the target rows are read in.
        order_by: String,
        schema: NestedSchema,
    },
    /// Zero or one target row per parent row; `schema` leaves out the foreign key.
    #[non_exhaustive]
    HasOne {
        name: String,
        label: String,
        foreign_key: String,
        target: String,
        schema: NestedSchema,
    },
    #[non_exhaustive]
    ManyToMany {
        name: String,
        label: String,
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
    pub permissions: Permissions,
}

#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct NestedEntityInfo {
    pub name: String,
    pub label: String,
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
    /// Adds an association to `relations`, in call order; a repeated name is dropped.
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
                let meta = ctx
                    .registry()
                    .meta_of::<D::Entity>()
                    .ok_or_else(not_registered::<D>)?;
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

fn not_registered<D: Dome>() -> RepoError {
    RepoError::NotRegistered(<D as Dome>::dome_name().to_string())
}

/// Builds the schema of `D` with `relations` as its associations; no action is checked here.
///
/// Field access and `permissions` follow `Dome::can` and `Dome::column_access`; the readable virtual
/// fields follow the columns. A foreign key field gets `reference` from the belongsTo
/// `Dome::schema_refs` chooses or the only one on it, whether contained or not. `adding` makes a
/// string primary key enterable.
pub(crate) async fn build_schema<D: Dome>(
    ctx: &Context,
    adding: bool,
    relations: &[Arc<dyn Association>],
) -> Result<Schema, RepoError> {
    let meta = ctx
        .registry()
        .meta_of::<D::Entity>()
        .ok_or_else(not_registered::<D>)?;
    let ops = ops_of::<D>();
    let access = ctx.repo::<D>().column_access().await?;
    let mut fields = field_schemas_for(
        adding,
        &meta.fields,
        |f| table_readable::<D::Entity>(&access, f),
        |f| table_writable::<D::Entity>(&access, f),
    );
    mark_references(ctx, meta, &ops.schema_refs(ctx)?, &mut fields).await?;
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
        if let Some(relation) = relation_schema::<D>(ctx, meta, a.as_ref()).await? {
            schemas.push(relation);
        }
    }
    Ok(Schema {
        entity: EntityInfo {
            name: meta.name.clone(),
            label: meta.label.clone(),
            display_field: display_field.to_string(),
            key: meta.key,
        },
        fields,
        relations: schemas,
        permissions: permissions_of(ctx, &*ops, meta.lifecycle).await?,
    })
}

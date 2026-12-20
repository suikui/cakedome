//! The schema of an entity for the current Identity: its fields, associations and permissions, as
//! typed structs that serialize to the JSON a generic layer (such as a form UI) reads.
//!
//! ```text
//! {"entity": {name, label, displayField, key},
//!  "fields": [{name, type, label, required, nullable, readOnly, maxLength?, ref?}],
//!  "relations": [{kind, name, label, ...}],
//!  "permissions": {view, add, edit, delete}}
//! ```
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

use serde::Serialize;

use self::field::{field_schemas_for, mark_references, virtual_field_schemas};
use self::permission::permissions_of;
use self::relation::relation_schema;
use crate::association::{Association, Loadable, registered};
use crate::context::Context;
use crate::dome::Dome;
use crate::json::{default_contain_tree, ops_of};
use crate::policy::Action;
use crate::policy::columns::{table_readable, table_writable};
use crate::registry::EntityMeta;
use crate::repo::{Repo, RepoError};

/// Whether this Identity may do each action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Permissions {
    pub view: bool,
    pub add: bool,
    pub edit: bool,
    pub delete: bool,
}

/// The schema of an entity.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Schema {
    pub entity: EntityInfo,
    pub fields: Vec<FieldSchema>,
    pub relations: Vec<RelationSchema>,
    pub permissions: Permissions,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EntityInfo {
    pub name: String,
    pub label: String,
    #[serde(rename = "displayField")]
    pub display_field: String,
    /// The kind of the primary key (`big_integer`, `uuid` or `string`).
    pub key: &'static str,
}

/// The schema of one field.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FieldSchema {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub label: String,
    pub required: bool,
    pub nullable: bool,
    #[serde(rename = "readOnly")]
    pub read_only: bool,
    /// Strings only.
    #[serde(rename = "maxLength", skip_serializing_if = "Option::is_none")]
    pub max_length: Option<u32>,
    /// Decimals only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub precision: Option<u32>,
    /// Decimals only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale: Option<u32>,
    /// The association the field is chosen from: the belongsTo `Dome::schema_refs` chooses for the
    /// foreign key, or the only one on it, when it is usable and has no `binding_key`.
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<FieldRef>,
}

/// The association a field is chosen from, and its target.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FieldRef {
    pub entity: String,
    pub relation: String,
}

/// The target of an association.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EntityRef {
    pub entity: String,
}

/// The target and join table of a many-to-many.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ThroughRef {
    pub entity: String,
    pub through: String,
}

/// The schema of an association, tagged by `kind`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RelationSchema {
    BelongsTo {
        name: String,
        label: String,
        field: String,
        #[serde(rename = "ref")]
        reference: EntityRef,
    },
    /// Any number of target rows per parent row; the target schema leaves out the foreign key.
    HasMany {
        name: String,
        label: String,
        #[serde(rename = "foreignKey")]
        foreign_key: String,
        #[serde(rename = "ref")]
        reference: EntityRef,
        #[serde(rename = "orderBy")]
        order_by: String,
        schema: NestedSchema,
    },
    /// Zero or one target row per parent row; the target schema leaves out the foreign key.
    HasOne {
        name: String,
        label: String,
        #[serde(rename = "foreignKey")]
        foreign_key: String,
        #[serde(rename = "ref")]
        reference: EntityRef,
        schema: NestedSchema,
    },
    ManyToMany {
        name: String,
        label: String,
        #[serde(rename = "ref")]
        reference: ThroughRef,
        /// The join table schema (the shape of `_joinData`), without the two foreign keys.
        #[serde(rename = "joinSchema")]
        join_schema: NestedSchema,
    },
}

/// The schema of a child or join table, without `displayField` and `relations`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct NestedSchema {
    pub entity: NestedEntityInfo,
    pub fields: Vec<FieldSchema>,
    pub permissions: Permissions,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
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
/// fields follow the columns. A foreign key field gets `ref` from the belongsTo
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
            key: meta.key.as_str(),
        },
        fields,
        relations: schemas,
        permissions: permissions_of(ctx, &*ops, meta.lifecycle).await?,
    })
}

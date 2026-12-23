//! The schema of one entity for the caller, as typed values: the fields, the foreign keys, the
//! associations and the actions the caller may use.
//!
//! `Repo::schema` builds it. What an insert and an update take are both in it (`insertable` and
//! `updatable`), so a list, a form and the answer to a save use the same one. What a query contains
//! does not change it, and it holds no schema of another entity: ask the Repo of that entity, which
//! applies the permissions of its own Dome.
//!
//! cakedome does not turn a `Schema` into JSON: the application decides the keys, the display names,
//! the names of the types and the shape of its response. Something left out of a `Schema` is left
//! out for the caller's permissions, so do not fill it in from the `Registry`.

mod field;
mod relation;

use sea_orm::ColumnType;

use self::field::field_schemas;
use self::relation::{foreign_key_schemas, relation_schemas};
use crate::association::{AssociationType, RelationKind};
use crate::dome::Dome;
use crate::key::KeyKind;
use crate::meta::Lifecycle;
use crate::policy::Action;
use crate::repo::{Repo, RepoError};

/// The schema of an entity.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Schema {
    pub entity: EntityInfo,
    /// The columns in the order of the Entity, then the virtual fields in registration order.
    ///
    /// Fields the caller cannot read are left out. A caller without `can(View)` gets only those that
    /// are `insertable` or `updatable`.
    pub fields: Vec<FieldSchema>,
    /// What a save checks the foreign keys in `fields` against, in the order of `fields`; at most
    /// one for each column.
    ///
    /// Left out, but still checked by a save: one whose own column is hidden from the caller in some
    /// rows, whose target the caller cannot view or whose target column is hidden from the caller.
    pub foreign_keys: Vec<ForeignKeySchema>,
    /// Every association the caller can use (`Association::usable`), in registration order. Empty
    /// without `can(View)`.
    pub relations: Vec<RelationSchema>,
    pub permissions: Permissions,
}

#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct EntityInfo {
    /// The Dome name.
    pub name: String,
    /// The kind of the primary key.
    pub key: KeyKind,
    /// The primary key column; `None` when it is not in `fields`.
    pub primary_key: Option<String>,
}

/// The schema of one field: a column, or a virtual field after the columns.
///
/// `insertable` and `updatable` tell whether `Patching::patch` takes the field from the caller, by
/// the same rule. They do not promise that a value or a row can be saved.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct FieldSchema {
    pub name: String,
    /// The type in the Entity, or for a virtual field the type SeaORM gives its Rust value type.
    pub column_type: ColumnType,
    /// Whether NULL is allowed. An insert may leave out a non-null column that has a default.
    pub nullable: bool,
    /// Computed per row: not a DB column, so it cannot be filtered or sorted by.
    pub is_virtual: bool,
    /// Whether the caller may insert rows and enter this field in a new one.
    pub insertable: bool,
    /// Whether the caller may update rows and change this field.
    pub updatable: bool,
}

/// A foreign key of the entity: a value written to `column` must be in `target_column` of a row of
/// `target` that the caller may view.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ForeignKeySchema {
    pub column: String,
    /// The Dome name of the target.
    pub target: String,
    pub target_column: String,
}

/// An association of the entity, for reading.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct RelationSchema {
    pub name: String,
    pub kind: RelationKind,
    pub association_type: AssociationType,
    /// The Dome name of the target.
    pub target: String,
    /// The Dome name of the join table of a many-to-many.
    pub through: Option<String>,
    /// The columns the association joins on. `None` when the caller may not know the name of one of
    /// them, and for an association kind of the application.
    pub join: Option<JoinKeys>,
}

/// The columns an association joins on. The source is the entity of the schema.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum JoinKeys {
    /// belongsTo, hasOne and hasMany.
    #[non_exhaustive]
    Direct {
        source_column: String,
        target_column: String,
    },
    /// many-to-many. The two `through` columns are those of the join table.
    #[non_exhaustive]
    Through {
        source_column: String,
        through_source_column: String,
        through_target_column: String,
        target_column: String,
    },
}

/// Whether the caller may do each action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Permissions {
    pub view: bool,
    pub add: bool,
    pub edit: bool,
    /// Always false for an `Activatable` table, which is deactivated instead.
    pub delete: bool,
}

impl<D: Dome> Repo<'_, D> {
    /// Returns the schema of the entity for the caller.
    ///
    /// Needs `can` for one of View, Add and Edit, or fails with `Forbidden`. It follows the
    /// permission methods of this Dome and of the Domes its associations point at, and gives no
    /// right to read a row.
    ///
    /// It reads no rows, runs no `finder`, computes no virtual field and does not use
    /// `Dome::default_contain` (a permission method may read the DB).
    pub async fn schema(&self) -> Result<Schema, RepoError> {
        let ctx = self.context();
        let meta = ctx.registry().registered_meta::<D>()?;
        ctx.check_usable()?;
        let permissions = self.permissions(meta.lifecycle).await?;
        let access = self.column_access().await?;
        let fields = field_schemas(meta, &access, permissions);
        let primary_key = meta
            .fields
            .iter()
            .find(|f| f.primary_key && fields.iter().any(|shown| shown.name == f.name));
        Ok(Schema {
            entity: EntityInfo {
                name: meta.name.clone(),
                key: meta.key,
                primary_key: primary_key.map(|f| f.name.to_string()),
            },
            foreign_keys: foreign_key_schemas(ctx, meta, &fields).await?,
            relations: if permissions.view {
                relation_schemas(ctx, meta).await?
            } else {
                Vec::new()
            },
            fields,
            permissions,
        })
    }

    async fn permissions(&self, lifecycle: Lifecycle) -> Result<Permissions, RepoError> {
        let view = self.can(Action::View).await?;
        let add = self.can(Action::Add).await?;
        let edit = self.can(Action::Edit).await?;
        if !(view || add || edit) {
            return Err(RepoError::Forbidden);
        }
        let delete =
            !matches!(lifecycle, Lifecycle::Activatable(_)) && self.can(Action::Delete).await?;
        Ok(Permissions {
            view,
            add,
            edit,
            delete,
        })
    }
}

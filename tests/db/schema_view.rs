//! Comparable views of `cakedome::schema` values. The schema types are `#[non_exhaustive]`, so a
//! test cannot build an expected `FieldSchema` or `RelationSchema`; it builds these views instead
//! and compares every value the schema carries.

use cakedome::key::KeyKind;
use cakedome::meta::FieldKind;
use cakedome::schema::{
    FieldSchema, FieldSchemaKind, NestedSchema, Permissions, RelationSchema, Schema,
};

pub const ALL_PERMISSIONS: [bool; 4] = [true; 4];

#[derive(Debug, PartialEq)]
pub struct Entity<'a> {
    pub name: &'a str,
    pub label: &'a str,
    pub display_field: &'a str,
    pub key: KeyKind,
}

pub fn entity(schema: &Schema) -> Entity<'_> {
    Entity {
        name: &schema.entity.name,
        label: &schema.entity.label,
        display_field: &schema.entity.display_field,
        key: schema.entity.key,
    }
}

#[derive(Debug, PartialEq)]
pub struct Field<'a> {
    pub name: &'a str,
    pub kind: FieldSchemaKind,
    pub label: &'a str,
    pub required: bool,
    pub nullable: bool,
    pub read_only: bool,
    /// The target and the association of the reference.
    pub reference: Option<(&'a str, &'a str)>,
}

impl Field<'static> {
    /// A writable, non-null field labelled by its name, not required and without a reference.
    pub fn new(name: &'static str, kind: FieldSchemaKind) -> Self {
        Field {
            name,
            kind,
            label: name,
            required: false,
            nullable: false,
            read_only: false,
            reference: None,
        }
    }

    pub fn label(self, label: &'static str) -> Self {
        Field { label, ..self }
    }

    pub fn required(self) -> Self {
        Field {
            required: true,
            ..self
        }
    }

    pub fn nullable(self) -> Self {
        Field {
            nullable: true,
            ..self
        }
    }

    pub fn read_only(self) -> Self {
        Field {
            read_only: true,
            ..self
        }
    }

    pub fn refers(self, target: &'static str, relation: &'static str) -> Self {
        Field {
            reference: Some((target, relation)),
            ..self
        }
    }
}

impl<'a> From<&'a FieldSchema> for Field<'a> {
    fn from(f: &'a FieldSchema) -> Self {
        Field {
            name: &f.name,
            kind: f.kind.clone(),
            label: &f.label,
            required: f.required,
            nullable: f.nullable,
            read_only: f.read_only,
            reference: f
                .reference
                .as_ref()
                .map(|r| (r.target.as_str(), r.relation.as_str())),
        }
    }
}

pub fn column(kind: FieldKind) -> FieldSchemaKind {
    FieldSchemaKind::Column(kind)
}

pub fn string(max_length: u32) -> FieldSchemaKind {
    column(FieldKind::String { max_length })
}

/// The integer primary key `id`.
pub fn id_field() -> Field<'static> {
    Field::new("id", column(FieldKind::BigInteger)).read_only()
}

/// A created or modified column.
pub fn managed(name: &'static str) -> Field<'static> {
    Field::new(name, column(FieldKind::DateTime)).read_only()
}

pub fn fields(fields: &[FieldSchema]) -> Vec<Field<'_>> {
    fields.iter().map(Field::from).collect()
}

pub fn find_field<'a>(fields: &'a [FieldSchema], name: &str) -> Option<Field<'a>> {
    fields.iter().find(|f| f.name == name).map(Field::from)
}

pub fn field<'a>(fields: &'a [FieldSchema], name: &str) -> Field<'a> {
    find_field(fields, name).unwrap_or_else(|| panic!("no field {name}: {fields:?}"))
}

pub fn names(fields: &[FieldSchema]) -> Vec<&str> {
    fields.iter().map(|f| f.name.as_str()).collect()
}

/// `[view, add, edit, delete]`.
pub fn permissions(p: &Permissions) -> [bool; 4] {
    [p.view, p.add, p.edit, p.delete]
}

#[derive(Debug, PartialEq)]
pub struct Nested<'a> {
    pub name: &'a str,
    pub label: &'a str,
    pub fields: Vec<Field<'a>>,
    pub permissions: [bool; 4],
}

impl<'a> From<&'a NestedSchema> for Nested<'a> {
    fn from(n: &'a NestedSchema) -> Self {
        Nested {
            name: &n.entity.name,
            label: &n.entity.label,
            fields: fields(&n.fields),
            permissions: permissions(&n.permissions),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Relation<'a> {
    BelongsTo {
        name: &'a str,
        label: &'a str,
        foreign_key: &'a str,
        target: &'a str,
    },
    HasMany {
        name: &'a str,
        label: &'a str,
        foreign_key: &'a str,
        target: &'a str,
        order_by: &'a str,
        schema: Nested<'a>,
    },
    HasOne {
        name: &'a str,
        label: &'a str,
        foreign_key: &'a str,
        target: &'a str,
        schema: Nested<'a>,
    },
    ManyToMany {
        name: &'a str,
        label: &'a str,
        target: &'a str,
        through: &'a str,
        join_schema: Nested<'a>,
    },
}

impl<'a> From<&'a RelationSchema> for Relation<'a> {
    fn from(r: &'a RelationSchema) -> Self {
        match r {
            RelationSchema::BelongsTo {
                name,
                label,
                foreign_key,
                target,
                ..
            } => Relation::BelongsTo {
                name,
                label,
                foreign_key,
                target,
            },
            RelationSchema::HasMany {
                name,
                label,
                foreign_key,
                target,
                order_by,
                schema,
                ..
            } => Relation::HasMany {
                name,
                label,
                foreign_key,
                target,
                order_by,
                schema: schema.into(),
            },
            RelationSchema::HasOne {
                name,
                label,
                foreign_key,
                target,
                schema,
                ..
            } => Relation::HasOne {
                name,
                label,
                foreign_key,
                target,
                schema: schema.into(),
            },
            RelationSchema::ManyToMany {
                name,
                label,
                target,
                through,
                join_schema,
                ..
            } => Relation::ManyToMany {
                name,
                label,
                target,
                through,
                join_schema: join_schema.into(),
            },
            other => panic!("an unknown kind of relation: {other:?}"),
        }
    }
}

pub fn relations(schema: &Schema) -> Vec<Relation<'_>> {
    schema.relations.iter().map(Relation::from).collect()
}

pub fn relation_names(schema: &Schema) -> Vec<&str> {
    schema
        .relations
        .iter()
        .map(|r| match r {
            RelationSchema::BelongsTo { name, .. }
            | RelationSchema::HasMany { name, .. }
            | RelationSchema::HasOne { name, .. }
            | RelationSchema::ManyToMany { name, .. } => name.as_str(),
            other => panic!("an unknown kind of relation: {other:?}"),
        })
        .collect()
}

/// The schema of the relation `name`: the child schema of a hasMany or hasOne, the join schema of
/// a many-to-many.
pub fn nested<'a>(schema: &'a Schema, name: &str) -> &'a NestedSchema {
    schema
        .relations
        .iter()
        .find_map(|r| match r {
            RelationSchema::HasMany {
                name: n, schema, ..
            }
            | RelationSchema::HasOne {
                name: n, schema, ..
            } if n == name => Some(schema),
            RelationSchema::ManyToMany {
                name: n,
                join_schema,
                ..
            } if n == name => Some(join_schema),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no nested schema {name}: {:?}", schema.relations))
}

//! Comparable views of `cakedome::schema` values. The schema types are `#[non_exhaustive]`, so a
//! test cannot build an expected `FieldSchema` or `RelationSchema`; it builds these views instead
//! and compares every value the schema carries.

use cakedome::key::KeyKind;
use cakedome::schema::{
    BelongsToSchema, FieldSchema, NestedSchema, Permissions, RelationSchema, Schema,
};
use sea_orm::ColumnType;
use sea_orm::sea_query::StringLen;

pub const ALL_PERMISSIONS: [bool; 4] = [true; 4];

#[derive(Debug, PartialEq)]
pub struct Entity<'a> {
    pub name: &'a str,
    pub display_field: &'a str,
    pub key: KeyKind,
}

pub fn entity(schema: &Schema) -> Entity<'_> {
    Entity {
        name: &schema.entity.name,
        display_field: &schema.entity.display_field,
        key: schema.entity.key,
    }
}

#[derive(Debug, PartialEq)]
pub struct Field<'a> {
    pub name: &'a str,
    pub column_type: ColumnType,
    pub nullable: bool,
    pub read_only: bool,
    pub is_virtual: bool,
}

impl Field<'static> {
    /// A writable, non-null column.
    pub fn new(name: &'static str, column_type: ColumnType) -> Self {
        Field {
            name,
            column_type,
            nullable: false,
            read_only: false,
            is_virtual: false,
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
}

impl<'a> From<&'a FieldSchema> for Field<'a> {
    fn from(f: &'a FieldSchema) -> Self {
        Field {
            name: &f.name,
            column_type: f.column_type.clone(),
            nullable: f.nullable,
            read_only: f.read_only,
            is_virtual: f.is_virtual,
        }
    }
}

pub fn string(max_length: u32) -> ColumnType {
    ColumnType::String(StringLen::N(max_length))
}

/// The integer primary key `id`.
pub fn id_field() -> Field<'static> {
    Field::new("id", ColumnType::BigInteger).read_only()
}

/// A created or modified column.
pub fn managed(name: &'static str) -> Field<'static> {
    Field::new(name, ColumnType::TimestampWithTimeZone).read_only()
}

/// A virtual field.
pub fn computed(name: &'static str, column_type: ColumnType) -> Field<'static> {
    Field {
        is_virtual: true,
        ..Field::new(name, column_type).read_only()
    }
}

/// A virtual field of the type `String`.
pub fn computed_string(name: &'static str) -> Field<'static> {
    computed(name, ColumnType::String(StringLen::None))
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
pub struct BelongsTo<'a> {
    pub name: &'a str,
    pub foreign_key: &'a str,
    pub target: &'a str,
    pub binding_key: Option<&'a str>,
}

impl BelongsTo<'static> {
    /// An association with the primary key of the target.
    pub fn new(name: &'static str, foreign_key: &'static str, target: &'static str) -> Self {
        BelongsTo {
            name,
            foreign_key,
            target,
            binding_key: None,
        }
    }

    pub fn binding_key(self, column: &'static str) -> Self {
        BelongsTo {
            binding_key: Some(column),
            ..self
        }
    }
}

impl<'a> From<&'a BelongsToSchema> for BelongsTo<'a> {
    fn from(b: &'a BelongsToSchema) -> Self {
        BelongsTo {
            name: &b.name,
            foreign_key: &b.foreign_key,
            target: &b.target,
            binding_key: b.binding_key.as_deref(),
        }
    }
}

pub fn belongs_to(list: &[BelongsToSchema]) -> Vec<BelongsTo<'_>> {
    list.iter().map(BelongsTo::from).collect()
}

#[derive(Debug, PartialEq)]
pub struct Nested<'a> {
    pub name: &'a str,
    pub fields: Vec<Field<'a>>,
    pub belongs_to: Vec<BelongsTo<'a>>,
    pub permissions: [bool; 4],
}

impl<'a> From<&'a NestedSchema> for Nested<'a> {
    fn from(n: &'a NestedSchema) -> Self {
        Nested {
            name: &n.entity.name,
            fields: fields(&n.fields),
            belongs_to: belongs_to(&n.belongs_to),
            permissions: permissions(&n.permissions),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Relation<'a> {
    HasMany {
        name: &'a str,
        foreign_key: &'a str,
        target: &'a str,
        schema: Nested<'a>,
    },
    HasOne {
        name: &'a str,
        foreign_key: &'a str,
        target: &'a str,
        schema: Nested<'a>,
    },
    ManyToMany {
        name: &'a str,
        target: &'a str,
        through: &'a str,
        join_schema: Nested<'a>,
    },
}

impl<'a> From<&'a RelationSchema> for Relation<'a> {
    fn from(r: &'a RelationSchema) -> Self {
        match r {
            RelationSchema::HasMany {
                name,
                foreign_key,
                target,
                schema,
                ..
            } => Relation::HasMany {
                name,
                foreign_key,
                target,
                schema: schema.into(),
            },
            RelationSchema::HasOne {
                name,
                foreign_key,
                target,
                schema,
                ..
            } => Relation::HasOne {
                name,
                foreign_key,
                target,
                schema: schema.into(),
            },
            RelationSchema::ManyToMany {
                name,
                target,
                through,
                join_schema,
                ..
            } => Relation::ManyToMany {
                name,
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
            RelationSchema::HasMany { name, .. }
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

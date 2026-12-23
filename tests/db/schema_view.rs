//! Comparable views of `cakedome::schema` values. The schema types are `#[non_exhaustive]`, so a
//! test cannot build an expected `FieldSchema` or `RelationSchema`; it builds these views instead
//! and compares every value the schema carries.

use cakedome::association::{AssociationType, RelationKind};
use cakedome::key::KeyKind;
use cakedome::schema::{FieldSchema, JoinKeys, Permissions, RelationSchema, Schema};
use sea_orm::ColumnType;
use sea_orm::sea_query::StringLen;

pub const ALL_PERMISSIONS: [bool; 4] = [true; 4];

/// The name, the kind of the primary key and its column.
pub fn entity(schema: &Schema) -> (&str, KeyKind, Option<&str>) {
    let entity = &schema.entity;
    (&entity.name, entity.key, entity.primary_key.as_deref())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Field<'a> {
    pub name: &'a str,
    pub column_type: ColumnType,
    pub nullable: bool,
    pub is_virtual: bool,
    pub insertable: bool,
    pub updatable: bool,
}

impl Field<'static> {
    /// A non-null column that both an insert and an update take.
    pub fn new(name: &'static str, column_type: ColumnType) -> Self {
        Field {
            name,
            column_type,
            nullable: false,
            is_virtual: false,
            insertable: true,
            updatable: true,
        }
    }

    pub fn nullable(self) -> Self {
        Field {
            nullable: true,
            ..self
        }
    }

    pub fn taken_by(self, insert: bool, update: bool) -> Self {
        Field {
            insertable: insert,
            updatable: update,
            ..self
        }
    }

    pub fn read_only(self) -> Self {
        self.taken_by(false, false)
    }
}

impl<'a> From<&'a FieldSchema> for Field<'a> {
    fn from(f: &'a FieldSchema) -> Self {
        Field {
            name: &f.name,
            column_type: f.column_type.clone(),
            nullable: f.nullable,
            is_virtual: f.is_virtual,
            insertable: f.insertable,
            updatable: f.updatable,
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

/// The column, the target Dome and the target column of each foreign key.
pub fn foreign_keys(schema: &Schema) -> Vec<(&str, &str, &str)> {
    schema
        .foreign_keys
        .iter()
        .map(|key| {
            (
                key.column.as_str(),
                key.target.as_str(),
                key.target_column.as_str(),
            )
        })
        .collect()
}

#[derive(Debug, PartialEq)]
pub enum Join<'a> {
    /// The source column and the target column.
    Direct(&'a str, &'a str),
    /// The source column, the two columns of the join table and the target column.
    Through([&'a str; 4]),
}

#[derive(Debug, PartialEq)]
pub struct Relation<'a> {
    pub name: &'a str,
    pub kind: RelationKind,
    pub association_type: AssociationType,
    pub target: &'a str,
    pub through: Option<&'a str>,
    pub join: Option<Join<'a>>,
}

impl Relation<'static> {
    pub fn belongs_to(name: &'static str, target: &'static str, join: Join<'static>) -> Self {
        let kind = RelationKind::BelongsTo;
        Self::direct(name, kind, AssociationType::ManyToOne, target, join)
    }

    pub fn has_one(name: &'static str, target: &'static str, join: Join<'static>) -> Self {
        let kind = RelationKind::HasOne;
        Self::direct(name, kind, AssociationType::OneToOne, target, join)
    }

    pub fn has_many(name: &'static str, target: &'static str, join: Join<'static>) -> Self {
        let kind = RelationKind::HasMany;
        Self::direct(name, kind, AssociationType::OneToMany, target, join)
    }

    pub fn many_to_many(
        name: &'static str,
        target: &'static str,
        through: &'static str,
        join: Join<'static>,
    ) -> Self {
        let kind = RelationKind::ManyToMany;
        Relation {
            through: Some(through),
            ..Self::direct(name, kind, AssociationType::ManyToMany, target, join)
        }
    }

    fn direct(
        name: &'static str,
        kind: RelationKind,
        association_type: AssociationType,
        target: &'static str,
        join: Join<'static>,
    ) -> Self {
        Relation {
            name,
            kind,
            association_type,
            target,
            through: None,
            join: Some(join),
        }
    }

    pub fn without_join(self) -> Self {
        Relation { join: None, ..self }
    }
}

impl<'a> From<&'a RelationSchema> for Relation<'a> {
    fn from(r: &'a RelationSchema) -> Self {
        Relation {
            name: &r.name,
            kind: r.kind,
            association_type: r.association_type,
            target: &r.target,
            through: r.through.as_deref(),
            join: r.join.as_ref().map(|join| match join {
                JoinKeys::Direct {
                    source_column,
                    target_column,
                    ..
                } => Join::Direct(source_column, target_column),
                JoinKeys::Through {
                    source_column,
                    through_source_column,
                    through_target_column,
                    target_column,
                    ..
                } => Join::Through([
                    source_column,
                    through_source_column,
                    through_target_column,
                    target_column,
                ]),
                other => panic!("unknown join keys: {other:?}"),
            }),
        }
    }
}

pub fn relations(schema: &Schema) -> Vec<Relation<'_>> {
    schema.relations.iter().map(Relation::from).collect()
}

pub fn relation<'a>(schema: &'a Schema, name: &str) -> Relation<'a> {
    relations(schema)
        .into_iter()
        .find(|r| r.name == name)
        .unwrap_or_else(|| panic!("no relation {name}: {:?}", schema.relations))
}

pub fn relation_names(schema: &Schema) -> Vec<&str> {
    schema.relations.iter().map(|r| r.name.as_str()).collect()
}

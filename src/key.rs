//! Key types: `RowKey` for the primary key of a row, `ColumnKey` for a key of one column, `RowId` for
//! type-erased layers, `Key<D>` for a Dome.

use std::fmt::{self, Debug};
use std::hash::Hash;

use sea_orm::sea_query::{Nullable, ValueType};
use sea_orm::{EntityTrait, PrimaryKeyTrait, Value};

use crate::dome::Dome;

/// The kind of a key column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeyKind {
    BigInteger,
    Integer,
    BigUnsigned,
    Unsigned,
    Uuid,
    String,
}

mod sealed {
    use sea_orm::Value;

    use super::KeyKind;

    /// How a key is made of its columns, in the order of the key.
    pub trait Sealed: Sized {
        fn kinds() -> Vec<KeyKind>;
        fn into_values(self) -> Vec<Value>;
        /// `None` if the number or the types of the values differ.
        fn from_values(values: Vec<Value>) -> Option<Self>;
    }
}

pub(crate) use sealed::Sealed as KeyColumns;

/// The primary key of a row: a key of one column (see [`ColumnKey`]), or a tuple of 2 to 12 of them
/// for a primary key of several columns, in the order in which the Entity names them. Sealed: cannot
/// be implemented outside cakedome.
///
/// ```
/// use cakedome::key::RowKey;
/// fn require_key<K: RowKey>() {}
/// require_key::<i64>();
/// require_key::<(i64, String)>();
/// ```
///
/// ```compile_fail,E0277
/// use cakedome::key::RowKey;
/// fn require_key<K: RowKey>() {}
/// require_key::<bool>();
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be the primary key of a row",
    note = "a primary key is an `i32`, `i64`, `u32`, `u64`, `Uuid` or `String`, or a tuple of 2 to 12 of them"
)]
pub trait RowKey: sealed::Sealed + Clone + Eq + Hash + Ord + Debug + Send + Sync + 'static {
    /// Generates the key of a new row; `None` (the default) leaves it to the DB or the caller.
    fn generate() -> Option<Self> {
        None
    }
    fn into_row_id(self) -> RowId;
    /// `None` if the number or the types of the columns differ.
    fn from_row_id(id: &RowId) -> Option<Self>;
}

/// A key of one column: a primary key, or the value an association joins on. Sealed to `i32`, `i64`,
/// `u32`, `u64`, `Uuid` and `String`.
///
/// A `String` is compared exactly, as Rust compares it. cakedome does not check the settings of the
/// DB, so set up the key columns to compare and store strings the same way; the guide lists the
/// settings each DB needs.
///
/// A `String` foreign key column must be at least as long as the column it refers to, be it a primary
/// key, a `binding_key` or a `target_binding_key`. In a shorter one, MySQL and PostgreSQL cut the
/// trailing spaces that do not fit without an error, and the row can then refer to another row.
/// cakedome does not compare the lengths.
///
/// The column that a `binding_key` or `target_binding_key` chooses needs a unique index of its own,
/// also over the soft-deleted rows. The foreign key holds only the value, so of the rows that share
/// one, the association reads the first, whichever row a write named, and `delete_all` on one parent
/// deletes the children of the other. cakedome does not look for duplicates. Only the `binding_key`
/// of a hasMany, hasOne or many-to-many with a `filter` or `finder`, which only reads, can do without
/// the index.
///
/// ```compile_fail,E0277
/// use cakedome::key::ColumnKey;
/// fn require_key<K: ColumnKey>() {}
/// require_key::<(i64, String)>();
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a key of one column",
    note = "a key of one column is an `i32`, `i64`, `u32`, `u64`, `Uuid` or `String`",
    note = "an association that refers to a primary key of several columns chooses one of them with `binding_key` (`target_binding_key` for the target of a many-to-many)"
)]
pub trait ColumnKey: RowKey + Into<Value> + ValueType + Nullable {
    const KIND: KeyKind;
}

macro_rules! column_key {
    ($($key:ty => $kind:ident, $id:ident $(, generate = $generate:expr)?;)+) => {$(
        impl sealed::Sealed for $key {
            fn kinds() -> Vec<KeyKind> {
                vec![Self::KIND]
            }

            fn into_values(self) -> Vec<Value> {
                vec![self.into()]
            }

            fn from_values(values: Vec<Value>) -> Option<Self> {
                let [value] = <[Value; 1]>::try_from(values).ok()?;
                <Option<Self> as ValueType>::try_from(value).ok().flatten()
            }
        }

        impl ColumnKey for $key {
            const KIND: KeyKind = KeyKind::$kind;
        }

        impl RowKey for $key {
            $(fn generate() -> Option<Self> {
                Some($generate)
            })?

            fn into_row_id(self) -> RowId {
                RowId::$id(self)
            }

            fn from_row_id(id: &RowId) -> Option<Self> {
                match id {
                    RowId::$id(v) => Some(v.clone()),
                    _ => None,
                }
            }
        }

        impl From<$key> for RowId {
            fn from(v: $key) -> Self {
                RowId::$id(v)
            }
        }
    )+};
}

column_key!(
    i32 => Integer, Int32;
    i64 => BigInteger, Int;
    u32 => Unsigned, Uint32;
    u64 => BigUnsigned, Uint;
    uuid::Uuid => Uuid, Uuid, generate = uuid::Uuid::now_v7();
    String => String, Str;
);

macro_rules! composite_key {
    ($($column:ident $index:tt),+) => {
        impl<$($column: ColumnKey),+> sealed::Sealed for ($($column,)+) {
            fn kinds() -> Vec<KeyKind> {
                vec![$($column::KIND),+]
            }

            fn into_values(self) -> Vec<Value> {
                vec![$(self.$index.into()),+]
            }

            fn from_values(values: Vec<Value>) -> Option<Self> {
                let mut values = values.into_iter();
                let key = ($($column::from_values(vec![values.next()?])?,)+);
                values.next().is_none().then_some(key)
            }
        }

        impl<$($column: ColumnKey),+> RowKey for ($($column,)+) {
            fn into_row_id(self) -> RowId {
                RowId::Composite(vec![$(self.$index.into_row_id()),+])
            }

            fn from_row_id(id: &RowId) -> Option<Self> {
                let RowId::Composite(ids) = id else {
                    return None;
                };
                let mut ids = ids.iter();
                let key = ($($column::from_row_id(ids.next()?)?,)+);
                ids.next().is_none().then_some(key)
            }
        }
    };
}

composite_key!(A 0, B 1);
composite_key!(A 0, B 1, C 2);
composite_key!(A 0, B 1, C 2, D 3);
composite_key!(A 0, B 1, C 2, D 3, E 4);
composite_key!(A 0, B 1, C 2, D 3, E 4, F 5);
composite_key!(A 0, B 1, C 2, D 3, E 4, F 5, G 6);
composite_key!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7);
composite_key!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8);
composite_key!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9);
composite_key!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10);
composite_key!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7, I 8, J 9, K 10, L 11);

impl KeyKind {
    /// Returns a lowercase name of the kind, used in cakedome's messages. An application may use it
    /// in its own JSON.
    pub fn as_str(&self) -> &'static str {
        match self {
            KeyKind::BigInteger => "big_integer",
            KeyKind::Integer => "integer",
            KeyKind::BigUnsigned => "big_unsigned",
            KeyKind::Unsigned => "unsigned",
            KeyKind::Uuid => "uuid",
            KeyKind::String => "string",
        }
    }
}

/// A primary key in type-erased layers.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum RowId {
    Int(i64),
    Int32(i32),
    Uint(u64),
    Uint32(u32),
    Uuid(uuid::Uuid),
    Str(String),
    /// A key of several columns: the `RowId` of each, in the order of the key.
    Composite(Vec<RowId>),
}

impl RowId {
    /// Converts to JSON (integers as numbers, others as strings, a key of several columns as an
    /// array).
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            RowId::Int(v) => (*v).into(),
            RowId::Int32(v) => (*v).into(),
            RowId::Uint(v) => (*v).into(),
            RowId::Uint32(v) => (*v).into(),
            RowId::Uuid(v) => v.to_string().into(),
            RowId::Str(v) => v.clone().into(),
            RowId::Composite(ids) => ids.iter().map(RowId::to_json).collect(),
        }
    }

    /// Converts to a SQL value; `None` for a key of several columns, which no column holds. A Uuid
    /// becomes a UUID value so it compares with `BINARY(16)` columns; as a string it would silently
    /// never match.
    pub fn to_value(&self) -> Option<Value> {
        Some(match self {
            RowId::Int(v) => (*v).into(),
            RowId::Int32(v) => (*v).into(),
            RowId::Uint(v) => (*v).into(),
            RowId::Uint32(v) => (*v).into(),
            RowId::Uuid(v) => (*v).into(),
            RowId::Str(v) => v.clone().into(),
            RowId::Composite(_) => return None,
        })
    }

    /// `to_value` of a key that an association joins on.
    pub(crate) fn column_value(&self) -> Value {
        self.to_value().expect("an association joins one column")
    }
}

/// The columns of a key of several are separated by `,`, as in `12,ja`. A comma in a string is not
/// escaped, so the text does not always tell the columns apart.
impl fmt::Display for RowId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RowId::Int(v) => write!(f, "{v}"),
            RowId::Int32(v) => write!(f, "{v}"),
            RowId::Uint(v) => write!(f, "{v}"),
            RowId::Uint32(v) => write!(f, "{v}"),
            RowId::Uuid(v) => write!(f, "{v}"),
            RowId::Str(v) => f.write_str(v),
            RowId::Composite(ids) => {
                for (i, id) in ids.iter().enumerate() {
                    if i > 0 {
                        f.write_str(",")?;
                    }
                    write!(f, "{id}")?;
                }
                Ok(())
            }
        }
    }
}

/// The primary key type of Dome `D`: the type of its column, or a tuple of the types for several.
pub type Key<D> = <<<D as Dome>::Entity as EntityTrait>::PrimaryKey as PrimaryKeyTrait>::ValueType;

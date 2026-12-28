//! Calls the `Deserialize` of a Model: for the names of its fields, for one field alone, and for a
//! whole row.

use std::any::type_name;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use serde::de::{
    DeserializeOwned, DeserializeSeed, Deserializer, Error as _, IntoDeserializer, MapAccess,
    Visitor,
};
use serde::forward_to_deserialize_any;
use serde_json::{Error, Value as Json};

use super::noted::Noted;
use super::samples::{Filler, Picks, Sample};

/// The names that the `Deserialize` of `M` takes, with the aliases, or `None` if it does not read `M`
/// as a struct.
///
/// One that reads another struct and converts it is told by the name of that type. `type_name` can give
/// two types the same name, such as two that are declared in different blocks of one function: a
/// conversion between those goes unnoticed.
pub(crate) fn field_names<M: DeserializeOwned>() -> Option<&'static [&'static str]> {
    let names = Cell::new(None);
    let _ = M::deserialize(Names {
        model: type_name::<M>(),
        names: &names,
    });
    names.get()
}

/// Where the value of a field comes from.
pub(super) enum Source<'a> {
    Json(Noted<'a>),
    /// The array that a `Vec` is saved as. Any other field counts as read (see `is_vec`).
    Saved(Noted<'a>),
    Sample(&'a RefCell<Picks>),
}

/// Whether `T`, the type that a `Deserialize` asks for in a field, is a `Vec` or an `Option` of one.
/// For a field with a `deserialize_with`, which may take another form than the saved one, serde asks
/// for a type of its own.
///
/// The form of `type_name` is not guaranteed. With another one no array is read again, so that no
/// valid input is refused.
fn is_vec<T>() -> bool {
    let name = type_name::<T>();
    let name = name.strip_prefix("core::option::Option<").unwrap_or(name);
    name.starts_with("alloc::vec::Vec<")
}

/// Reads the field `name` alone. A derived `Deserialize` reads a field without knowing the others,
/// so the ones that are missing do not matter.
pub(super) fn read_field<M: DeserializeOwned>(
    name: &'static str,
    source: Source<'_>,
) -> Result<(), Error> {
    let result = Cell::new(None);
    let row = M::deserialize(MapOf(OneField {
        name: Some(name),
        source,
        result: &result,
    }));
    result.take().unwrap_or_else(|| row.map(drop))
}

/// Reads a row from the values in `given` and, for the other `fields`, their fillers. Also returns
/// how many of the `fields` it took a value of.
pub(super) fn read_row<M: DeserializeOwned>(
    fields: &[(&'static str, Filler)],
    given: &HashMap<&'static str, &Json>,
) -> (Result<M, Error>, usize) {
    let taken = Cell::new(0);
    let row = M::deserialize(MapOf(AllFields {
        fields,
        given,
        taken: &taken,
    }));
    (row, taken.get())
}

struct Names<'a> {
    model: &'static str,
    names: &'a Cell<Option<&'static [&'static str]>>,
}

impl<'de> Deserializer<'de> for Names<'_> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, _: V) -> Result<V::Value, Error> {
        Err(Error::custom("not a struct"))
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        names: &'static [&'static str],
        _: V,
    ) -> Result<V::Value, Error> {
        if type_name::<V::Value>() == self.model {
            self.names.set(Some(names));
        }
        Err(Error::custom("only the names were asked for"))
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option
        unit unit_struct newtype_struct seq tuple tuple_struct map enum identifier ignored_any
    }
}

struct MapOf<A>(A);

impl<'de, A: MapAccess<'de, Error = Error>> Deserializer<'de> for MapOf<A> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_map(self.0)
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option
        unit unit_struct newtype_struct seq tuple tuple_struct map struct enum identifier
        ignored_any
    }
}

pub(super) fn read_name<'de, S: DeserializeSeed<'de>>(
    seed: S,
    name: &'static str,
) -> Result<S::Value, Error> {
    seed.deserialize(IntoDeserializer::<Error>::into_deserializer(name))
}

struct OneField<'a> {
    name: Option<&'static str>,
    source: Source<'a>,
    result: &'a Cell<Option<Result<(), Error>>>,
}

impl<'de> MapAccess<'de> for OneField<'de> {
    type Error = Error;

    fn next_key_seed<S: DeserializeSeed<'de>>(
        &mut self,
        seed: S,
    ) -> Result<Option<S::Value>, Error> {
        self.name
            .take()
            .map(|name| read_name(seed, name))
            .transpose()
    }

    fn next_value_seed<S: DeserializeSeed<'de>>(&mut self, seed: S) -> Result<S::Value, Error> {
        let result = match &self.source {
            Source::Saved(_) if !is_vec::<S::Value>() => Ok(()),
            Source::Json(json) | Source::Saved(json) => seed.deserialize(*json).map(drop),
            Source::Sample(picks) => seed.deserialize(Sample(picks)).map(drop),
        };
        self.result.set(Some(result));
        Err(Error::custom("only one field was asked for"))
    }
}

struct AllFields<'a> {
    fields: &'a [(&'static str, Filler)],
    given: &'a HashMap<&'static str, &'a Json>,
    taken: &'a Cell<usize>,
}

impl<'de> MapAccess<'de> for AllFields<'de> {
    type Error = Error;

    fn next_key_seed<S: DeserializeSeed<'de>>(
        &mut self,
        seed: S,
    ) -> Result<Option<S::Value>, Error> {
        self.fields
            .get(self.taken.get())
            .map(|(name, _)| read_name(seed, name))
            .transpose()
    }

    fn next_value_seed<S: DeserializeSeed<'de>>(&mut self, seed: S) -> Result<S::Value, Error> {
        let (name, filler) = &self.fields[self.taken.get()];
        self.taken.set(self.taken.get() + 1);
        match (self.given.get(name), filler) {
            (Some(json), _) => seed.deserialize(*json),
            (None, Filler::Example(json)) => seed.deserialize(json),
            (None, Filler::Found(picks)) => seed.deserialize(Sample(&RefCell::new(picks.clone()))),
        }
    }
}

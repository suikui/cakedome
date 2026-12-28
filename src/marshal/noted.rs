//! A JSON value that notes, while it is read, what the error of an input needs and the error of
//! serde does not tell.

use std::cell::Cell;

use serde::de::{DeserializeSeed, Deserializer, Error as _, SeqAccess, Visitor};
use serde_json::{Error, Value as Json};

#[derive(Default)]
pub(super) struct Note {
    /// The names of an enum, when the value is none of them.
    pub(super) choices: Cell<Option<&'static [&'static str]>>,
    /// The position of the element being read.
    pub(super) index: Cell<Option<usize>>,
}

/// The value of a column or an element of its array. What is in a struct, a tuple or an array
/// inside the array is read without notes.
#[derive(Clone, Copy)]
pub(super) struct Noted<'a> {
    json: &'a Json,
    note: &'a Note,
    is_element: bool,
}

impl<'a> Noted<'a> {
    pub(super) fn new(json: &'a Json, note: &'a Note) -> Self {
        Self {
            json,
            note,
            is_element: false,
        }
    }
}

macro_rules! read_without_notes {
    ($($method:ident)*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
            self.json.$method(visitor)
        }
    )*};
}

impl<'de> Deserializer<'de> for Noted<'de> {
    type Error = Error;

    read_without_notes! {
        deserialize_any deserialize_bool deserialize_i8 deserialize_i16 deserialize_i32
        deserialize_i64 deserialize_i128 deserialize_u8 deserialize_u16 deserialize_u32
        deserialize_u64 deserialize_u128 deserialize_f32 deserialize_f64 deserialize_char
        deserialize_str deserialize_string deserialize_bytes deserialize_byte_buf deserialize_unit
        deserialize_map deserialize_identifier deserialize_ignored_any
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        if self.json.is_null() {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.json.deserialize_unit_struct(name, visitor)
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, Error> {
        self.json.deserialize_tuple(len, visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.json.deserialize_tuple_struct(name, len, visitor)
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        self.json.deserialize_struct(name, fields, visitor)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        choices: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        let is_choice = |name: &String| choices.contains(&name.as_str());
        let named = match self.json {
            Json::String(name) => is_choice(name),
            // A choice with a value of its own.
            Json::Object(object) => object.len() == 1 && object.keys().all(is_choice),
            _ => false,
        };
        if !named {
            self.note.choices.set(Some(choices));
        }
        self.json.deserialize_enum(name, choices, visitor)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        let (Json::Array(items), false) = (self.json, self.is_element) else {
            return self.json.deserialize_seq(visitor);
        };
        let mut elements = Elements {
            items,
            next: 0,
            note: self.note,
        };
        let value = visitor.visit_seq(&mut elements)?;
        self.note.index.set(None);
        if elements.next < items.len() {
            return Err(Error::invalid_length(
                items.len(),
                &"fewer elements in array",
            ));
        }
        Ok(value)
    }
}

struct Elements<'a> {
    items: &'a [Json],
    next: usize,
    note: &'a Note,
}

impl<'de> SeqAccess<'de> for Elements<'de> {
    type Error = Error;

    fn next_element_seed<S: DeserializeSeed<'de>>(
        &mut self,
        seed: S,
    ) -> Result<Option<S::Value>, Error> {
        self.note.choices.set(None);
        let Some(json) = self.items.get(self.next) else {
            self.note.index.set(None);
            return Ok(None);
        };
        self.note.index.set(Some(self.next));
        self.next += 1;
        seed.deserialize(Noted {
            json,
            note: self.note,
            is_element: true,
        })
        .map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.items.len() - self.next)
    }
}

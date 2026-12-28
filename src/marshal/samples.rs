//! Values that stand in for the columns an input leaves out, so that the serde of the Model can
//! read a part of a row. They are found by trying, and never saved.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use sea_orm::{ActiveModelTrait, IdenStatic, IntoActiveModel, Iterable};
use serde::de::{
    DeserializeOwned, DeserializeSeed, Deserializer, IntoDeserializer, MapAccess, SeqAccess,
    Visitor,
};
use serde::forward_to_deserialize_any;
use serde_json::{Error, Map, Value as Json};

use super::model::{Source, field_names, read_field, read_name, read_row};
use super::noted::{Note, Noted};
use super::row_json;
use crate::dome::DomeEntity;
use crate::json::JOIN_DATA_KEY;
use crate::meta::FieldMeta;
use crate::registry::EntityMeta;

/// The most values tried for one column.
const MOST_TRIES: usize = 2_000;

/// One sample for each field of a Model.
pub(crate) struct Samples {
    fields: Vec<(&'static str, Filler)>,
    /// The columns whose Rust type holds no NULL.
    without_null: HashSet<&'static str>,
}

pub(super) enum Filler {
    /// From `DomeConfig::json_example`.
    Example(Json),
    Found(Picks),
}

impl Samples {
    /// Finds a sample for each column of `meta`, and checks with them that cakedome can follow the
    /// serde of the Model. `Err` is the message for the developer.
    pub(crate) fn find<E: DomeEntity>(meta: &EntityMeta) -> Result<Self, String> {
        let dome = &meta.name;
        let Some(names) = field_names::<E::Model>() else {
            return Err(format!(
                "{dome}: the Model must be deserialized as a struct, without serde(flatten) or a conversion of the whole Model"
            ));
        };
        check_json_keys(meta)?;
        let mut fields = Vec::new();
        for field in meta.fields.iter().filter(|f| f.deserialized) {
            let filler = Filler::of_column::<E::Model>(field)
                .map_err(|reason| format!("{dome}.{}: {reason}", field.name))?;
            fields.push((field.json_key, filler));
        }
        let no_columns: Vec<&'static str> = names
            .iter()
            .copied()
            .filter(|name| !is_column(meta, name))
            .collect();
        let aliases = aliases_of_columns::<E::Model>(&no_columns, &mut fields);
        add_other_fields::<E::Model>(&no_columns, &mut fields);
        let (model, _) = read_row::<E::Model>(&fields, &HashMap::new());
        let model = model.map_err(|e| {
            format!("{dome}: the Model cannot be made from a sample of each column: {e}")
        })?;
        check_names(meta, names, &aliases, &row_json(dome, &model)?)?;
        Ok(Self {
            fields,
            without_null: columns_without_null::<E>(model),
        })
    }

    /// Whether both the table and the Rust type take NULL.
    pub(crate) fn is_nullable(&self, field: &FieldMeta) -> bool {
        field.nullable && !self.without_null.contains(field.name)
    }

    /// Makes a Model of the values `given` by their JSON keys, and a sample for every other field.
    pub(super) fn fill<M: DeserializeOwned>(
        &self,
        given: &HashMap<&'static str, &Json>,
    ) -> Result<M, Error> {
        read_row(&self.fields, given).0
    }
}

/// Refuses a column whose JSON key is reserved or that of another column.
fn check_json_keys(meta: &EntityMeta) -> Result<(), String> {
    let dome = &meta.name;
    let mut keys = HashMap::new();
    for field in &meta.fields {
        if field.json_key == JOIN_DATA_KEY {
            return Err(format!(
                "{dome}: the column {} has the key {JOIN_DATA_KEY} in JSON, which is reserved for the join row of a many-to-many",
                field.name
            ));
        }
        // The permissions of one column would decide on the value of the other.
        if let Some(other) = keys.insert(field.json_key, field.name) {
            return Err(format!(
                "{dome}: the columns {other} and {} have the same key {} in JSON",
                field.name, field.json_key
            ));
        }
    }
    Ok(())
}

fn is_column(meta: &EntityMeta, json_key: &str) -> bool {
    meta.fields.iter().any(|f| f.json_key == json_key)
}

/// Returns those of `names`, which are no JSON keys of columns, that serde takes for a column in
/// `fields`. `fields` is left as it was.
fn aliases_of_columns<M: DeserializeOwned>(
    names: &[&'static str],
    fields: &mut Vec<(&'static str, Filler)>,
) -> Vec<&'static str> {
    // serde refuses a field that is given twice, before it reads the second value.
    let mut aliases = Vec::new();
    for &name in names {
        fields.push((name, Filler::Example(Json::Null)));
        let (_, taken) = read_row::<M>(fields, &HashMap::new());
        if taken < fields.len() {
            aliases.push(name);
        }
        fields.pop();
    }
    aliases
}

/// Adds to `fields` a sample for each of `names`, which are no JSON keys of columns, where the Model
/// takes one.
fn add_other_fields<M: DeserializeOwned>(
    names: &[&'static str],
    fields: &mut Vec<(&'static str, Filler)>,
) {
    for &name in names {
        // An alias of a field before it, or a field that is no column, which may have no sample
        // if it has a default.
        if let Some(filler) = Filler::found::<M>(name) {
            fields.push((name, filler));
            let (_, taken) = read_row::<M>(fields, &HashMap::new());
            if taken < fields.len() {
                fields.pop();
            }
        }
    }
}

/// Checks that serde and `ColumnTrait::json_key` name the columns alike. `names` are those that the
/// Model is deserialized with, `aliases` those of them that are another name of a column, and `json` is
/// a row as it is serialized.
fn check_names(
    meta: &EntityMeta,
    names: &[&str],
    aliases: &[&str],
    json: &Map<String, Json>,
) -> Result<(), String> {
    let dome = &meta.name;
    let is_column = |key: &str| is_column(meta, key);
    let is_alias = |key: &str| aliases.contains(&key);
    let keys = || json.keys().map(String::as_str).chain(names.iter().copied());
    for field in &meta.fields {
        let json_key = field.json_key;
        if keys().any(|key| key == json_key) {
            continue;
        }
        // serde and SeaORM make the names of `rename_all` in different ways: SeaORM drops a `_`
        // at an end. The column would be missing from the JSON without an error.
        let is_misnamed =
            |key: &&str| !is_column(key) && !is_alias(key) && is_same_word(key, json_key);
        if let Some(key) = keys().find(is_misnamed) {
            return Err(format!(
                "{dome}: the Model has the key {key} in JSON for the column {}, but its ColumnTrait::json_key is {json_key}; write #[serde(rename = \"{key}\")] on the field",
                field.name
            ));
        }
    }
    if let Some(key) = json
        .keys()
        .find(|key| !is_column(key) && (is_alias(key) || !names.contains(&key.as_str())))
    {
        return Err(format!(
            "{dome}: the Model is serialized with the key {key}, which is no column; use the same names to serialize and to deserialize"
        ));
    }
    Ok(())
}

/// The columns of `model` whose Rust type holds no NULL.
fn columns_without_null<E: DomeEntity>(model: E::Model) -> HashSet<&'static str> {
    let mut am = model.into_active_model();
    E::Column::iter()
        .filter(|&column| {
            let null = am.get(column).into_value().map(|value| value.as_null());
            null.is_some_and(|null| am.try_set(column, null).is_err())
        })
        .map(|column| column.as_str())
        .collect()
}

/// Whether the names differ only in `_`, `-` and the case.
fn is_same_word(a: &str, b: &str) -> bool {
    let letters = |name: &str| name.replace(['_', '-'], "").to_lowercase();
    letters(a) == letters(b)
}

impl Filler {
    /// `Err` tells what is wrong with the column.
    fn of_column<M: DeserializeOwned>(field: &FieldMeta) -> Result<Self, String> {
        let Some(example) = &field.example else {
            return Self::found::<M>(field.json_key).ok_or_else(|| {
                "no sample passes the Deserialize of this column; give a value that does with DomeConfig::json_example".to_string()
            });
        };
        let note = Note::default();
        read_field::<M>(field.json_key, Source::Json(Noted::new(example, &note))).map_err(|e| {
            format!("the json_example does not pass the Deserialize of this column: {e}")
        })?;
        Ok(Self::Example(example.clone()))
    }

    fn found<M: DeserializeOwned>(name: &'static str) -> Option<Self> {
        let picks = RefCell::new(Picks::default());
        for _ in 0..MOST_TRIES {
            if read_field::<M>(name, Source::Sample(&picks)).is_ok() {
                let mut picks = picks.into_inner();
                picks.next = 0;
                return Some(Self::Found(picks));
            }
            if !picks.borrow_mut().advance() {
                break;
            }
        }
        None
    }
}

/// The candidate chosen for each value inside a sample, in the order they are read, and how many
/// candidates there are.
#[derive(Clone, Default)]
pub(super) struct Picks {
    chosen: Vec<(usize, usize)>,
    /// The value that is read next.
    next: usize,
}

impl Picks {
    /// Returns the candidate for the next value, the first of `candidates` if it is a new one.
    fn pick(&mut self, candidates: usize) -> usize {
        if self.next == self.chosen.len() {
            self.chosen.push((0, candidates));
        }
        self.next += 1;
        self.chosen[self.next - 1].0
    }

    /// Goes on to the next combination after a failure, and returns false after the last one. The
    /// value read last is the one that failed, so its candidate changes first.
    fn advance(&mut self) -> bool {
        self.chosen.truncate(self.next);
        self.next = 0;
        while let Some((chosen, candidates)) = self.chosen.pop() {
            if chosen + 1 < candidates {
                self.chosen.push((chosen + 1, candidates));
                return true;
            }
        }
        false
    }
}

const TEXTS: [&str; 7] = [
    "",
    "1970-01-01",
    "1970-01-01T00:00:00Z",
    "1970-01-01T00:00:00",
    "00:00:00",
    "00000000-0000-0000-0000-000000000000",
    "0",
];

/// Gives a value of whichever type is asked for.
#[derive(Clone, Copy)]
pub(super) struct Sample<'a>(pub(super) &'a RefCell<Picks>);

impl<'a> Sample<'a> {
    fn pick(self, candidates: usize) -> usize {
        self.0.borrow_mut().pick(candidates)
    }

    fn text(self) -> &'static str {
        TEXTS[self.pick(TEXTS.len())]
    }

    fn elements(self, len: usize) -> SampleElements<'a> {
        SampleElements { len, sample: self }
    }

    fn fields(self, names: &'static [&'static str]) -> SampleFields<'a> {
        SampleFields {
            names,
            sample: self,
        }
    }
}

macro_rules! zero_or_one {
    ($($method:ident $visit:ident $t:ty,)*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
            visitor.$visit(self.pick(2) as $t)
        }
    )*};
}

impl<'de> Deserializer<'de> for Sample<'_> {
    type Error = Error;

    zero_or_one! {
        deserialize_i8 visit_i8 i8,
        deserialize_i16 visit_i16 i16,
        deserialize_i32 visit_i32 i32,
        deserialize_i64 visit_i64 i64,
        deserialize_u8 visit_u8 u8,
        deserialize_u16 visit_u16 u16,
        deserialize_u32 visit_u32 u32,
        deserialize_u64 visit_u64 u64,
        deserialize_f32 visit_f32 f32,
        deserialize_f64 visit_f64 f64,
    }

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self.pick(3 + TEXTS.len()) {
            0 => visitor.visit_unit(),
            1 => visitor.visit_i64(0),
            2 => visitor.visit_map(self.fields(&[])),
            n => visitor.visit_str(TEXTS[n - 3]),
        }
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_bool(self.pick(2) == 1)
    }

    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_char('a')
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_str(self.text())
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_str(self.text())
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_none()
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_seq(self.elements(0))
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_seq(self.elements(len))
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Error> {
        visitor.visit_seq(self.elements(len))
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_map(self.fields(&[]))
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        names: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        visitor.visit_map(self.fields(names))
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _: &'static str,
        names: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        let name = names.get(self.pick(names.len())).copied();
        visitor.visit_enum(IntoDeserializer::<Error>::into_deserializer(
            name.unwrap_or_default(),
        ))
    }

    forward_to_deserialize_any! { bytes byte_buf unit unit_struct identifier ignored_any }
}

struct SampleElements<'a> {
    len: usize,
    sample: Sample<'a>,
}

impl<'de> SeqAccess<'de> for SampleElements<'_> {
    type Error = Error;

    fn next_element_seed<S: DeserializeSeed<'de>>(
        &mut self,
        seed: S,
    ) -> Result<Option<S::Value>, Error> {
        if self.len == 0 {
            return Ok(None);
        }
        self.len -= 1;
        seed.deserialize(self.sample).map(Some)
    }
}

struct SampleFields<'a> {
    names: &'static [&'static str],
    sample: Sample<'a>,
}

impl<'de> MapAccess<'de> for SampleFields<'_> {
    type Error = Error;

    fn next_key_seed<S: DeserializeSeed<'de>>(
        &mut self,
        seed: S,
    ) -> Result<Option<S::Value>, Error> {
        while let Some((name, rest)) = self.names.split_first() {
            self.names = rest;
            // The second candidate leaves the name out: an alias of a field before it is refused.
            if self.sample.pick(2) == 0 {
                return read_name(seed, name).map(Some);
            }
        }
        Ok(None)
    }

    fn next_value_seed<S: DeserializeSeed<'de>>(&mut self, seed: S) -> Result<S::Value, Error> {
        seed.deserialize(self.sample)
    }
}

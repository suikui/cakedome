//! How many targets a `HasOf` has: `Many` (hasMany) or `One` (hasOne), and the shape of what they
//! load.

use std::collections::HashMap;

use super::load::first_by_key;
use super::{AssociationType, RelationKind};
use crate::key::RowKey;

mod sealed {
    pub trait Sealed {}
}

/// Marker for hasMany.
#[derive(Clone, Copy, Debug)]
pub struct Many;

/// Marker for hasOne.
#[derive(Clone, Copy, Debug)]
pub struct One;

impl sealed::Sealed for Many {}
impl sealed::Sealed for One {}

/// Number of targets of a `HasOf` declaration. Sealed: cannot be implemented outside cakedome.
pub trait Arity: sealed::Sealed + Copy + Send + Sync + 'static {
    const KIND: RelationKind;
    const TYPE: AssociationType;
    const NAME: &'static str;

    /// Result shape of `Loadable::load`: parent value to children (`Many`) or to one row (`One`).
    type Grouped<K: RowKey, M: Send>: Send;

    /// Groups the rows `found` by parent value. `Many` seeds every parent with an empty list;
    /// `One` keeps the first row per parent.
    fn group<K: RowKey, M: Send>(
        parents: &[K],
        found: Vec<M>,
        key_of: impl Fn(&M) -> Option<K>,
    ) -> Self::Grouped<K, M>;

    fn rows_of<K: RowKey, M: Clone + Send>(grouped: &Self::Grouped<K, M>, key: &K) -> Vec<M>;

    /// Value stored in `Loaded`: `Vec<X>` for `Many`, `Option<X>` for `One`.
    type Value<X: Send + Sync + 'static>: Send + Sync + 'static;
    /// Type returned by `related`: `&[X]` for `Many`, `Option<&X>` for `One`.
    type Ref<'a, X: Send + Sync + 'static>;

    fn collect<X: Send + Sync + 'static>(rows: Vec<X>) -> Self::Value<X>;

    fn pick<X: Send + Sync + 'static>(value: &Self::Value<X>) -> Self::Ref<'_, X>;
}

impl Arity for Many {
    const KIND: RelationKind = RelationKind::HasMany;
    const TYPE: AssociationType = AssociationType::OneToMany;
    const NAME: &'static str = "HasManyOf";

    type Grouped<K: RowKey, M: Send> = HashMap<K, Vec<M>>;

    fn group<K: RowKey, M: Send>(
        parents: &[K],
        found: Vec<M>,
        key_of: impl Fn(&M) -> Option<K>,
    ) -> Self::Grouped<K, M> {
        let mut grouped: HashMap<K, Vec<M>> =
            parents.iter().map(|id| (id.clone(), Vec::new())).collect();
        for m in found {
            if let Some(parent) = key_of(&m)
                && let Some(list) = grouped.get_mut(&parent)
            {
                list.push(m);
            }
        }
        grouped
    }

    fn rows_of<K: RowKey, M: Clone + Send>(grouped: &Self::Grouped<K, M>, key: &K) -> Vec<M> {
        grouped.get(key).cloned().unwrap_or_default()
    }

    type Value<X: Send + Sync + 'static> = Vec<X>;
    type Ref<'a, X: Send + Sync + 'static> = &'a [X];

    fn collect<X: Send + Sync + 'static>(rows: Vec<X>) -> Self::Value<X> {
        rows
    }

    fn pick<X: Send + Sync + 'static>(value: &Self::Value<X>) -> Self::Ref<'_, X> {
        value
    }
}

impl Arity for One {
    const KIND: RelationKind = RelationKind::HasOne;
    const TYPE: AssociationType = AssociationType::OneToOne;
    const NAME: &'static str = "HasOneOf";

    type Grouped<K: RowKey, M: Send> = HashMap<K, M>;

    fn group<K: RowKey, M: Send>(
        _parents: &[K],
        found: Vec<M>,
        key_of: impl Fn(&M) -> Option<K>,
    ) -> Self::Grouped<K, M> {
        first_by_key(found, key_of)
    }

    fn rows_of<K: RowKey, M: Clone + Send>(grouped: &Self::Grouped<K, M>, key: &K) -> Vec<M> {
        grouped.get(key).cloned().into_iter().collect()
    }

    type Value<X: Send + Sync + 'static> = Option<X>;
    type Ref<'a, X: Send + Sync + 'static> = Option<&'a X>;

    fn collect<X: Send + Sync + 'static>(rows: Vec<X>) -> Self::Value<X> {
        rows.into_iter().next()
    }

    fn pick<X: Send + Sync + 'static>(value: &Self::Value<X>) -> Self::Ref<'_, X> {
        value.as_ref()
    }
}

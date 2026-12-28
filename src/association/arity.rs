//! How many targets a `HasOf` has: `Many` (hasMany) or `One` (hasOne), and the shape of what they
//! load.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use super::RelationKind;
use super::load::Targets;
use crate::key::ColumnKey;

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
    const NAME: &'static str;

    /// Result shape of `Repo::load`: parent value to children (`Many`) or to one row (`One`).
    type Grouped<K: ColumnKey, M: Send>: Send;

    /// The targets by value. `Many` has an entry for the value of each row, empty without a target,
    /// and none for another value; `One` has the first target of each value read.
    #[doc(hidden)]
    fn grouped<K: ColumnKey, M: Send>(targets: Targets<K, M>) -> Self::Grouped<K, M>;

    /// Value stored in `Loaded`: `Vec<X>` for `Many`, `Option<X>` for `One`.
    type Value<X: Send + Sync + 'static>: Send + Sync + 'static;
    /// Type returned by `related`: `&[X]` for `Many`, `Option<&X>` for `One`.
    type Ref<'a, X: Send + Sync + 'static>;

    #[doc(hidden)]
    fn collect<X: Send + Sync + 'static>(rows: Vec<X>) -> Self::Value<X>;

    #[doc(hidden)]
    fn pick<X: Send + Sync + 'static>(value: &Self::Value<X>) -> Self::Ref<'_, X>;
}

impl Arity for Many {
    const KIND: RelationKind = RelationKind::HasMany;
    const NAME: &'static str = "HasManyOf";

    type Grouped<K: ColumnKey, M: Send> = HashMap<K, Vec<M>>;

    fn grouped<K: ColumnKey, M: Send>(targets: Targets<K, M>) -> Self::Grouped<K, M> {
        let Targets { keys, mut by_key } = targets;
        let mut grouped = HashMap::new();
        for key in keys.into_iter().flatten() {
            if let Entry::Vacant(entry) = grouped.entry(key) {
                let found = by_key.remove(entry.key()).unwrap_or_default();
                entry.insert(found.into_iter().map(|l| l.target).collect());
            }
        }
        grouped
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
    const NAME: &'static str = "HasOneOf";

    type Grouped<K: ColumnKey, M: Send> = HashMap<K, M>;

    fn grouped<K: ColumnKey, M: Send>(targets: Targets<K, M>) -> Self::Grouped<K, M> {
        targets
            .by_key
            .into_iter()
            .filter_map(|(key, found)| Some((key, found.into_iter().next()?.target)))
            .collect()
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

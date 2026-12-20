//! `SchemaRefs`, the belongsTo a Dome chooses for the `reference` of its schema foreign keys.

use std::any::Any;
use std::collections::HashMap;
use std::marker::PhantomData;

use sea_orm::{DbErr, IdenStatic};

use crate::association::{Association, BelongsToOf};
use crate::dome::Dome;
use crate::key::RowKey;
use crate::registry::EntityMeta;
use crate::repo::RepoError;

/// The belongsTo each schema foreign key refers to, returned by `Dome::schema_refs`.
///
/// ```text
/// SchemaRefs::new().reference(Self::CORPORATE_CUSTOMER)
/// ```
pub struct SchemaRefs<D: Dome> {
    choices: Vec<Choice>,
    _dome: PhantomData<fn() -> D>,
}

struct Choice {
    column: &'static str,
    name: &'static str,
    // Whether a registered association has the type of the declaration passed to `reference`.
    declared: fn(&dyn Association) -> bool,
}

impl<D: Dome> SchemaRefs<D> {
    /// Chooses no association.
    pub fn new() -> Self {
        Self {
            choices: Vec::new(),
            _dome: PhantomData,
        }
    }

    /// Makes the foreign key of `association` refer to it. A later call on the same foreign key
    /// replaces the earlier one.
    pub fn reference<T: Dome, K: RowKey>(mut self, association: BelongsToOf<D, T, K>) -> Self {
        let column = association.foreign_key().as_str();
        self.choices.retain(|c| c.column != column);
        self.choices.push(Choice {
            column,
            name: association.name(),
            declared: is_a::<BelongsToOf<D, T, K>>,
        });
        self
    }

    /// Checks each choice against the associations registered on `meta` and returns the association
    /// name by foreign key column.
    pub(crate) fn resolve(
        self,
        meta: &EntityMeta,
    ) -> Result<HashMap<&'static str, &'static str>, RepoError> {
        let mut chosen = HashMap::new();
        for choice in self.choices {
            let name = choice.name;
            let Some(relation) = meta.relations.iter().find(|r| r.name() == name) else {
                return Err(mismatch(
                    meta,
                    name,
                    "no association with that name is registered",
                ));
            };
            if !(choice.declared)(relation.as_ref()) {
                return Err(mismatch(meta, name, "the kind or type differs"));
            }
            if relation.owner_foreign_key() != Some(choice.column) {
                return Err(mismatch(meta, name, "the foreign key differs"));
            }
            chosen.insert(choice.column, name);
        }
        Ok(chosen)
    }
}

impl<D: Dome> Default for SchemaRefs<D> {
    fn default() -> Self {
        Self::new()
    }
}

fn is_a<A: Any>(relation: &dyn Association) -> bool {
    relation.as_any().is::<A>()
}

fn mismatch(meta: &EntityMeta, name: &str, reason: &str) -> RepoError {
    RepoError::Db(DbErr::Custom(format!(
        "{}: schema_refs: association {name} does not match the registration ({reason})",
        meta.name
    )))
}

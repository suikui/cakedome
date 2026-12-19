//! Notifying the change observers of a saved or deleted row.

use super::Repo;
use crate::context::Context;
use crate::dome::Dome;
use crate::key::{Key, RowKey};
use crate::observer::{Change, ChangeKind};
use crate::repo::{RepoEntity, RepoError};

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: RepoEntity,
{
    pub(super) async fn notify(
        &self,
        ctx: &Context,
        kind: ChangeKind,
        id: Key<D>,
        before: Option<&E::Model>,
        after: Option<&E::Model>,
    ) -> Result<(), RepoError> {
        let observers = ctx.registry().observers_of::<E>();
        if observers.is_empty() {
            return Ok(());
        }
        let meta = ctx
            .registry()
            .meta_of::<E>()
            .ok_or_else(|| RepoError::NotRegistered(std::any::type_name::<E>().to_string()))?;
        let before = before.map(|m| crate::marshal::to_json::<E>(&meta.fields, m, |_| true));
        let after = after.map(|m| crate::marshal::to_json::<E>(&meta.fields, m, |_| true));
        let change = Change {
            table: &meta.name,
            id: id.into_row_id(),
            kind,
            before: before.as_ref(),
            after: after.as_ref(),
        };
        for observer in &observers {
            observer.on_change(ctx, &change).await?;
        }
        Ok(())
    }
}

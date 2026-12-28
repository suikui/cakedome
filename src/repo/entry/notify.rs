//! What follows a write: the after hook of the Dome, then the change observers.

use super::{Repo, key_of};
use crate::dome::{Dome, DomeEntity};
use crate::key::RowKey;
use crate::marshal::{WriteMode, to_json};
use crate::observer::{Change, ChangeKind};
use crate::repo::RepoError;
use crate::row::ModelOf;

/// A row that was written, before and after as far as the hooks and the observers see it.
pub(super) enum Written<'a, D: Dome> {
    Added(&'a ModelOf<D>),
    Edited {
        before: &'a ModelOf<D>,
        after: &'a ModelOf<D>,
    },
    Deleted(&'a ModelOf<D>),
    Restored(&'a ModelOf<D>),
}

impl<'c, D, E> Repo<'c, D>
where
    D: Dome<Entity = E>,
    E: DomeEntity,
{
    pub(super) async fn finish(&self, dome: &D, written: Written<'_, D>) -> Result<(), RepoError> {
        let ctx = self.ctx;
        let (kind, row, before, after) = match written {
            Written::Added(row) => {
                dome.after_save(ctx, row, WriteMode::Add, None).await?;
                (ChangeKind::Add, row, None, Some(row))
            }
            Written::Edited { before, after } => {
                dome.after_save(ctx, after, WriteMode::Edit, Some(before))
                    .await?;
                (ChangeKind::Edit, after, Some(before), Some(after))
            }
            Written::Deleted(row) => {
                dome.after_delete(ctx, row).await?;
                (ChangeKind::Delete, row, Some(row), None)
            }
            Written::Restored(row) => {
                dome.after_restore(ctx, row).await?;
                (ChangeKind::Restore, row, None, Some(row))
            }
        };
        let observers = ctx.registry().observers();
        if observers.is_empty() {
            return Ok(());
        }
        let meta = ctx.registry().registered_meta::<D>()?;
        let json = |row: Option<&E::Model>| row.map(|m| to_json(meta, m, |_| true)).transpose();
        let before = json(before)?;
        let after = json(after)?;
        let change = Change {
            dome: &meta.name,
            id: key_of::<D>(row)?.into_row_id(),
            kind,
            before: before.as_ref(),
            after: after.as_ref(),
        };
        for observer in observers {
            observer.on_change(ctx, &change).await?;
        }
        Ok(())
    }
}

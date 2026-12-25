//! Per-row counts of a hasMany or hasOne association, read for `with_count` and `with_exists`.

use std::any::TypeId;
use std::collections::HashMap;
use std::sync::Arc;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::{Alias, Expr, ExprTrait, JoinType, Query, SelectStatement, ValueType};
use sea_orm::{ConnectionTrait, DbErr, EntityName, ModelTrait, Value as DbValue};

use super::{Loaded, RepoError};
use crate::association::{Arity, HasOf, registered_declaration};
use crate::context::Context;
use crate::dome::Dome;
use crate::key::{Key, KeyKind, RowKey};
use crate::row::{IN_LIST_MAX, ModelOf, key_value, primary_column, row_key};

/// Counts the rows of a hasMany or hasOne association per parent row, for `with_count` and
/// `with_exists`.
#[async_trait]
pub(super) trait ErasedAggregate<D: Dome>: Send + Sync {
    /// Returns the number of visible children per row, in the order of `rows`.
    async fn counts(
        &self,
        ctx: &Context,
        rows: &[Loaded<ModelOf<D>>],
    ) -> Result<Vec<u64>, RepoError>;
}

#[async_trait]
impl<D: Dome, T: Dome, K: RowKey, C: Arity> ErasedAggregate<D> for HasOf<D, T, K, C> {
    async fn counts(
        &self,
        ctx: &Context,
        rows: &[Loaded<ModelOf<D>>],
    ) -> Result<Vec<u64>, RepoError> {
        let registered = registered_declaration::<D, Self>(ctx, self.name())?;
        let binding = registered.binding_column();
        let keys: Vec<Option<K>> = rows.iter().map(|r| key_value(r.model(), binding)).collect();
        if keys.iter().all(Option::is_none) {
            return Ok(vec![0; rows.len()]);
        }
        let foreign_key = registered.foreign_key();
        let condition = registered.association_query(ctx).await?.condition;
        let mut find = ctx.repo::<T>().find().for_association();
        if let Some(condition) = condition {
            find = find.filter(condition);
        }
        let children = find.subquery(foreign_key).await?;
        let primary = primary_column::<D>();
        let ids: Vec<DbValue> = rows
            .iter()
            .zip(&keys)
            .filter(|(_, key)| key.is_some())
            .map(|(row, _)| row.model().get(primary))
            .collect();

        // The DB matches the children to the rows on the parent's column, which is on the left as
        // in `has`. The children are not narrowed by the keys read: those may have changed, and
        // binding them again doubles the values. The parent table is aliased in case it is also the
        // child table.
        let parent = Alias::new("cakedome_parent");
        let child = Alias::new("cakedome_children");
        let mut counts: HashMap<Key<D>, u64> = HashMap::new();
        for ids in ids.chunks(IN_LIST_MAX) {
            let mut statement = Query::select();
            statement
                .column((parent.clone(), primary))
                .expr(Expr::cust("COUNT(*)"))
                .from_as(D::Entity::default().table_ref(), parent.clone())
                .join_subquery(
                    JoinType::InnerJoin,
                    children.clone(),
                    child.clone(),
                    Expr::col((parent.clone(), binding)).equals((child.clone(), foreign_key)),
                )
                .and_where(Expr::col((parent.clone(), primary)).is_in(ids.iter().cloned()))
                .group_by_col((parent.clone(), primary));
            counts.extend(counts_by_id::<Key<D>>(ctx, &statement).await?);
        }
        Ok(rows
            .iter()
            .map(|row| {
                row_key::<D>(row.model())
                    .and_then(|id| counts.get(&id))
                    .copied()
                    .unwrap_or(0)
            })
            .collect())
    }
}

/// Reads `(primary key, count)` rows into a map.
async fn counts_by_id<K: RowKey>(
    ctx: &Context,
    statement: &SelectStatement,
) -> Result<HashMap<K, u64>, RepoError> {
    let rows = ctx.repo_conn().await?.query_all(statement).await?;
    rows.iter()
        .map(|row| {
            let id: DbValue = match K::KIND {
                KeyKind::BigInteger => row.try_get_by_index::<i64>(0)?.into(),
                KeyKind::Integer => row.try_get_by_index::<i32>(0)?.into(),
                KeyKind::Uuid => row.try_get_by_index::<uuid::Uuid>(0)?.into(),
                KeyKind::String => row.try_get_by_index::<String>(0)?.into(),
            };
            let id = <K as ValueType>::try_from(id)
                .map_err(|e| DbErr::Type(format!("aggregate key: {e}")))?;
            let count: i64 = row.try_get_by_index(1)?;
            Ok((
                id,
                <u64 as TryFrom<i64>>::try_from(count).unwrap_or_default(),
            ))
        })
        .collect()
}

/// One aggregate statement, shared by `with_count` and `with_exists` on the same declaration.
pub(super) struct Aggregate<D: Dome> {
    pub(super) name: &'static str,
    pub(super) declaration: TypeId,
    pub(super) aggregate: Arc<dyn ErasedAggregate<D>>,
    pub(super) count: bool,
    pub(super) exists: bool,
}

impl<D: Dome> Clone for Aggregate<D> {
    fn clone(&self) -> Self {
        Self {
            name: self.name,
            declaration: self.declaration,
            aggregate: Arc::clone(&self.aggregate),
            count: self.count,
            exists: self.exists,
        }
    }
}

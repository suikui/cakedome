//! Per-row counts of a hasMany or hasOne association, read for `with_count` and `with_exists`.

use std::any::TypeId;
use std::collections::HashMap;
use std::sync::Arc;

use sea_orm::prelude::async_trait::async_trait;
use sea_orm::sea_query::{Alias, Expr, ExprTrait, JoinType, Query, SelectStatement};
use sea_orm::{ConnectionTrait, DbErr, EntityName, QueryResult, Value as DbValue};

use super::{Loaded, RepoError};
use crate::association::{Arity, HasOf, registered_declaration};
use crate::context::Context;
use crate::dome::Dome;
use crate::key::{ColumnKey, Key, KeyKind, RowKey};
use crate::row::{ColumnOf, ModelOf, has_one_of, key_value, primary_columns, row_key};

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
impl<D: Dome, T: Dome, K: ColumnKey, C: Arity> ErasedAggregate<D> for HasOf<D, T, K, C> {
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
        let ids: Vec<Key<D>> = rows
            .iter()
            .zip(&keys)
            .filter(|(_, key)| key.is_some())
            .filter_map(|(row, _)| row_key::<D>(row.model()))
            .collect();

        // The DB matches the children to the rows on the parent's column, which is on the left as
        // in `has`. The children are not narrowed by the keys read: those may have changed, and
        // binding them again doubles the values. The parent table is aliased in case it is also the
        // child table.
        let parent = Alias::new("cakedome_parent");
        let child = Alias::new("cakedome_children");
        let of_parent = |column: ColumnOf<D>| Expr::col((parent.clone(), column));
        let mut counts: HashMap<Key<D>, u64> = HashMap::new();
        for among in has_one_of::<D>(&ids, of_parent) {
            let mut statement = Query::select();
            statement
                .exprs(primary_columns::<D>().map(of_parent))
                .expr(Expr::cust("COUNT(*)"))
                .from_as(D::Entity::default().table_ref(), parent.clone())
                .join_subquery(
                    JoinType::InnerJoin,
                    children.clone(),
                    child.clone(),
                    Expr::col((parent.clone(), binding)).equals((child.clone(), foreign_key)),
                )
                .cond_where(among)
                .add_group_by(primary_columns::<D>().map(of_parent));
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

/// Reads rows of the primary key columns and a count into a map.
async fn counts_by_id<K: RowKey>(
    ctx: &Context,
    statement: &SelectStatement,
) -> Result<HashMap<K, u64>, RepoError> {
    let rows = ctx.repo_conn()?.query_all(statement).await?;
    let kinds = K::kinds();
    rows.iter()
        .map(|row| {
            let values = kinds.iter().enumerate();
            let values = values.map(|(index, kind)| key_column(row, index, *kind));
            let id = K::from_values(values.collect::<Result<_, _>>()?)
                .ok_or_else(|| DbErr::Type("aggregate key".to_string()))?;
            let count: i64 = row.try_get_by_index(kinds.len())?;
            Ok((
                id,
                <u64 as TryFrom<i64>>::try_from(count).unwrap_or_default(),
            ))
        })
        .collect()
}

fn key_column(row: &QueryResult, index: usize, kind: KeyKind) -> Result<DbValue, DbErr> {
    Ok(match kind {
        KeyKind::BigInteger => row.try_get_by_index::<i64>(index)?.into(),
        KeyKind::Integer => row.try_get_by_index::<i32>(index)?.into(),
        KeyKind::BigUnsigned => row.try_get_by_index::<u64>(index)?.into(),
        KeyKind::Unsigned => row.try_get_by_index::<u32>(index)?.into(),
        KeyKind::Uuid => row.try_get_by_index::<uuid::Uuid>(index)?.into(),
        KeyKind::String => row.try_get_by_index::<String>(index)?.into(),
    })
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

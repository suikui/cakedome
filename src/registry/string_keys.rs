//! The string columns used as keys, and the checks of `Registry::verify_keys` on them.

mod mysql;
mod postgres;
#[cfg(feature = "sqlite")]
mod sqlite;

use std::any::TypeId;

use sea_orm::{
    ConnectionTrait, DatabaseConnection, DatabaseConnectionType, DbBackend, DbErr, EntityTrait,
    QueryResult, RuntimeErr, Statement, Value,
};

use super::{Entry, Registry};
use crate::association::AssociationType;
use crate::key::KeyKind;
use crate::meta::FieldKind;
use postgres::PgCollation;

/// A string key column that the DB does not compare or store as Rust does.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct KeyColumnProblem {
    /// The DB table, as `schema.table` if the entity names a schema.
    pub table: String,
    pub column: String,
    /// What was found and what the column needs.
    pub reason: String,
}

/// The error of `Registry::verify_keys`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum VerifyKeysError {
    /// Every string key column that cannot be used, including those that do not exist.
    #[error("{}", listed(.0))]
    Columns(Vec<KeyColumnProblem>),
    #[error(transparent)]
    Db(#[from] DbErr),
}

fn listed(problems: &[KeyColumnProblem]) -> String {
    problems
        .iter()
        .map(|p| format!("{}.{}: {}", p.table, p.column, p.reason))
        .collect::<Vec<_>>()
        .join("; ")
}

#[derive(PartialEq, Eq)]
struct KeyColumn {
    entity: TypeId,
    schema: Option<String>,
    table: &'static str,
    name: &'static str,
    max_length: u32,
}

impl KeyColumn {
    fn table_label(&self) -> String {
        match &self.schema {
            Some(schema) => format!("{schema}.{}", self.table),
            None => self.table.to_string(),
        }
    }

    fn length_problem(&self, length: i64) -> Option<String> {
        (length < i64::from(self.max_length)).then(|| {
            format!(
                "the column holds {length} characters, but the entity allows {}",
                self.max_length
            )
        })
    }
}

/// The string primary keys of a registry and the string columns its associations join on.
#[derive(Default)]
pub(crate) struct StringKeys {
    columns: Vec<KeyColumn>,
    /// A foreign key column and the column it points at, as positions in `columns`.
    joins: Vec<(usize, usize)>,
}

impl StringKeys {
    /// Skips what `Registry::verify` reports: an unregistered target or join table and a missing
    /// column.
    pub(super) fn of(registry: &Registry) -> Self {
        let named = |name: &str| registry.entries.values().find(|e| e.meta.name == name);
        let mut keys = Self::default();
        for own in registry
            .order
            .iter()
            .filter_map(|id| registry.entries.get(id))
        {
            if own.meta.key == KeyKind::String {
                keys.add(own, None);
            }
            for relation in &own.meta.relations {
                let info = relation.info();
                let Some(target) = named(info.target) else {
                    continue;
                };
                match relation.association_type() {
                    AssociationType::ManyToOne => {
                        keys.join(own, info.foreign_key, target, info.binding_key);
                    }
                    AssociationType::OneToMany | AssociationType::OneToOne => {
                        keys.join(target, info.foreign_key, own, info.binding_key);
                    }
                    AssociationType::ManyToMany => {
                        let Some(through) = info.through.and_then(named) else {
                            continue;
                        };
                        keys.join(through, info.foreign_key, own, info.binding_key);
                        if let Some(foreign_key) = info.target_foreign_key {
                            keys.join(through, foreign_key, target, info.target_binding_key);
                        }
                    }
                }
            }
        }
        keys
    }

    /// Adds the column `name` (`None` is the primary key) and returns its position; `None` if it is
    /// not a string.
    fn add(&mut self, entry: &Entry, name: Option<&str>) -> Option<usize> {
        let field = entry.meta.fields.iter().find(|f| match name {
            Some(name) => f.name == name,
            None => f.primary_key,
        })?;
        let FieldKind::String { max_length } = field.kind else {
            return None;
        };
        let column = KeyColumn {
            entity: entry.repo_type.entity,
            schema: entry.schema_name.clone(),
            table: entry.table_name,
            name: field.name,
            max_length,
        };
        let known = self.columns.iter().position(|c| *c == column);
        Some(known.unwrap_or_else(|| {
            self.columns.push(column);
            self.columns.len() - 1
        }))
    }

    fn join(&mut self, from: &Entry, foreign_key: &str, to: &Entry, binding_key: Option<&str>) {
        let from = self.add(from, Some(foreign_key));
        let to = self.add(to, binding_key);
        if let (Some(from), Some(to)) = (from, to)
            && !self.joins.contains(&(from, to))
        {
            self.joins.push((from, to));
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }

    /// The string key columns of `E`, with their lengths in characters.
    pub(crate) fn columns_of<E: EntityTrait>(&self) -> impl Iterator<Item = (&'static str, u32)> {
        self.columns
            .iter()
            .filter(|c| c.entity == TypeId::of::<E>())
            .map(|c| (c.name, c.max_length))
    }

    /// Checks every column on `db`. Runs no query without columns.
    pub(super) async fn problems(
        &self,
        db: &DatabaseConnection,
    ) -> Result<Vec<KeyColumnProblem>, DbErr> {
        if self.is_empty() {
            return Ok(Vec::new());
        }
        // The backend lookup would panic.
        if matches!(db.inner, DatabaseConnectionType::Disconnected) {
            return Err(DbErr::Conn(RuntimeErr::Internal(
                "Disconnected".to_string(),
            )));
        }
        let mut checked: Vec<Result<Option<PgCollation>, String>> = Vec::new();
        for column in &self.columns {
            checked.push(match db.get_database_backend() {
                DbBackend::MySql => mysql::check(db, column).await?.map(|()| None),
                DbBackend::Postgres => postgres::check(db, column).await?.map(Some),
                #[cfg(feature = "sqlite")]
                DbBackend::Sqlite => sqlite::check(db, column).await?.map(|()| None),
                #[cfg(not(feature = "sqlite"))]
                DbBackend::Sqlite => {
                    return Err(DbErr::Custom(
                        "verify_keys: enable the cakedome feature `sqlite` for string keys on SQLite".to_string()
                    ));
                }
                other => {
                    return Err(DbErr::Custom(format!(
                        "verify_keys: string keys are not supported on {other:?}"
                    )));
                }
            });
        }
        for &(from, to) in &self.joins {
            let (Ok(Some(own)), Ok(Some(target))) = (&checked[from], &checked[to]) else {
                continue;
            };
            if own.comparable_with(target) {
                continue;
            }
            let referenced = &self.columns[to];
            checked[from] = Err(format!(
                "collation {} cannot be compared with collation {} of {}.{} (use the same one, or the default on either side)",
                own.name,
                target.name,
                referenced.table_label(),
                referenced.name
            ));
        }
        Ok(self
            .columns
            .iter()
            .zip(checked)
            .filter_map(|(column, checked)| {
                Some(KeyColumnProblem {
                    table: column.table_label(),
                    column: column.name.to_string(),
                    reason: checked.err()?,
                })
            })
            .collect())
    }
}

/// The inner `Err` is the reason the column cannot be used.
type Checked<T> = Result<Result<T, String>, DbErr>;

fn not_found<T>() -> Checked<T> {
    Ok(Err("the column was not found".to_string()))
}

async fn query_one(
    db: &DatabaseConnection,
    sql: &str,
    values: Vec<Value>,
) -> Result<Option<QueryResult>, DbErr> {
    db.query_one_raw(Statement::from_sql_and_values(
        db.get_database_backend(),
        sql,
        values,
    ))
    .await
}

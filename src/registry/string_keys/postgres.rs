//! PostgreSQL: a string key column must be varchar or text with a deterministic collation in a UTF8
//! database. The collation is returned, since a join needs comparable collations on both sides.

use sea_orm::DatabaseConnection;

use super::{Checked, KeyColumn, not_found, query_one};

pub(super) struct PgCollation {
    oid: i64,
    pub(super) name: String,
}

impl PgCollation {
    const DEFAULT_OID: i64 = 100;

    pub(super) fn comparable_with(&self, other: &Self) -> bool {
        self.oid == other.oid || [self.oid, other.oid].contains(&Self::DEFAULT_OID)
    }
}

pub(super) async fn check(db: &DatabaseConnection, column: &KeyColumn) -> Checked<PgCollation> {
    let sql = "SELECT current_setting('server_encoding'), t.typname::text, a.atttypmod, \
               a.attcollation::int8, c.collname::text, c.collisdeterministic \
               FROM pg_attribute a JOIN pg_type t ON t.oid = a.atttypid \
               LEFT JOIN pg_collation c ON c.oid = a.attcollation \
               WHERE a.attrelid = to_regclass(CASE WHEN $1::text IS NULL \
               THEN format('%I', $2::text) ELSE format('%I.%I', $1::text, $2::text) END) \
               AND a.attname = $3 AND NOT a.attisdropped";
    let values = vec![
        column.schema.clone().into(),
        column.table.into(),
        column.name.into(),
    ];
    let Some(row) = query_one(db, sql, values).await? else {
        return not_found();
    };
    let encoding: String = row.try_get_by_index(0)?;
    if encoding != "UTF8" {
        return Ok(Err(format!("database encoding {encoding} (use UTF8)")));
    }
    let type_name: String = row.try_get_by_index(1)?;
    if !["varchar", "text"].contains(&type_name.as_str()) {
        return Ok(Err(format!("type {type_name} (use varchar or text)")));
    }
    let collation = PgCollation {
        oid: row.try_get_by_index(3)?,
        name: row.try_get_by_index(4)?,
    };
    let deterministic: bool = row.try_get_by_index(5)?;
    if !deterministic {
        return Ok(Err(format!(
            "collation {} is not deterministic (use a deterministic one)",
            collation.name
        )));
    }
    // The modifier of varchar(n) is n + 4, and -1 without a length.
    let modifier: i32 = row.try_get_by_index(2)?;
    let problem = (modifier > 4)
        .then(|| column.length_problem(i64::from(modifier) - 4))
        .flatten();
    Ok(problem.map_or(Ok(collation), Err))
}

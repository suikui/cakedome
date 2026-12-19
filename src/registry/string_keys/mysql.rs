//! MySQL: a string key column must be VARCHAR with the one utf8mb4 collation that compares as Rust
//! does.

use sea_orm::DatabaseConnection;

use super::{Checked, KeyColumn, not_found, query_one};

/// The only utf8mb4 collation of MySQL that compares code points and does not pad with spaces.
const MYSQL_COLLATION: &str = "utf8mb4_0900_bin";

pub(super) async fn check(db: &DatabaseConnection, column: &KeyColumn) -> Checked<()> {
    let sql = "SELECT CAST(DATA_TYPE AS CHAR), CAST(COLLATION_NAME AS CHAR), \
               CAST(CHARACTER_MAXIMUM_LENGTH AS SIGNED) FROM information_schema.COLUMNS \
               WHERE TABLE_SCHEMA = COALESCE(?, DATABASE()) AND TABLE_NAME = ? AND COLUMN_NAME = ?";
    let values = vec![
        column.schema.clone().into(),
        column.table.into(),
        column.name.into(),
    ];
    let Some(row) = query_one(db, sql, values).await? else {
        return not_found();
    };
    let data_type: String = row.try_get_by_index(0)?;
    if data_type != "varchar" {
        return Ok(Err(format!(
            "type {data_type} (use VARCHAR with COLLATE {MYSQL_COLLATION})"
        )));
    }
    let collation: String = row.try_get_by_index(1)?;
    if collation != MYSQL_COLLATION {
        return Ok(Err(format!(
            "collation {collation} (use COLLATE {MYSQL_COLLATION})"
        )));
    }
    Ok(column
        .length_problem(row.try_get_by_index(2)?)
        .map_or(Ok(()), Err))
}

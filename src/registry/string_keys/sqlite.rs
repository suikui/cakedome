//! SQLite does not expose a column's default collation through table_xinfo.
//! An index may override that collation, so check both on the same connection.

use std::ffi::{CStr, CString};
use std::ptr;

use sea_orm::{DatabaseConnection, DatabaseConnectionType, DbErr, RuntimeErr, sqlx};

use super::{Checked, KeyColumn, not_found};

pub(super) async fn check(db: &DatabaseConnection, column: &KeyColumn) -> Checked<()> {
    if !matches!(
        db.inner,
        DatabaseConnectionType::SqlxSqlitePoolConnection(_)
    ) {
        return Err(DbErr::Custom(
            "verify_keys requires a SQLite pool".to_string(),
        ));
    }
    let mut conn = db
        .get_sqlite_connection_pool()
        .acquire()
        .await
        .map_err(|e| DbErr::Conn(RuntimeErr::SqlxError(e.into())))?;

    // Reading the schema also refreshes SQLite's schema cache after DDL on another connection.
    // Only the named key columns of a PRIMARY KEY or UNIQUE index constrain equality.
    let indexes: Vec<(String, Option<String>)> = sqlx::query_as(
        r#"SELECT il.name, ix.coll
           FROM pragma_index_list(?1, ?2) AS il
           CROSS JOIN pragma_index_xinfo(il.name, ?2) AS ix
           WHERE il."unique" = 1 AND ix."key" = 1 AND ix.name = ?3 COLLATE NOCASE"#,
    )
    .bind(column.table)
    .bind(column.schema.as_deref())
    .bind(column.name)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| DbErr::Query(RuntimeErr::SqlxError(e.into())))?;

    let Some((declared, collation)) = metadata(&mut conn, column).await? else {
        return not_found();
    };
    let declared = declared.to_ascii_lowercase();
    let text_affinity = !declared.contains("int")
        && ["char", "clob", "text"]
            .iter()
            .any(|t| declared.contains(t));
    if !text_affinity {
        return Ok(Err(format!(
            "type {declared} does not have TEXT affinity (use VARCHAR or TEXT)"
        )));
    }
    if !collation.eq_ignore_ascii_case("BINARY") {
        return Ok(Err(format!("collation {collation} (use COLLATE BINARY)")));
    }
    for (index, collation) in indexes {
        let collation = collation.as_deref().unwrap_or("unknown");
        if !collation.eq_ignore_ascii_case("BINARY") {
            return Ok(Err(format!(
                "unique index {index} has collation {collation} (use COLLATE BINARY)"
            )));
        }
    }
    Ok(Ok(()))
}

/// Read and copy the declared type and collation while SQLx's worker is locked out.
async fn metadata(
    conn: &mut sqlx::SqliteConnection,
    column: &KeyColumn,
) -> Result<Option<(String, String)>, DbErr> {
    let identifier = |s: &str| {
        CString::new(s).map_err(|_| DbErr::Custom("NUL in a SQLite identifier".to_string()))
    };
    let schema = column.schema.as_deref().map(identifier).transpose()?;
    let table = identifier(column.table)?;
    let name = identifier(column.name)?;
    let mut handle = conn
        .lock_handle()
        .await
        .map_err(|e| DbErr::Conn(RuntimeErr::SqlxError(e.into())))?;
    let mut declared = ptr::null();
    let mut collation = ptr::null();
    // SAFETY: the locked handle keeps the connection alive and exclusive. The CStrings and
    // output slots live through the call. SQLite owns the returned strings until the next
    // SQLite call, so copy each non-null string before releasing the lock.
    // https://www.sqlite.org/c3ref/table_column_metadata.html
    unsafe {
        let rc = libsqlite3_sys::sqlite3_table_column_metadata(
            handle.as_raw_handle().as_ptr(),
            schema.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            table.as_ptr(),
            name.as_ptr(),
            &mut declared,
            &mut collation,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        match rc {
            libsqlite3_sys::SQLITE_OK => {
                let copy = |s: *const std::ffi::c_char| {
                    if s.is_null() {
                        String::new()
                    } else {
                        CStr::from_ptr(s).to_string_lossy().into_owned()
                    }
                };
                Ok(Some((copy(declared), copy(collation))))
            }
            libsqlite3_sys::SQLITE_ERROR => Ok(None),
            _ => Err(DbErr::Custom(format!(
                "SQLite column metadata failed with code {rc}"
            ))),
        }
    }
}

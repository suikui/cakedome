//! The databases that the tests make, each with the time in its name.

use crate::support::{STALE_AFTER_MS, TEST_DB_PREFIX, db, is_stale_test_db, test_db_created_at_ms};

#[test]
fn the_creation_time_is_read_from_a_test_db_name() {
    let name = format!("{TEST_DB_PREFIX}{}", uuid::Uuid::now_v7().simple());
    let read = test_db_created_at_ms(&name).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    assert!(now.saturating_sub(read) < 60_000);
    assert!(!is_stale_test_db(&name));
    let aged = |ms: u64| format!("{TEST_DB_PREFIX}{:012x}70008000000000000000", now - ms);
    assert!(!is_stale_test_db(&aged(STALE_AFTER_MS / 2)));
    assert!(is_stale_test_db(&aged(STALE_AFTER_MS)));
    assert_eq!(test_db_created_at_ms("cakedome_test_abc"), None);
    assert_eq!(
        test_db_created_at_ms("other_0192f3b4c5d67890abcdef0123456789"),
        None
    );
    assert_eq!(
        test_db_created_at_ms(&format!("{TEST_DB_PREFIX}{}", "z".repeat(32))),
        None
    );
}

#[tokio::test]
async fn a_test_db_is_dropped_with_its_handle() {
    let db = db().await;
    // An in-memory SQLite DB has no name and goes away with its connection.
    let Some(name) = db.name().map(str::to_string) else {
        return;
    };
    assert!(crate::backend::test_db_exists(&name).await, "{name}");
    drop(db);
    assert!(!crate::backend::test_db_exists(&name).await, "{name}");
}

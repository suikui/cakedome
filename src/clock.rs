//! The times the Repo writes.

use chrono::{DateTime, SubsecRound, Utc};
use sea_orm::{ColumnType, Value};

use crate::field_kind::{FieldKind, kind_of};

/// Returns the current UTC time truncated to microseconds.
pub fn now() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(6)
}

/// Returns `time` as the value of a column of `column_type`; without an offset, it is the UTC time.
pub fn value_for(column_type: &ColumnType, time: DateTime<Utc>) -> Value {
    match kind_of(column_type) {
        Some(FieldKind::NaiveDateTime) => time.naive_utc().into(),
        _ => time.into(),
    }
}

/// Truncates a time to microseconds, the most that PostgreSQL, a `DATETIME(6)` and the JSON of a
/// row hold, so that the value is equal to what is read back. `None` if `value` is not a time.
pub fn to_micros(value: Value) -> Option<Value> {
    match value {
        Value::ChronoDateTimeUtc(Some(time)) => Some(time.trunc_subsecs(6).into()),
        Value::ChronoDateTime(Some(time)) => Some(time.trunc_subsecs(6).into()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use chrono::Timelike;

    #[test]
    fn now_is_truncated_to_microseconds() {
        for _ in 0..100 {
            assert_eq!(super::now().nanosecond() % 1_000, 0);
        }
    }
}

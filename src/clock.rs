//! The times the Repo writes.

use chrono::{DateTime, SubsecRound, Utc};
use sea_orm::Value;
use sea_orm::sea_query::ArrayType;

/// Returns the current UTC time truncated to microseconds.
pub fn now() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(6)
}

/// Returns `time` as a value of `rust_type`, in UTC; without an offset, it is the UTC time.
pub fn value_for(rust_type: &ArrayType, time: DateTime<Utc>) -> Value {
    match rust_type {
        ArrayType::ChronoDateTime => time.naive_utc().into(),
        ArrayType::ChronoDateTimeWithTimeZone => time.fixed_offset().into(),
        _ => time.into(),
    }
}

/// Truncates a time to microseconds, the most that PostgreSQL and a `DATETIME(6)` hold, and turns an
/// offset into UTC, which SQLite would keep and compare as text. The value is then equal to what is
/// read back. `None` if `value` is not a time.
pub fn to_micros(value: Value) -> Option<Value> {
    match value {
        Value::ChronoDateTimeUtc(Some(time)) => Some(time.trunc_subsecs(6).into()),
        Value::ChronoDateTimeWithTimeZone(Some(time)) => {
            Some(time.to_utc().trunc_subsecs(6).fixed_offset().into())
        }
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

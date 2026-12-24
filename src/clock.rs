//! The times the Repo writes.

use chrono::{DateTime, SubsecRound, Utc};

/// Returns the current UTC time truncated to microseconds.
pub fn now() -> DateTime<Utc> {
    to_micros(Utc::now())
}

/// Truncates to microseconds, the most that PostgreSQL, a `DATETIME(6)` and the JSON of a row hold,
/// so that the value is equal to what is read back.
pub fn to_micros(time: DateTime<Utc>) -> DateTime<Utc> {
    time.trunc_subsecs(6)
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

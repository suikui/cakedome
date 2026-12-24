//! The current time.

use chrono::{DateTime, SubsecRound, Utc};

/// Returns the current UTC time truncated to microseconds.
///
/// `DATETIME(6)` rounds on save, so truncating keeps the value equal to what is read back.
pub fn now() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(6)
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

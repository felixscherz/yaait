//! How fresh usage data must be, and how old a report is.

use chrono::{DateTime, Duration, Utc};

/// The oldest cached report `usage` falls back to when a fetch fails. Older
/// reports are too old to help a routing decision and are not shown.
pub const STALE_FALLBACK_MAX_AGE: Duration = Duration::hours(24);

/// Parses a `--max-age` value: a whole number followed by `s`, `m`, or `h`,
/// such as `30s`, `5m`, or `1h`, or a bare `0`.
pub fn parse_max_age(raw: &str) -> Result<Duration, String> {
    let invalid = || {
        "use a whole number of seconds, minutes, or hours, such as 30s, 5m, or 1h, or 0 to always fetch".to_owned()
    };
    if raw == "0" {
        return Ok(Duration::zero());
    }
    let Some((unit_start, _)) = raw.char_indices().last() else {
        return Err(invalid());
    };
    let (number, unit) = raw.split_at(unit_start);
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid());
    }
    let multiplier = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        _ => return Err(invalid()),
    };
    let too_long = || "must be at most 100 years".to_owned();
    let value: i64 = number.parse().map_err(|_| too_long())?;
    value
        .checked_mul(multiplier)
        .and_then(Duration::try_seconds)
        .filter(|duration| *duration <= Duration::days(365 * 100))
        .ok_or_else(too_long)
}

/// Whole seconds since `observed_at`, rounded down and never negative, so a
/// clock that runs behind the provider's never yields a negative age.
pub fn age_seconds(observed_at: DateTime<Utc>, now: DateTime<Utc>) -> i64 {
    now.signed_duration_since(observed_at).num_seconds().max(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_whole_seconds_minutes_and_hours() {
        assert_eq!(parse_max_age("0"), Ok(Duration::zero()));
        assert_eq!(parse_max_age("0s"), Ok(Duration::zero()));
        assert_eq!(parse_max_age("30s"), Ok(Duration::seconds(30)));
        assert_eq!(parse_max_age("5m"), Ok(Duration::minutes(5)));
        assert_eq!(parse_max_age("1h"), Ok(Duration::hours(1)));
        assert_eq!(parse_max_age("48h"), Ok(Duration::hours(48)));
    }

    #[test]
    fn rejects_other_values() {
        for raw in [
            "", "30", "s", "-5m", "+5m", "1.5h", "5 m", " 5m", "5M", "1d", "5ms", "5é", "é", "abc",
        ] {
            assert!(parse_max_age(raw).is_err(), "{raw:?}");
        }
        for raw in ["999999999999h", "99999999999999999999s"] {
            assert_eq!(parse_max_age(raw), Err("must be at most 100 years".into()));
        }
    }

    #[test]
    fn ages_are_whole_seconds_and_never_negative() {
        let observed_at = Utc::now();
        assert_eq!(age_seconds(observed_at, observed_at), 0);
        assert_eq!(
            age_seconds(observed_at, observed_at + Duration::milliseconds(1_999)),
            1
        );
        assert_eq!(
            age_seconds(observed_at, observed_at - Duration::hours(1)),
            0
        );
    }
}

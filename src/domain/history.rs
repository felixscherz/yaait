//! Usage history: what `yaait history` asks for and returns.
//!
//! Every report fetched from a provider is recorded with its tracker, and
//! every failed fetch with its error code, so usage can be compared over time.

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;

use super::{Identity, ProviderId, TrackerId, UsageReport};

/// How far back `yaait history` looks without `--since`.
pub const DEFAULT_HISTORY_SINCE: Duration = Duration::days(7);

/// How many observations `yaait history` returns without `--limit`.
pub const DEFAULT_HISTORY_LIMIT: usize = 1000;

/// Something that happened when yaait asked a provider for usage, to record
/// in the history.
#[derive(Clone, Debug)]
pub enum HistoryEvent {
    /// A report fetched from the provider and accepted by
    /// [`validate_report`](super::validate_report).
    Observation {
        tracker_id: TrackerId,
        provider: ProviderId,
        /// The tracker manifest's `updated_at` when the fetch started.
        generation: DateTime<Utc>,
        report: UsageReport,
    },
    /// A fetch that failed. Only the error code is kept, never its message
    /// or details.
    Failure {
        tracker_id: TrackerId,
        provider: ProviderId,
        attempted_at: DateTime<Utc>,
        code: String,
    },
}

/// A point in time for `--since` and `--until`: a duration before now, or a
/// timestamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeBound {
    Ago(Duration),
    At(DateTime<Utc>),
}

impl TimeBound {
    pub fn resolve(self, now: DateTime<Utc>) -> DateTime<Utc> {
        match self {
            Self::Ago(duration) => now - duration,
            Self::At(at) => at,
        }
    }
}

/// Parses a `--since` or `--until` value: a whole number followed by `s`,
/// `m`, `h`, or `d`, such as `30m`, `24h`, or `7d`, read as that long ago,
/// or an RFC 3339 timestamp such as `2026-12-01T00:00:00Z`.
pub fn parse_time_bound(raw: &str) -> Result<TimeBound, String> {
    let invalid = || {
        "use a duration such as 30m, 24h, or 7d, or an RFC 3339 timestamp such as 2026-12-01T00:00:00Z"
            .to_owned()
    };
    if let Ok(at) = DateTime::parse_from_rfc3339(raw) {
        return Ok(TimeBound::At(at.with_timezone(&Utc)));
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
        "d" => 86_400,
        _ => return Err(invalid()),
    };
    let too_long = || "must be at most 100 years".to_owned();
    let value: i64 = number.parse().map_err(|_| too_long())?;
    value
        .checked_mul(multiplier)
        .and_then(Duration::try_seconds)
        .filter(|duration| *duration <= Duration::days(365 * 100))
        .map(TimeBound::Ago)
        .ok_or_else(too_long)
}

/// Which history to return. Empty `trackers` returns nothing; the
/// application fills in the registered trackers.
#[derive(Clone, Debug)]
pub struct HistoryQuery {
    pub trackers: Vec<TrackerId>,
    /// Only these metrics, and only observations that have one of them.
    /// Empty means every metric.
    pub metrics: Vec<String>,
    /// Only primary metrics, unless `metrics` names others.
    pub primary_only: bool,
    pub since: DateTime<Utc>,
    pub until: Option<DateTime<Utc>>,
    /// The most observations to return, and separately the most failures.
    pub limit: usize,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct HistoryData {
    /// Newest first.
    pub observations: Vec<HistoryObservation>,
    /// Newest first.
    pub failures: Vec<HistoryFailure>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct HistoryObservation {
    pub tracker_id: String,
    pub provider: String,
    pub tracker_generation: Option<DateTime<Utc>>,
    pub observed_at: DateTime<Utc>,
    pub identity: Option<Identity>,
    pub metrics: Vec<HistoryMetric>,
}

/// One metric of an observation. Unknown amounts are `null`, never zero.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct HistoryMetric {
    pub id: String,
    pub kind: String,
    pub tier: String,
    pub unit: String,
    pub used: Option<f64>,
    pub remaining: Option<f64>,
    pub limit: Option<f64>,
    pub value: Option<f64>,
    pub period: Option<String>,
    pub resets_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct HistoryFailure {
    pub tracker_id: String,
    pub provider: String,
    pub attempted_at: DateTime<Utc>,
    pub code: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_durations_and_timestamps() {
        assert_eq!(
            parse_time_bound("30m"),
            Ok(TimeBound::Ago(Duration::minutes(30)))
        );
        assert_eq!(
            parse_time_bound("24h"),
            Ok(TimeBound::Ago(Duration::hours(24)))
        );
        assert_eq!(
            parse_time_bound("7d"),
            Ok(TimeBound::Ago(Duration::days(7)))
        );
        assert_eq!(
            parse_time_bound("45s"),
            Ok(TimeBound::Ago(Duration::seconds(45)))
        );
        assert_eq!(
            parse_time_bound("2026-12-01T01:00:00+01:00"),
            Ok(TimeBound::At("2026-12-01T00:00:00Z".parse().unwrap()))
        );
        let now: DateTime<Utc> = "2026-12-13T12:00:00Z".parse().unwrap();
        assert_eq!(
            TimeBound::Ago(Duration::days(1)).resolve(now),
            "2026-12-12T12:00:00Z".parse::<DateTime<Utc>>().unwrap()
        );
    }

    #[test]
    fn rejects_other_values() {
        for raw in [
            "",
            "7",
            "d",
            "-7d",
            "1.5d",
            "7 d",
            "7D",
            "1w",
            "2026-12-01",
            "yesterday",
            "7dé",
        ] {
            assert!(parse_time_bound(raw).is_err(), "{raw:?}");
        }
        assert_eq!(
            parse_time_bound("99999999999d"),
            Err("must be at most 100 years".into())
        );
    }
}

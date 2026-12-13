//! Burn rate and projected run-out of a metric, from its recorded history.
//!
//! Projections are linear: the rate is the change between the oldest and the
//! newest usable sample of the metric's current window, and the run-out time
//! assumes that rate holds. They never change a tracker's assessment status.

use chrono::{DateTime, Duration, Months, SubsecRound, Utc};
use serde::{Deserialize, Serialize};

use super::{MetricKind, MetricTier, UsageMetric};

/// How far back samples count, so long windows such as a month reflect recent
/// behavior.
pub const PROJECTION_LOOKBACK: Duration = Duration::hours(24);

/// The shortest time the samples of a projection must span.
pub const PROJECTION_MIN_SPAN: Duration = Duration::minutes(15);

/// The fewest samples, the current report included, a projection needs.
pub const PROJECTION_MIN_SAMPLES: usize = 2;

/// How far two reset times may differ and still name the same window.
/// Providers that derive reset times from a relative countdown report them
/// with a few seconds of jitter; real windows are hours apart.
pub const RESET_TOLERANCE: Duration = Duration::minutes(5);

/// The smallest share of a window that must have passed before pace is
/// reported, so a window that just reset doesn't show a huge pace.
pub const PACE_MIN_ELAPSED: f64 = 0.05;

/// A fall in usage, or a rise in a balance, smaller than this share of the
/// limit, or of the previous amount without a limit, is noise, not a reset
/// or a top-up.
pub const DECREASE_TOLERANCE: f64 = 0.005;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProjectionStatus {
    Ok,
    InsufficientData,
}

/// How fast a metric is being used and when it is expected to run out.
///
/// Absent values serialize as `null` so consumers always see every field.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Projection {
    pub status: ProjectionStatus,
    /// Samples of the current window used, the current report included.
    pub sample_count: usize,
    /// The oldest sample used.
    pub sampled_from: Option<DateTime<Utc>>,
    /// Consumption per hour in the metric's unit. For balances, the decrease.
    pub rate_per_hour: Option<f64>,
    /// When the remaining amount reaches zero at `rate_per_hour`. `null` when
    /// the rate is zero or the remaining amount is unknown.
    pub projected_exhaustion_at: Option<DateTime<Utc>>,
    /// Whether the metric runs out before `resets_at`. `null` without a
    /// reset time or a rate.
    pub exhausts_before_reset: Option<bool>,
    /// When the current window started: the reset time minus the window
    /// length from the metric's `period`.
    pub window_started_at: Option<DateTime<Utc>>,
    /// Share of the limit used divided by share of the window elapsed. `1.0`
    /// uses exactly the budget by the reset; above it runs out early.
    pub pace: Option<f64>,
}

/// One recorded value of a metric, as the history stores it.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectionSample {
    pub observed_at: DateTime<Utc>,
    /// The tracker configuration the sample was fetched with.
    pub generation: Option<DateTime<Utc>>,
    pub used: Option<f64>,
    pub remaining: Option<f64>,
    pub limit: Option<f64>,
    pub value: Option<f64>,
    pub resets_at: Option<DateTime<Utc>>,
}

impl ProjectionSample {
    pub fn from_metric(
        metric: &UsageMetric,
        observed_at: DateTime<Utc>,
        generation: Option<DateTime<Utc>>,
    ) -> Self {
        Self {
            observed_at,
            generation,
            used: metric.used,
            remaining: metric.remaining,
            limit: metric.limit,
            value: metric.value,
            resets_at: metric.resets_at,
        }
    }
}

/// Which amount of a sample measures consumption. Only differences between
/// samples matter, so a falling remaining amount or balance is read as its
/// negation.
#[derive(Clone, Copy)]
enum Level {
    Used,
    LimitMinusRemaining,
    NegativeRemaining,
    NegativeValue,
}

impl Level {
    fn of(self, sample: &ProjectionSample) -> Option<f64> {
        match self {
            Self::Used => sample.used,
            Self::LimitMinusRemaining => sample
                .limit
                .zip(sample.remaining)
                .map(|(limit, remaining)| limit - remaining),
            Self::NegativeRemaining => sample.remaining.map(|remaining| -remaining),
            Self::NegativeValue => sample.value.map(|value| -value),
        }
    }
}

/// Projects `metric`, observed at `observed_at` with the tracker configuration
/// `generation`, from `history`: earlier samples of the same tracker and
/// metric, in any order.
///
/// Returns `None` for metrics that are never projected: fallback budgets,
/// counters, gauges, and quotas or balances whose current amount is unknown.
///
/// Only samples of the current window count: the same generation, the same
/// reset time when the metric has one, at most [`PROJECTION_LOOKBACK`] before
/// `now`, and no reset or top-up between them and the current report.
pub fn project(
    metric: &UsageMetric,
    observed_at: DateTime<Utc>,
    generation: DateTime<Utc>,
    history: &[ProjectionSample],
    now: DateTime<Utc>,
) -> Option<Projection> {
    if metric.fallback {
        return None;
    }
    let level = match metric.kind {
        MetricKind::Quota if metric.used.is_some() => Level::Used,
        MetricKind::Quota if metric.limit.is_some() && metric.remaining.is_some() => {
            Level::LimitMinusRemaining
        }
        MetricKind::Quota if metric.remaining.is_some() => Level::NegativeRemaining,
        MetricKind::Balance if metric.value.is_some() => Level::NegativeValue,
        _ => return None,
    };
    // Generations compare at the microseconds the history stores.
    let generation = generation.trunc_subsecs(6);
    let current = ProjectionSample::from_metric(metric, observed_at, Some(generation));
    let current_level = level.of(&current)?;

    let mut earlier: Vec<&ProjectionSample> = history
        .iter()
        .filter(|sample| sample.observed_at < observed_at)
        .filter(|sample| sample.observed_at >= now - PROJECTION_LOOKBACK)
        .collect();
    earlier.sort_by_key(|sample| std::cmp::Reverse(sample.observed_at));

    // Walk back from the current report until the window changes.
    let mut oldest = (observed_at, current_level);
    let mut sample_count = 1;
    let mut next_level = current_level;
    for sample in earlier {
        if sample.generation.map(|at| at.trunc_subsecs(6)) != Some(generation)
            || !same_window(sample, &current)
        {
            break;
        }
        let Some(sample_level) = level.of(sample) else {
            break;
        };
        // Consumption that falls going forward is a reset or a top-up,
        // unless the fall is too small to be more than noise.
        let scale = match metric.kind {
            MetricKind::Quota => metric.limit.unwrap_or(sample_level.abs()),
            _ => sample_level.abs(),
        };
        if sample_level > next_level + DECREASE_TOLERANCE * scale {
            break;
        }
        oldest = (sample.observed_at, sample_level);
        next_level = sample_level;
        sample_count += 1;
    }

    let (window_started_at, pace) = match metric.kind {
        MetricKind::Quota => pace(metric, observed_at),
        _ => (None, None),
    };
    let mut projection = Projection {
        status: ProjectionStatus::InsufficientData,
        sample_count,
        sampled_from: Some(oldest.0),
        rate_per_hour: None,
        projected_exhaustion_at: None,
        exhausts_before_reset: None,
        window_started_at,
        pace,
    };
    let span = observed_at - oldest.0;
    if sample_count < PROJECTION_MIN_SAMPLES || span < PROJECTION_MIN_SPAN {
        return Some(projection);
    }
    let hours = span.num_milliseconds() as f64 / 3_600_000.0;
    let rate = ((current_level - oldest.1) / hours).max(0.0);
    projection.status = ProjectionStatus::Ok;
    projection.rate_per_hour = Some(rate);

    let remaining = match metric.kind {
        MetricKind::Balance => metric.value,
        _ => metric.remaining.or_else(|| {
            metric
                .limit
                .zip(metric.used)
                .map(|(limit, used)| limit - used)
        }),
    };
    let exhausts_at = remaining.and_then(|remaining| {
        if remaining <= 0.0 {
            Some(Some(observed_at))
        } else if rate > 0.0 {
            // `None` inside: too far ahead to represent.
            let millis = remaining / rate * 3_600_000.0;
            Some(
                (millis < i64::MAX as f64)
                    .then(|| Duration::try_milliseconds(millis as i64))
                    .flatten()
                    .and_then(|ahead| observed_at.checked_add_signed(ahead)),
            )
        } else {
            None
        }
    });
    projection.projected_exhaustion_at = exhausts_at
        .flatten()
        .map(|at| DateTime::from_timestamp(at.timestamp(), 0).unwrap_or(at));
    if metric.kind == MetricKind::Quota
        && let Some(resets_at) = metric.resets_at
    {
        projection.exhausts_before_reset = match exhausts_at {
            Some(Some(at)) => Some(at < resets_at),
            // Beyond any representable time, so after the reset.
            Some(None) => Some(false),
            None if rate == 0.0 => Some(false),
            None => None,
        };
    }
    Some(projection)
}

fn same_window(sample: &ProjectionSample, current: &ProjectionSample) -> bool {
    match current.resets_at {
        None => true,
        Some(reset) => sample
            .resets_at
            .is_some_and(|at| (at - reset).abs() <= RESET_TOLERANCE),
    }
}

/// The window start and pace of a quota at `observed_at`.
fn pace(metric: &UsageMetric, observed_at: DateTime<Utc>) -> (Option<DateTime<Utc>>, Option<f64>) {
    let Some(resets_at) = metric.resets_at else {
        return (None, None);
    };
    let Some(started_at) = metric
        .period
        .as_deref()
        .and_then(|period| window_start(period, resets_at))
    else {
        return (None, None);
    };
    let length = (resets_at - started_at).num_milliseconds() as f64;
    let elapsed = (observed_at - started_at).num_milliseconds() as f64;
    let used = metric.used.or_else(|| {
        metric
            .limit
            .zip(metric.remaining)
            .map(|(limit, remaining)| limit - remaining)
    });
    let pace = match (used, metric.limit) {
        (Some(used), Some(limit))
            if limit > 0.0 && elapsed >= PACE_MIN_ELAPSED * length && elapsed <= length =>
        {
            let pace = (used / limit) / (elapsed / length);
            Some((pace * 10_000.0).round() / 10_000.0)
        }
        _ => None,
    };
    (Some(started_at), pace)
}

/// When a window of `period` that ends at `resets_at` started. `period` is a
/// whole number followed by `s`, `m`, `h`, `d`, `w`, or `mo`, such as `5h`,
/// `18000s`, `7d`, or `1mo`, or one of `day`, `daily`, `week`, `weekly`,
/// `month`, `monthly`. Months are calendar months before `resets_at`.
pub fn window_start(period: &str, resets_at: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let (count, unit) = match period {
        "day" | "daily" => (1, "d"),
        "week" | "weekly" => (1, "w"),
        "month" | "monthly" => (1, "mo"),
        _ => {
            let split = period.find(|c: char| !c.is_ascii_digit())?;
            let (number, unit) = period.split_at(split);
            (number.parse::<u32>().ok().filter(|n| *n > 0)?, unit)
        }
    };
    let seconds = |multiplier: i64| {
        Duration::try_seconds(i64::from(count) * multiplier)
            .and_then(|length| resets_at.checked_sub_signed(length))
    };
    match unit {
        "s" => seconds(1),
        "m" => seconds(60),
        "h" => seconds(3_600),
        "d" => seconds(86_400),
        "w" => seconds(7 * 86_400),
        "mo" => resets_at.checked_sub_months(Months::new(count)),
        _ => None,
    }
}

/// The earliest projected run-out among `metrics` that decide the tracker's
/// assessment, and whether any of them runs out before its reset.
///
/// Balances count as a group, as in the assessment: the group runs out when
/// the last positive balance does, and has no run-out when any positive
/// balance has none. Only when every balance is empty does an empty balance
/// count.
///
/// `exhausts_before_reset` is `true` when any counted quota is projected to
/// run out before its reset, `false` when every counted quota is known not to,
/// and `null` otherwise.
pub fn summarize_projections<'a>(
    metrics: impl IntoIterator<Item = (&'a UsageMetric, Option<&'a Projection>)>,
) -> (Option<DateTime<Utc>>, Option<bool>) {
    let mut earliest: Option<DateTime<Utc>> = None;
    let mut any_true = false;
    let mut all_false = true;
    let mut any_quota = false;
    let mut balances: Vec<(f64, Option<DateTime<Utc>>)> = Vec::new();
    for (metric, projection) in metrics {
        if metric.tier != MetricTier::Primary || metric.fallback {
            continue;
        }
        let exhausts_at = projection.and_then(|p| p.projected_exhaustion_at);
        match metric.kind {
            MetricKind::Quota => {
                if let Some(at) = exhausts_at {
                    earliest = Some(earliest.map_or(at, |earliest| earliest.min(at)));
                }
                any_quota = true;
                match projection.and_then(|p| p.exhausts_before_reset) {
                    Some(true) => any_true = true,
                    Some(false) => {}
                    None => all_false = false,
                }
            }
            MetricKind::Balance => {
                if let Some(value) = metric.value {
                    balances.push((value, exhausts_at));
                }
            }
            MetricKind::Counter | MetricKind::Gauge => {}
        }
    }
    let positive: Vec<_> = balances.iter().filter(|(value, _)| *value > 0.0).collect();
    let group = if positive.is_empty() {
        balances.iter().collect()
    } else {
        positive
    };
    let balances_run_out = if group.iter().all(|(_, at)| at.is_some()) {
        group.iter().filter_map(|(_, at)| *at).max()
    } else {
        None
    };
    if let Some(at) = balances_run_out {
        earliest = Some(earliest.map_or(at, |earliest| earliest.min(at)));
    }
    let exhausts = if any_true {
        Some(true)
    } else if any_quota && all_false {
        Some(false)
    } else {
        None
    };
    (earliest, exhausts)
}

#[cfg(test)]
mod tests {
    use serde_json::Map;

    use super::*;

    fn at(raw: &str) -> DateTime<Utc> {
        raw.parse().unwrap()
    }

    const GENERATION: &str = "2026-12-01T00:00:00Z";
    const NOW: &str = "2026-12-13T12:00:00Z";

    fn percent(used: f64, resets_at: Option<&str>, period: Option<&str>) -> UsageMetric {
        UsageMetric {
            id: "five-hour".into(),
            label: "Five-hour window".into(),
            kind: MetricKind::Quota,
            tier: MetricTier::Primary,
            fallback: false,
            unit: "percent".into(),
            used: Some(used),
            remaining: Some(100.0 - used),
            limit: Some(100.0),
            value: None,
            period: period.map(Into::into),
            resets_at: resets_at.map(at),
            attributes: Map::new(),
        }
    }

    fn balance(value: f64) -> UsageMetric {
        UsageMetric {
            kind: MetricKind::Balance,
            unit: "usd".into(),
            used: None,
            remaining: None,
            limit: None,
            value: Some(value),
            period: None,
            resets_at: None,
            ..percent(0.0, None, None)
        }
    }

    fn sample(metric: &UsageMetric, observed_at: &str) -> ProjectionSample {
        ProjectionSample::from_metric(metric, at(observed_at), Some(at(GENERATION)))
    }

    fn project_now(metric: &UsageMetric, history: &[ProjectionSample]) -> Projection {
        project(metric, at(NOW), at(GENERATION), history, at(NOW)).unwrap()
    }

    const RESET: Option<&str> = Some("2026-12-13T15:00:00Z");

    #[test]
    fn steady_burn_projects_run_out_before_reset() {
        let history = [
            sample(&percent(20.0, RESET, Some("5h")), "2026-12-13T10:00:00Z"),
            sample(&percent(30.0, RESET, Some("5h")), "2026-12-13T11:00:00Z"),
        ];
        let projection = project_now(&percent(40.0, RESET, Some("5h")), &history);
        assert_eq!(projection.status, ProjectionStatus::Ok);
        assert_eq!(projection.sample_count, 3);
        assert_eq!(projection.sampled_from, Some(at("2026-12-13T10:00:00Z")));
        assert_eq!(projection.rate_per_hour, Some(10.0));
        // 60 percent left at 10 per hour.
        assert_eq!(
            projection.projected_exhaustion_at,
            Some(at("2026-12-13T18:00:00Z"))
        );
        assert_eq!(projection.exhausts_before_reset, Some(false));
        assert_eq!(
            projection.window_started_at,
            Some(at("2026-12-13T10:00:00Z"))
        );
        // 40% used after 2 of 5 hours.
        assert_eq!(projection.pace, Some(1.0));

        let fast = [sample(
            &percent(10.0, RESET, Some("5h")),
            "2026-12-13T11:00:00Z",
        )];
        let projection = project_now(&percent(70.0, RESET, Some("5h")), &fast);
        assert_eq!(projection.rate_per_hour, Some(60.0));
        assert_eq!(
            projection.projected_exhaustion_at,
            Some(at("2026-12-13T12:30:00Z"))
        );
        assert_eq!(projection.exhausts_before_reset, Some(true));
        assert_eq!(projection.pace, Some(1.75));
    }

    #[test]
    fn zero_burn_lasts_until_reset() {
        let history = [sample(&percent(40.0, RESET, None), "2026-12-13T11:00:00Z")];
        let projection = project_now(&percent(40.0, RESET, None), &history);
        assert_eq!(projection.status, ProjectionStatus::Ok);
        assert_eq!(projection.rate_per_hour, Some(0.0));
        assert_eq!(projection.projected_exhaustion_at, None);
        assert_eq!(projection.exhausts_before_reset, Some(false));
        assert_eq!(projection.pace, None);

        // Without a reset time, nothing is known about the reset.
        let history = [sample(&percent(40.0, None, None), "2026-12-13T11:00:00Z")];
        let projection = project_now(&percent(40.0, None, None), &history);
        assert_eq!(projection.exhausts_before_reset, None);
    }

    #[test]
    fn an_exhausted_quota_runs_out_now() {
        let history = [sample(&percent(90.0, RESET, None), "2026-12-13T11:00:00Z")];
        let projection = project_now(&percent(100.0, RESET, None), &history);
        assert_eq!(projection.projected_exhaustion_at, Some(at(NOW)));
        assert_eq!(projection.exhausts_before_reset, Some(true));
    }

    #[test]
    fn a_reset_mid_history_starts_a_new_window() {
        // Same reset time reported, but usage fell: the window reset.
        let history = [
            sample(&percent(90.0, None, None), "2026-12-13T09:00:00Z"),
            sample(&percent(5.0, None, None), "2026-12-13T10:00:00Z"),
            sample(&percent(15.0, None, None), "2026-12-13T11:00:00Z"),
        ];
        let projection = project_now(&percent(25.0, None, None), &history);
        assert_eq!(projection.sample_count, 3);
        assert_eq!(projection.sampled_from, Some(at("2026-12-13T10:00:00Z")));
        assert_eq!(projection.rate_per_hour, Some(10.0));

        // A different reset time is a different window, even if usage rose.
        let history = [
            sample(
                &percent(10.0, Some("2026-12-13T10:00:00Z"), None),
                "2026-12-13T09:00:00Z",
            ),
            sample(&percent(20.0, RESET, None), "2026-12-13T11:00:00Z"),
        ];
        let projection = project_now(&percent(30.0, RESET, None), &history);
        assert_eq!(projection.sample_count, 2);
        assert_eq!(projection.sampled_from, Some(at("2026-12-13T11:00:00Z")));
    }

    #[test]
    fn reset_times_within_the_tolerance_are_the_same_window() {
        let jittered = Some("2026-12-13T15:00:02Z");
        let history = [sample(
            &percent(20.0, jittered, None),
            "2026-12-13T11:00:00Z",
        )];
        let projection = project_now(&percent(30.0, RESET, None), &history);
        assert_eq!(projection.status, ProjectionStatus::Ok);
        assert_eq!(projection.rate_per_hour, Some(10.0));
    }

    #[test]
    fn balances_burn_down_and_top_ups_start_a_new_segment() {
        let history = [
            sample(&balance(5.0), "2026-12-13T08:00:00Z"),
            sample(&balance(50.0), "2026-12-13T10:00:00Z"),
            sample(&balance(46.0), "2026-12-13T11:00:00Z"),
        ];
        let projection = project_now(&balance(42.0), &history);
        assert_eq!(projection.status, ProjectionStatus::Ok);
        assert_eq!(projection.sample_count, 3);
        assert_eq!(projection.sampled_from, Some(at("2026-12-13T10:00:00Z")));
        assert_eq!(projection.rate_per_hour, Some(4.0));
        assert_eq!(
            projection.projected_exhaustion_at,
            Some(at("2026-12-13T22:30:00Z"))
        );
        assert_eq!(projection.exhausts_before_reset, None);
        assert_eq!(projection.window_started_at, None);
        assert_eq!(projection.pace, None);

        // A balance that does not fall never runs out.
        let history = [sample(&balance(42.0), "2026-12-13T11:00:00Z")];
        let projection = project_now(&balance(42.0), &history);
        assert_eq!(projection.rate_per_hour, Some(0.0));
        assert_eq!(projection.projected_exhaustion_at, None);
    }

    #[test]
    fn a_generation_change_drops_earlier_samples() {
        let mut other = sample(&percent(10.0, RESET, None), "2026-12-13T10:00:00Z");
        other.generation = Some(at("2026-11-01T00:00:00Z"));
        let mut unknown = sample(&percent(5.0, RESET, None), "2026-12-13T09:00:00Z");
        unknown.generation = None;
        let history = [
            unknown,
            other,
            sample(&percent(20.0, RESET, None), "2026-12-13T11:50:00Z"),
        ];
        let projection = project_now(&percent(30.0, RESET, None), &history);
        assert_eq!(projection.status, ProjectionStatus::InsufficientData);
        assert_eq!(projection.sample_count, 2);
        assert_eq!(projection.sampled_from, Some(at("2026-12-13T11:50:00Z")));
    }

    #[test]
    fn too_few_or_too_short_samples_are_insufficient() {
        let projection = project_now(&percent(30.0, RESET, Some("5h")), &[]);
        assert_eq!(
            projection,
            Projection {
                status: ProjectionStatus::InsufficientData,
                sample_count: 1,
                sampled_from: Some(at(NOW)),
                rate_per_hour: None,
                projected_exhaustion_at: None,
                exhausts_before_reset: None,
                // Pace needs no history.
                window_started_at: Some(at("2026-12-13T10:00:00Z")),
                pace: Some(0.75),
            }
        );

        let history = [sample(&percent(20.0, RESET, None), "2026-12-13T11:46:00Z")];
        let projection = project_now(&percent(30.0, RESET, None), &history);
        assert_eq!(projection.status, ProjectionStatus::InsufficientData);
        assert_eq!(projection.sample_count, 2);

        let history = [sample(&percent(20.0, RESET, None), "2026-12-13T11:45:00Z")];
        let projection = project_now(&percent(30.0, RESET, None), &history);
        assert_eq!(projection.status, ProjectionStatus::Ok);
    }

    #[test]
    fn samples_older_than_the_lookback_or_not_before_the_report_are_ignored() {
        let history = [
            sample(&percent(10.0, None, None), "2026-12-12T11:59:59Z"),
            sample(&percent(30.0, None, None), NOW),
            sample(&percent(35.0, None, None), "2026-12-13T12:05:00Z"),
        ];
        let projection = project_now(&percent(30.0, None, None), &history);
        assert_eq!(projection.status, ProjectionStatus::InsufficientData);
        assert_eq!(projection.sample_count, 1);
    }

    #[test]
    fn missing_values_end_the_window_and_are_never_read_as_zero() {
        let mut gap = sample(&percent(15.0, RESET, None), "2026-12-13T11:00:00Z");
        gap.used = None;
        gap.remaining = None;
        let history = [
            sample(&percent(10.0, RESET, None), "2026-12-13T10:00:00Z"),
            gap,
        ];
        let projection = project_now(&percent(20.0, RESET, None), &history);
        assert_eq!(projection.status, ProjectionStatus::InsufficientData);
        assert_eq!(projection.sample_count, 1);

        // A quota with only a remaining amount burns down from it.
        let remaining_only = |remaining| UsageMetric {
            used: None,
            limit: None,
            remaining: Some(remaining),
            ..percent(0.0, None, None)
        };
        let history = [sample(&remaining_only(8.0), "2026-12-13T10:00:00Z")];
        let projection = project_now(&remaining_only(6.0), &history);
        assert_eq!(projection.rate_per_hour, Some(1.0));
        assert_eq!(
            projection.projected_exhaustion_at,
            Some(at("2026-12-13T18:00:00Z"))
        );
        assert_eq!(projection.pace, None);

        // Used without a limit: a rate, but no run-out.
        let used_only = |used| UsageMetric {
            remaining: None,
            limit: None,
            ..percent(used, RESET, None)
        };
        let history = [sample(&used_only(1.0), "2026-12-13T10:00:00Z")];
        let projection = project_now(&used_only(3.0), &history);
        assert_eq!(projection.rate_per_hour, Some(1.0));
        assert_eq!(projection.projected_exhaustion_at, None);
        assert_eq!(projection.exhausts_before_reset, None);
    }

    #[test]
    fn unprojected_metrics_have_no_projection() {
        let now = at(NOW);
        let generation = at(GENERATION);
        let fallback = UsageMetric {
            fallback: true,
            ..percent(10.0, None, None)
        };
        let counter = UsageMetric {
            kind: MetricKind::Counter,
            ..balance(3.0)
        };
        let gauge = UsageMetric {
            kind: MetricKind::Gauge,
            ..balance(3.0)
        };
        let unlimited = UsageMetric {
            used: None,
            remaining: None,
            limit: None,
            ..percent(0.0, None, None)
        };
        for metric in [fallback, counter, gauge, unlimited] {
            assert_eq!(project(&metric, now, generation, &[], now), None);
        }
    }

    #[test]
    fn pace_reads_each_period_form() {
        let reset = at("2026-12-13T15:00:00Z");
        for (period, start) in [
            ("5h", "2026-12-13T10:00:00Z"),
            ("18000s", "2026-12-13T10:00:00Z"),
            ("300m", "2026-12-13T10:00:00Z"),
            ("7d", "2026-12-06T15:00:00Z"),
            ("1w", "2026-12-06T15:00:00Z"),
            ("weekly", "2026-12-06T15:00:00Z"),
            ("daily", "2026-12-12T15:00:00Z"),
            ("30d", "2026-11-13T15:00:00Z"),
            ("month", "2026-11-13T15:00:00Z"),
            ("monthly", "2026-11-13T15:00:00Z"),
            ("1mo", "2026-11-13T15:00:00Z"),
            ("2mo", "2026-10-13T15:00:00Z"),
        ] {
            assert_eq!(window_start(period, reset), Some(at(start)), "{period}");
        }
        for period in ["", "h", "0h", "5x", "-5h", "1.5h", "forever"] {
            assert_eq!(window_start(period, reset), None, "{period}");
        }
    }

    #[test]
    fn a_monthly_window_uses_the_calendar_month_before_the_reset() {
        let copilot = |used: f64| UsageMetric {
            unit: "request".into(),
            used: Some(used),
            remaining: Some(300.0 - used),
            limit: Some(300.0),
            period: Some("month".into()),
            resets_at: Some(at("2027-01-01T00:00:00Z")),
            ..percent(0.0, None, None)
        };
        // December has 31 days; 12.5 of them have passed at NOW.
        let projection = project_now(&copilot(150.0), &[]);
        assert_eq!(
            projection.window_started_at,
            Some(at("2026-12-01T00:00:00Z"))
        );
        let expected = 0.5 / (12.5 / 31.0);
        assert_eq!(
            projection.pace,
            Some((expected * 10_000.0_f64).round() / 10_000.0)
        );

        // A rate from recent samples only, not since the window started.
        let history = [
            sample(&copilot(0.0), "2026-12-01T01:00:00Z"),
            sample(&copilot(140.0), "2026-12-13T02:00:00Z"),
        ];
        let projection = project_now(&copilot(150.0), &history);
        assert_eq!(projection.sampled_from, Some(at("2026-12-13T02:00:00Z")));
        assert_eq!(projection.rate_per_hour, Some(1.0));
        assert_eq!(
            projection.projected_exhaustion_at,
            Some(at("2026-12-19T18:00:00Z"))
        );
        assert_eq!(projection.exhausts_before_reset, Some(true));
    }

    #[test]
    fn pace_is_unknown_outside_the_window_or_without_a_limit() {
        // The reset is in the past at the observation.
        let projection = project_now(
            &percent(30.0, Some("2026-12-13T11:00:00Z"), Some("5h")),
            &[],
        );
        assert_eq!(projection.pace, None);
        assert_eq!(
            projection.window_started_at,
            Some(at("2026-12-13T06:00:00Z"))
        );
        let projection = project_now(&percent(30.0, RESET, Some("fortnightly")), &[]);
        assert_eq!(projection.window_started_at, None);
        assert_eq!(projection.pace, None);
    }

    #[test]
    fn uses_the_given_clock_not_the_system_clock() {
        // Far from the real time: the lookback is measured from `now`.
        let now = at("2030-01-01T12:00:00Z");
        let generation = at(GENERATION);
        let old = ProjectionSample::from_metric(
            &percent(10.0, None, None),
            at("2030-01-01T11:00:00Z"),
            Some(generation),
        );
        let projection = project(
            &percent(20.0, None, None),
            now,
            generation,
            std::slice::from_ref(&old),
            now,
        )
        .unwrap();
        assert_eq!(projection.status, ProjectionStatus::Ok);
        // The same sample is past the lookback a day later.
        let later = now + Duration::days(1);
        let projection =
            project(&percent(20.0, None, None), now, generation, &[old], later).unwrap();
        assert_eq!(projection.status, ProjectionStatus::InsufficientData);
    }

    #[test]
    fn summary_takes_the_earliest_run_out_of_counted_metrics() {
        let ok = |exhausts_at: Option<&str>, before: Option<bool>| Projection {
            status: ProjectionStatus::Ok,
            sample_count: 2,
            sampled_from: None,
            rate_per_hour: Some(1.0),
            projected_exhaustion_at: exhausts_at.map(at),
            exhausts_before_reset: before,
            window_started_at: None,
            pace: None,
        };
        let five = percent(10.0, RESET, None);
        let week = UsageMetric {
            id: "seven-day".into(),
            ..percent(10.0, RESET, None)
        };
        let detail = UsageMetric {
            tier: MetricTier::Detail,
            ..percent(10.0, RESET, None)
        };
        let early = ok(Some("2026-12-13T13:00:00Z"), Some(true));
        let late = ok(Some("2026-12-20T00:00:00Z"), Some(false));
        let earliest = ok(Some("2026-12-13T12:30:00Z"), Some(true));
        assert_eq!(
            summarize_projections([
                (&five, Some(&late)),
                (&week, Some(&early)),
                (&detail, Some(&earliest)),
            ]),
            (Some(at("2026-12-13T13:00:00Z")), Some(true))
        );
        let never = ok(None, Some(false));
        assert_eq!(
            summarize_projections([(&five, Some(&late)), (&week, Some(&never))]),
            (Some(at("2026-12-20T00:00:00Z")), Some(false))
        );
        // One unknown quota leaves the answer unknown unless another runs out.
        assert_eq!(
            summarize_projections([(&five, Some(&late)), (&week, None)]),
            (Some(at("2026-12-20T00:00:00Z")), None)
        );
        let cash = balance(10.0);
        assert_eq!(
            summarize_projections([(&cash, Some(&ok(Some("2026-12-14T00:00:00Z"), None)))]),
            (Some(at("2026-12-14T00:00:00Z")), None)
        );
        assert_eq!(summarize_projections([]), (None, None));
    }

    #[test]
    fn serializes_absent_values_as_null() {
        let projection = project_now(&balance(1.0), &[]);
        assert_eq!(
            serde_json::to_value(projection).unwrap(),
            serde_json::json!({
                "status": "insufficient_data",
                "sample_count": 1,
                "sampled_from": NOW,
                "rate_per_hour": null,
                "projected_exhaustion_at": null,
                "exhausts_before_reset": null,
                "window_started_at": null,
                "pace": null
            })
        );
    }

    #[test]
    fn balances_run_out_with_the_last_positive_balance() {
        let ok = |exhausts_at: Option<&str>| Projection {
            status: ProjectionStatus::Ok,
            sample_count: 2,
            sampled_from: None,
            rate_per_hour: Some(1.0),
            projected_exhaustion_at: exhausts_at.map(at),
            exhausts_before_reset: None,
            window_started_at: None,
            pace: None,
        };
        // DeepSeek-like: an empty USD balance next to CNY 50.
        let usd = UsageMetric {
            id: "balance-usd".into(),
            ..balance(0.0)
        };
        let cny = UsageMetric {
            id: "balance-cny".into(),
            unit: "cny".into(),
            ..balance(50.0)
        };
        let empty = ok(Some(NOW));
        let draining = ok(Some("2026-12-15T12:00:00Z"));
        assert_eq!(
            summarize_projections([(&usd, Some(&empty)), (&cny, Some(&draining))]),
            (Some(at("2026-12-15T12:00:00Z")), None)
        );
        // A positive balance that isn't falling keeps the tracker going.
        let flat = ok(None);
        assert_eq!(
            summarize_projections([(&usd, Some(&empty)), (&cny, Some(&flat))]),
            (None, None)
        );
        // The latest of several positive balances.
        let more = UsageMetric {
            id: "balance-eur".into(),
            ..balance(5.0)
        };
        let soon = ok(Some("2026-12-13T14:00:00Z"));
        assert_eq!(
            summarize_projections([(&more, Some(&soon)), (&cny, Some(&draining))]),
            (Some(at("2026-12-15T12:00:00Z")), None)
        );
        // Only when every balance is empty does an empty one count.
        assert_eq!(
            summarize_projections([(&usd, Some(&empty))]),
            (Some(at(NOW)), None)
        );
    }

    #[test]
    fn pace_waits_until_some_of_the_window_has_passed() {
        // 14 of 300 minutes (4.7%) after the reset: no pace yet.
        let early = percent(2.0, Some("2026-12-13T16:46:00Z"), Some("5h"));
        let projection = project_now(&early, &[]);
        assert_eq!(
            projection.window_started_at,
            Some(at("2026-12-13T11:46:00Z"))
        );
        assert_eq!(projection.pace, None);
        // 15 of 300 minutes (5%): pace.
        let started = percent(2.0, Some("2026-12-13T16:45:00Z"), Some("5h"));
        assert_eq!(project_now(&started, &[]).pace, Some(0.4));
    }

    #[test]
    fn small_decreases_are_noise_and_larger_ones_resets() {
        // Usage reported 0.4 points lower: noise within 0.5% of the limit.
        let history = [
            sample(&percent(20.0, RESET, None), "2026-12-13T10:00:00Z"),
            sample(&percent(30.4, RESET, None), "2026-12-13T11:00:00Z"),
        ];
        let projection = project_now(&percent(30.0, RESET, None), &history);
        assert_eq!(projection.sample_count, 3);
        assert_eq!(projection.rate_per_hour, Some(5.0));
        // 0.6 points lower is a reset.
        let history = [
            sample(&percent(20.0, RESET, None), "2026-12-13T10:00:00Z"),
            sample(&percent(30.6, RESET, None), "2026-12-13T11:00:00Z"),
        ];
        let projection = project_now(&percent(30.0, RESET, None), &history);
        assert_eq!(projection.sample_count, 1);

        // Balances compare with the previous amount: 0.2 on 50 is noise...
        let history = [
            sample(&balance(52.0), "2026-12-13T10:00:00Z"),
            sample(&balance(49.8), "2026-12-13T11:00:00Z"),
        ];
        let projection = project_now(&balance(50.0), &history);
        assert_eq!(projection.sample_count, 3);
        assert_eq!(projection.rate_per_hour, Some(1.0));
        // ...but 0.3 is a top-up.
        let history = [
            sample(&balance(52.0), "2026-12-13T10:00:00Z"),
            sample(&balance(49.7), "2026-12-13T11:00:00Z"),
        ];
        let projection = project_now(&balance(50.0), &history);
        assert_eq!(projection.sample_count, 1);
    }

    #[test]
    fn generations_compare_at_microseconds() {
        let fine = at(GENERATION) + Duration::nanoseconds(789);
        let history = [sample(&percent(20.0, RESET, None), "2026-12-13T11:00:00Z")];
        let projection = project(
            &percent(30.0, RESET, None),
            at(NOW),
            fine,
            &history,
            at(NOW),
        )
        .unwrap();
        assert_eq!(projection.status, ProjectionStatus::Ok);
    }
}

//! A verdict on whether a tracker still has budget, derived from its metrics.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{MetricKind, MetricTier, UsageMetric};

/// Headroom below which a tracker is reported as `low`, as a fraction of its
/// limit.
pub const DEFAULT_LOW_THRESHOLD: f64 = 0.2;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AssessmentStatus {
    Available,
    Low,
    Exhausted,
    Unknown,
}

/// Whether a tracker can take more requests, and which metric decides it.
///
/// Absent values serialize as `null` so consumers always see every field.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Assessment {
    pub status: AssessmentStatus,
    /// The metric with the least headroom, or the one blocking the tracker.
    pub limiting_metric: Option<String>,
    /// Remaining share of `limiting_metric`'s limit, from 0 to 1. `null` when
    /// that metric has no limit, such as a balance.
    pub remaining_ratio: Option<f64>,
    /// When an exhausted tracker gets budget again. `null` when the tracker is
    /// not exhausted or when any blocking metric has no known reset.
    pub available_again_at: Option<DateTime<Utc>>,
    pub low_threshold: f64,
    /// The earliest projected run-out among the counted metrics. `null`
    /// without a projection that runs out. See
    /// [`summarize_projections`](super::summarize_projections).
    #[serde(default)]
    pub projected_exhaustion_at: Option<DateTime<Utc>>,
    /// Whether any counted quota is projected to run out before its reset.
    #[serde(default)]
    pub exhausts_before_reset: Option<bool>,
}

enum Headroom {
    /// No budget left. Carries the reset time when known.
    Exhausted(Option<DateTime<Utc>>, Option<f64>),
    /// Budget left as an unrounded share of a known limit.
    Ratio(f64),
    /// Budget left, but no limit to compare it with.
    Positive,
}

/// Derives a tracker's [`Assessment`] from its metrics.
///
/// Only primary metrics that are not fallback budgets count. Quotas count when
/// their remaining amount is known; balances count as a group that is
/// exhausted only when every balance is zero or less. Counters and gauges never
/// count. When no metric counts the result is `unknown`.
///
/// `accepts_requests` is the provider's own statement about the account. When
/// it is `Some(false)` the tracker is `exhausted` whatever its metrics say,
/// with no known time at which it becomes available again.
pub fn assess(
    metrics: &[UsageMetric],
    accepts_requests: Option<bool>,
    low_threshold: f64,
) -> Assessment {
    let mut result = assess_metrics(metrics, low_threshold);
    if accepts_requests == Some(false) {
        if result.status != AssessmentStatus::Exhausted {
            // No metric explains the block, so none is named.
            result.limiting_metric = None;
            result.remaining_ratio = None;
        }
        result.status = AssessmentStatus::Exhausted;
        result.available_again_at = None;
    }
    result
}

fn assess_metrics(metrics: &[UsageMetric], low_threshold: f64) -> Assessment {
    let counted = metrics
        .iter()
        .filter(|metric| metric.tier == MetricTier::Primary && !metric.fallback);
    let mut entries: Vec<(&str, Headroom)> = Vec::new();
    let mut balances: Vec<(&str, f64)> = Vec::new();
    for metric in counted {
        match metric.kind {
            MetricKind::Quota => {
                if let Some(headroom) = quota_headroom(metric) {
                    entries.push((&metric.id, headroom));
                }
            }
            MetricKind::Balance => {
                if let Some(value) = metric.value {
                    balances.push((&metric.id, value));
                }
            }
            MetricKind::Counter | MetricKind::Gauge => {}
        }
    }
    if let Some((id, _)) = balances.iter().find(|(_, value)| *value > 0.0) {
        entries.push((id, Headroom::Positive));
    } else if let Some((id, _)) = balances.first() {
        entries.push((id, Headroom::Exhausted(None, None)));
    }

    let mut result = Assessment {
        status: AssessmentStatus::Unknown,
        limiting_metric: None,
        remaining_ratio: None,
        available_again_at: None,
        low_threshold,
        projected_exhaustion_at: None,
        exhausts_before_reset: None,
    };

    let exhausted: Vec<_> = entries
        .iter()
        .filter_map(|(id, headroom)| match headroom {
            Headroom::Exhausted(reset, ratio) => Some((*id, *reset, *ratio)),
            _ => None,
        })
        .collect();
    if !exhausted.is_empty() {
        // The tracker comes back only when every exhausted metric has reset.
        // A metric without a known reset blocks indefinitely.
        let blocking = exhausted
            .iter()
            .find(|(_, reset, _)| reset.is_none())
            .or_else(|| exhausted.iter().max_by_key(|(_, reset, _)| *reset))
            .expect("exhausted is not empty");
        result.status = AssessmentStatus::Exhausted;
        result.limiting_metric = Some(blocking.0.to_owned());
        result.remaining_ratio = blocking.2;
        result.available_again_at = blocking.1;
        return result;
    }

    let tightest = entries
        .iter()
        .filter_map(|(id, headroom)| match headroom {
            Headroom::Ratio(ratio) => Some((*id, *ratio)),
            _ => None,
        })
        .min_by(|a, b| a.1.total_cmp(&b.1));
    if let Some((id, ratio)) = tightest {
        result.status = if ratio < low_threshold {
            AssessmentStatus::Low
        } else {
            AssessmentStatus::Available
        };
        result.limiting_metric = Some(id.to_owned());
        result.remaining_ratio = Some(round_ratio(ratio));
        return result;
    }

    if let Some((id, _)) = entries.first() {
        result.status = AssessmentStatus::Available;
        result.limiting_metric = Some((*id).to_owned());
    }
    result
}

fn quota_headroom(metric: &UsageMetric) -> Option<Headroom> {
    let remaining = metric.remaining.or_else(|| {
        metric
            .limit
            .zip(metric.used)
            .map(|(limit, used)| limit - used)
    })?;
    let limit = metric.limit.filter(|limit| *limit > 0.0);
    if remaining <= 0.0 {
        return Some(Headroom::Exhausted(metric.resets_at, limit.map(|_| 0.0)));
    }
    Some(match limit {
        Some(limit) => Headroom::Ratio((remaining / limit).clamp(0.0, 1.0)),
        None => Headroom::Positive,
    })
}

/// Rounds a ratio for output to four decimal places so float noise from
/// subtracting amounts does not leak into reports. Status decisions use the
/// unrounded ratio. A quota with any budget left never rounds to zero.
fn round_ratio(ratio: f64) -> f64 {
    ((ratio.clamp(0.0, 1.0) * 10_000.0).round() / 10_000.0).max(0.0001)
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use serde_json::{Map, Value};

    use super::*;

    fn quota(id: &str, unit: &str, used: Option<f64>, remaining: Option<f64>) -> UsageMetric {
        UsageMetric {
            id: id.into(),
            label: id.into(),
            kind: MetricKind::Quota,
            tier: MetricTier::Primary,
            fallback: false,
            unit: unit.into(),
            used,
            remaining,
            limit: None,
            value: None,
            period: None,
            resets_at: None,
            attributes: Map::new(),
        }
    }

    fn percent(id: &str, used: f64, reset: Option<DateTime<Utc>>) -> UsageMetric {
        UsageMetric {
            limit: Some(100.0),
            resets_at: reset,
            ..quota(id, "percent", Some(used), Some(100.0 - used))
        }
    }

    fn valued(id: &str, kind: MetricKind, unit: &str, value: f64) -> UsageMetric {
        UsageMetric {
            kind,
            value: Some(value),
            ..quota(id, unit, None, None)
        }
    }

    fn at(day: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, day, 0, 0, 0).unwrap()
    }

    fn assess_default(metrics: &[UsageMetric]) -> Assessment {
        assess(metrics, None, DEFAULT_LOW_THRESHOLD)
    }

    #[test]
    fn percent_windows_are_limited_by_the_tighter_window() {
        let result = assess_default(&[
            percent("five-hour", 30.0, Some(at(1))),
            percent("seven-day", 88.0, Some(at(5))),
        ]);
        assert_eq!(result.status, AssessmentStatus::Low);
        assert_eq!(result.limiting_metric.as_deref(), Some("seven-day"));
        assert!((result.remaining_ratio.unwrap() - 0.12).abs() < 1e-9);
        assert_eq!(result.available_again_at, None);
        assert_eq!(result.low_threshold, 0.2);
    }

    #[test]
    fn detail_and_fallback_metrics_do_not_decide_the_status() {
        let mut opus = percent("seven-day-opus", 100.0, Some(at(5)));
        opus.tier = MetricTier::Detail;
        let extra = UsageMetric {
            fallback: true,
            limit: Some(50.0),
            ..quota("extra-usage", "usd", Some(50.0), Some(0.0))
        };
        let credits = UsageMetric {
            fallback: true,
            ..valued("credits", MetricKind::Balance, "credit", 0.0)
        };
        let result = assess_default(&[percent("five-hour", 10.0, None), opus, extra, credits]);
        assert_eq!(result.status, AssessmentStatus::Available);
        assert_eq!(result.limiting_metric.as_deref(), Some("five-hour"));
        assert!((result.remaining_ratio.unwrap() - 0.9).abs() < 1e-9);
    }

    #[test]
    fn request_quota_uses_remaining_over_limit() {
        let copilot = UsageMetric {
            limit: Some(300.0),
            resets_at: Some(at(1)),
            ..quota("premium-interactions", "request", None, Some(240.0))
        };
        let result = assess_default(&[copilot]);
        assert_eq!(result.status, AssessmentStatus::Available);
        assert_eq!(result.remaining_ratio, Some(0.8));
        assert_eq!(result.available_again_at, None);
    }

    #[test]
    fn usd_quota_derives_remaining_from_used_when_missing() {
        let budget = UsageMetric {
            limit: Some(40.0),
            ..quota("budget", "usd", Some(36.0), None)
        };
        let result = assess_default(&[budget]);
        assert_eq!(result.status, AssessmentStatus::Low);
        assert_eq!(result.limiting_metric.as_deref(), Some("budget"));
        assert!((result.remaining_ratio.unwrap() - 0.1).abs() < 1e-9);
    }

    #[test]
    fn ratio_is_clamped_to_one() {
        let budget = UsageMetric {
            limit: Some(10.0),
            ..quota("budget", "usd", None, Some(12.0))
        };
        assert_eq!(assess_default(&[budget]).remaining_ratio, Some(1.0));
    }

    #[test]
    fn ratio_drops_float_noise_but_never_reaches_zero() {
        let budget = UsageMetric {
            limit: Some(40.0),
            ..quota("budget", "usd", Some(35.2), Some(40.0 - 35.2))
        };
        assert_eq!(assess_default(&[budget]).remaining_ratio, Some(0.12));
        let nearly_spent = UsageMetric {
            limit: Some(1_000_000.0),
            ..quota("budget", "usd", None, Some(0.01))
        };
        let result = assess_default(&[nearly_spent]);
        assert_eq!(result.status, AssessmentStatus::Low);
        assert_eq!(result.remaining_ratio, Some(0.0001));
    }

    #[test]
    fn the_threshold_compares_the_unrounded_ratio() {
        let budget = UsageMetric {
            limit: Some(100_000.0),
            ..quota("budget", "usd", None, Some(19_996.0))
        };
        let result = assess_default(&[budget]);
        assert_eq!(result.status, AssessmentStatus::Low);
        assert_eq!(result.remaining_ratio, Some(0.2));
    }

    #[test]
    fn an_account_the_provider_reports_unavailable_is_exhausted() {
        let balances = [valued("balance-usd", MetricKind::Balance, "usd", 5.0)];
        assert_eq!(
            assess(&balances, Some(false), DEFAULT_LOW_THRESHOLD),
            Assessment {
                status: AssessmentStatus::Exhausted,
                limiting_metric: None,
                remaining_ratio: None,
                available_again_at: None,
                low_threshold: DEFAULT_LOW_THRESHOLD,
                projected_exhaustion_at: None,
                exhausts_before_reset: None,
            }
        );
        assert_eq!(
            assess(&balances, Some(true), DEFAULT_LOW_THRESHOLD).status,
            AssessmentStatus::Available
        );
        assert_eq!(
            assess(&[], Some(false), DEFAULT_LOW_THRESHOLD).status,
            AssessmentStatus::Exhausted
        );

        // An exhausted metric still names itself, but its reset cannot be
        // trusted to restore access.
        let window = percent("five-hour", 100.0, Some(at(1)));
        let result = assess(&[window], Some(false), DEFAULT_LOW_THRESHOLD);
        assert_eq!(result.status, AssessmentStatus::Exhausted);
        assert_eq!(result.limiting_metric.as_deref(), Some("five-hour"));
        assert_eq!(result.available_again_at, None);
    }

    #[test]
    fn exactly_the_threshold_is_not_low() {
        let result = assess_default(&[percent("primary", 80.0, None)]);
        assert_eq!(result.status, AssessmentStatus::Available);
    }

    #[test]
    fn exhausted_window_reports_when_it_resets() {
        let result = assess_default(&[
            percent("five-hour", 100.0, Some(at(1))),
            percent("seven-day", 40.0, Some(at(6))),
        ]);
        assert_eq!(result.status, AssessmentStatus::Exhausted);
        assert_eq!(result.limiting_metric.as_deref(), Some("five-hour"));
        assert_eq!(result.remaining_ratio, Some(0.0));
        assert_eq!(result.available_again_at, Some(at(1)));
    }

    #[test]
    fn several_exhausted_windows_wait_for_the_latest_reset() {
        let result = assess_default(&[
            percent("five-hour", 100.0, Some(at(1))),
            percent("seven-day", 100.0, Some(at(6))),
        ]);
        assert_eq!(result.status, AssessmentStatus::Exhausted);
        assert_eq!(result.limiting_metric.as_deref(), Some("seven-day"));
        assert_eq!(result.available_again_at, Some(at(6)));
    }

    #[test]
    fn an_exhausted_metric_without_reset_blocks_indefinitely() {
        let result = assess_default(&[
            percent("five-hour", 100.0, Some(at(1))),
            percent("seven-day", 100.0, None),
        ]);
        assert_eq!(result.status, AssessmentStatus::Exhausted);
        assert_eq!(result.limiting_metric.as_deref(), Some("seven-day"));
        assert_eq!(result.available_again_at, None);
    }

    #[test]
    fn litellm_budget_exceeded_is_exhausted_without_reset() {
        let mut attributes = Map::new();
        attributes.insert("budget_exceeded".into(), Value::Bool(true));
        let budget = UsageMetric {
            limit: Some(40.0),
            attributes,
            ..quota("budget", "usd", Some(41.5), Some(0.0))
        };
        let result = assess_default(std::slice::from_ref(&budget));
        assert_eq!(result.status, AssessmentStatus::Exhausted);
        assert_eq!(result.limiting_metric.as_deref(), Some("budget"));
        assert_eq!(result.remaining_ratio, Some(0.0));
        assert_eq!(result.available_again_at, None);

        // LiteLLM may not report the amounts; zero remaining still decides.
        let unparsed = UsageMetric {
            limit: None,
            used: None,
            ..budget
        };
        let result = assess_default(&[unparsed]);
        assert_eq!(result.status, AssessmentStatus::Exhausted);
        assert_eq!(result.remaining_ratio, None);
    }

    #[test]
    fn balances_are_available_while_any_is_positive() {
        let result = assess_default(&[
            valued("balance-cny", MetricKind::Balance, "cny", 0.0),
            valued("balance-usd", MetricKind::Balance, "usd", 3.5),
        ]);
        assert_eq!(result.status, AssessmentStatus::Available);
        assert_eq!(result.limiting_metric.as_deref(), Some("balance-usd"));
        assert_eq!(result.remaining_ratio, None);
        assert_eq!(result.available_again_at, None);
    }

    #[test]
    fn empty_balances_are_exhausted_without_reset() {
        let result = assess_default(&[
            valued("balance-cny", MetricKind::Balance, "cny", 0.0),
            valued("balance-usd", MetricKind::Balance, "usd", 0.0),
        ]);
        assert_eq!(result.status, AssessmentStatus::Exhausted);
        assert_eq!(result.limiting_metric.as_deref(), Some("balance-cny"));
        assert_eq!(result.remaining_ratio, None);
        assert_eq!(result.available_again_at, None);
    }

    #[test]
    fn a_quota_with_a_ratio_outranks_a_balance() {
        let budget = UsageMetric {
            limit: Some(10.0),
            ..quota("key-budget", "usd", None, Some(5.0))
        };
        let result = assess_default(&[valued("balance", MetricKind::Balance, "usd", 20.0), budget]);
        assert_eq!(result.status, AssessmentStatus::Available);
        assert_eq!(result.limiting_metric.as_deref(), Some("key-budget"));
        assert_eq!(result.remaining_ratio, Some(0.5));
    }

    #[test]
    fn spend_without_a_budget_is_unknown() {
        let result = assess_default(&[valued("month-spend", MetricKind::Counter, "usd", 12.0)]);
        assert_eq!(
            result,
            Assessment {
                status: AssessmentStatus::Unknown,
                limiting_metric: None,
                remaining_ratio: None,
                available_again_at: None,
                low_threshold: DEFAULT_LOW_THRESHOLD,
                projected_exhaustion_at: None,
                exhausts_before_reset: None,
            }
        );
    }

    #[test]
    fn quota_without_a_known_remaining_amount_is_unknown() {
        let used_only = quota("budget", "usd", Some(3.0), None);
        let limit_only = UsageMetric {
            limit: Some(10.0),
            ..quota("key-budget", "usd", None, None)
        };
        assert_eq!(
            assess_default(&[used_only, limit_only]).status,
            AssessmentStatus::Unknown
        );
        assert_eq!(assess_default(&[]).status, AssessmentStatus::Unknown);
    }

    #[test]
    fn serializes_absent_values_as_null() {
        let json = serde_json::to_value(assess_default(&[])).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "status": "unknown",
                "limiting_metric": null,
                "remaining_ratio": null,
                "available_again_at": null,
                "low_threshold": 0.2,
                "projected_exhaustion_at": null,
                "exhausts_before_reset": null
            })
        );
    }
}

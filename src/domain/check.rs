//! A pass/fail verdict over trackers' assessments, for `yaait check`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::{Assessment, AssessmentStatus, TrackerError, TrackerReport};

/// Whether every selected tracker must pass, or at least one.
#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CheckMode {
    #[default]
    All,
    Any,
}

/// What a tracker must satisfy to pass.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CheckCriteria {
    pub mode: CheckMode,
    /// Smallest acceptable `remaining_ratio`, from 0 to 1. `None` accepts any
    /// `available` or `low` tracker.
    pub min_remaining: Option<f64>,
    /// Let trackers whose assessment is `unknown` pass, and, with
    /// `min_remaining`, trackers that have budget but no ratio to compare.
    pub allow_unknown: bool,
}

/// Why a tracker failed the check.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CheckReason {
    Exhausted,
    Unknown,
    /// `min_remaining` was given, but the tracker has no ratio to compare,
    /// such as an account balance without a limit.
    RatioUnknown,
    BelowThreshold,
    /// The tracker could not report; its error is in the envelope's `errors`.
    Error,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct TrackerCheck {
    pub id: String,
    pub provider: String,
    pub passed: bool,
    pub reason: Option<CheckReason>,
    pub assessment: Option<Assessment>,
    pub observed_at: Option<DateTime<Utc>>,
    /// Whether the report came from cache; `None` for trackers that errored.
    pub cached: Option<bool>,
    /// The report's age in whole seconds; `None` for trackers that errored.
    pub age_seconds: Option<i64>,
}

/// The result of a check over all selected trackers.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CheckOutcome {
    Passed,
    Failed,
    /// Trackers that failed to report could have changed the result.
    Undecided,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct CheckData {
    /// `true` only when `outcome` is `passed`.
    pub passed: bool,
    pub outcome: CheckOutcome,
    pub mode: CheckMode,
    pub min_remaining: Option<f64>,
    pub trackers: Vec<TrackerCheck>,
}

/// Parses a `--min-remaining` value: a percentage such as `20%`, or a bare
/// number read as a fraction, so `0.2` is 20% and `1` is 100%.
///
/// The result is rounded up to four decimal places, the precision of
/// [`Assessment::remaining_ratio`]. Ratios are multiples of 0.0001, so this
/// never changes which trackers pass, and the threshold shown to users is the
/// one compared.
pub fn parse_min_remaining(raw: &str) -> Result<f64, String> {
    let raw = raw.trim();
    let (number, scale, range) = match raw.strip_suffix('%') {
        Some(percent) => (percent.trim(), 100.0, "0% to 100%"),
        None => (raw, 1.0, "0 to 1 (1 means 100%)"),
    };
    let invalid =
        || "use a percentage such as 20%, or a fraction such as 0.2 (1 means 100%)".to_owned();
    let value: f64 = number.parse().map_err(|_| invalid())?;
    if !value.is_finite() {
        return Err(invalid());
    }
    if !(0.0..=scale).contains(&value) {
        return Err(format!("must be from {range}"));
    }
    Ok(round_up_to_ratio_precision(value / scale))
}

fn round_up_to_ratio_precision(ratio: f64) -> f64 {
    // Remove float noise first, so 0.07 * 10000 = 700.0000000000001 stays 700.
    let scaled = (ratio * 10_000.0 * 1_000_000.0).round() / 1_000_000.0;
    (scaled.ceil() / 10_000.0).clamp(0.0, 1.0)
}

/// Decides whether one tracker's assessment passes `criteria`.
pub fn check_assessment(assessment: &Assessment, criteria: &CheckCriteria) -> Option<CheckReason> {
    match assessment.status {
        AssessmentStatus::Exhausted => Some(CheckReason::Exhausted),
        AssessmentStatus::Unknown if criteria.allow_unknown => None,
        AssessmentStatus::Unknown => Some(CheckReason::Unknown),
        AssessmentStatus::Available | AssessmentStatus::Low => {
            let threshold = criteria.min_remaining?;
            match assessment.remaining_ratio {
                None if criteria.allow_unknown => None,
                None => Some(CheckReason::RatioUnknown),
                Some(ratio) if ratio < threshold => Some(CheckReason::BelowThreshold),
                Some(_) => None,
            }
        }
    }
}

/// Checks every reported tracker and every tracker that failed to report.
///
/// A tracker that errored fails with [`CheckReason::Error`]. Errors without a
/// tracker ID are not attributed to any tracker and add no entry.
pub fn evaluate_check(
    reports: &[TrackerReport],
    errors: &[TrackerError],
    criteria: &CheckCriteria,
) -> CheckData {
    let mut trackers: Vec<TrackerCheck> = reports
        .iter()
        .map(|report| {
            let reason = check_assessment(&report.assessment, criteria);
            TrackerCheck {
                id: report.id.to_string(),
                provider: report.provider.to_string(),
                passed: reason.is_none(),
                reason,
                assessment: Some(report.assessment.clone()),
                observed_at: Some(report.observed_at),
                cached: Some(report.cached),
                age_seconds: Some(report.age_seconds),
            }
        })
        .collect();
    trackers.extend(errors.iter().filter_map(|error| {
        Some(TrackerCheck {
            id: error.tracker_id.clone()?,
            provider: error.provider.clone().unwrap_or_default(),
            passed: false,
            reason: Some(CheckReason::Error),
            assessment: None,
            observed_at: None,
            cached: None,
            age_seconds: None,
        })
    }));
    trackers.sort_by(|a, b| a.id.cmp(&b.id));
    let outcome = check_outcome(&trackers, !errors.is_empty(), criteria.mode);
    CheckData {
        passed: outcome == CheckOutcome::Passed,
        outcome,
        mode: criteria.mode,
        min_remaining: criteria.min_remaining,
        trackers,
    }
}

/// Decides the check from the trackers that reported, and leaves it
/// `undecided` when any error, attributed to a tracker or not, could change
/// the result.
fn check_outcome(trackers: &[TrackerCheck], any_error: bool, mode: CheckMode) -> CheckOutcome {
    let reported = || {
        trackers
            .iter()
            .filter(|tracker| tracker.reason != Some(CheckReason::Error))
    };
    match mode {
        CheckMode::All if reported().any(|tracker| !tracker.passed) => CheckOutcome::Failed,
        CheckMode::Any if reported().any(|tracker| tracker.passed) => CheckOutcome::Passed,
        _ if any_error => CheckOutcome::Undecided,
        CheckMode::All if !trackers.is_empty() => CheckOutcome::Passed,
        _ => CheckOutcome::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assessment(status: AssessmentStatus, ratio: Option<f64>) -> Assessment {
        Assessment {
            status,
            limiting_metric: None,
            remaining_ratio: ratio,
            available_again_at: None,
            low_threshold: 0.2,
            projected_exhaustion_at: None,
            exhausts_before_reset: None,
        }
    }

    fn criteria(min_remaining: Option<f64>, allow_unknown: bool) -> CheckCriteria {
        CheckCriteria {
            mode: CheckMode::All,
            min_remaining,
            allow_unknown,
        }
    }

    #[test]
    fn parses_percentages_and_fractions() {
        assert_eq!(parse_min_remaining("20%"), Ok(0.2));
        assert_eq!(parse_min_remaining("0.2"), Ok(0.2));
        assert_eq!(parse_min_remaining("0"), Ok(0.0));
        assert_eq!(parse_min_remaining("1"), Ok(1.0));
        assert_eq!(parse_min_remaining("100%"), Ok(1.0));
        assert_eq!(parse_min_remaining("12.5%"), Ok(0.125));
        assert_eq!(parse_min_remaining("7%"), Ok(0.07));
        assert_eq!(parse_min_remaining("0.57"), Ok(0.57));
    }

    #[test]
    fn thresholds_round_up_to_ratio_precision() {
        assert_eq!(parse_min_remaining("0.200001"), Ok(0.2001));
        assert_eq!(parse_min_remaining("20.001%"), Ok(0.2001));
        assert_eq!(parse_min_remaining("0.12345"), Ok(0.1235));
        assert_eq!(parse_min_remaining("0.99999"), Ok(1.0));
    }

    #[test]
    fn rejects_out_of_range_and_malformed_thresholds() {
        for raw in [
            "1.5", "-0.1", "150%", "-5%", "abc", "", "%", "NaN", "inf", "20",
        ] {
            assert!(parse_min_remaining(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn statuses_decide_without_a_threshold() {
        let plain = criteria(None, false);
        assert_eq!(
            check_assessment(&assessment(AssessmentStatus::Available, None), &plain),
            None
        );
        assert_eq!(
            check_assessment(&assessment(AssessmentStatus::Low, Some(0.05)), &plain),
            None
        );
        assert_eq!(
            check_assessment(&assessment(AssessmentStatus::Exhausted, Some(0.0)), &plain),
            Some(CheckReason::Exhausted)
        );
        assert_eq!(
            check_assessment(&assessment(AssessmentStatus::Unknown, None), &plain),
            Some(CheckReason::Unknown)
        );
        assert_eq!(
            check_assessment(
                &assessment(AssessmentStatus::Unknown, None),
                &criteria(None, true)
            ),
            None
        );
    }

    #[test]
    fn thresholds_compare_ratios_and_reject_missing_ones() {
        let strict = criteria(Some(0.3), false);
        assert_eq!(
            check_assessment(&assessment(AssessmentStatus::Available, Some(0.3)), &strict),
            None
        );
        assert_eq!(
            check_assessment(
                &assessment(AssessmentStatus::Available, Some(0.25)),
                &strict
            ),
            Some(CheckReason::BelowThreshold)
        );
        assert_eq!(
            check_assessment(&assessment(AssessmentStatus::Available, None), &strict),
            Some(CheckReason::RatioUnknown)
        );
        assert_eq!(
            check_assessment(
                &assessment(AssessmentStatus::Available, None),
                &criteria(Some(0.3), true)
            ),
            None
        );
        assert_eq!(
            check_assessment(
                &assessment(AssessmentStatus::Exhausted, None),
                &criteria(Some(0.0), true)
            ),
            Some(CheckReason::Exhausted)
        );
    }

    #[test]
    fn errors_fail_and_modes_aggregate() {
        let errors = [TrackerError::new("timeout", "timed out")
            .tracker("work")
            .provider("litellm")];
        let all = evaluate_check(&[], &errors, &criteria(None, false));
        assert!(!all.passed);
        assert_eq!(all.trackers[0].reason, Some(CheckReason::Error));
        assert_eq!(all.trackers[0].provider, "litellm");
        let empty = evaluate_check(&[], &[], &criteria(None, false));
        assert!(!empty.passed);
        assert_eq!(empty.outcome, CheckOutcome::Failed);
    }

    fn entry(id: &str, reason: Option<CheckReason>) -> TrackerCheck {
        TrackerCheck {
            id: id.into(),
            provider: "litellm".into(),
            passed: reason.is_none(),
            reason,
            assessment: None,
            observed_at: None,
            cached: None,
            age_seconds: None,
        }
    }

    #[test]
    fn outcomes_are_decided_unless_errors_could_change_them() {
        use CheckMode::{All, Any};
        use CheckOutcome::{Failed, Passed, Undecided};
        let pass = || entry("pass", None);
        let fail = || entry("fail", Some(CheckReason::Exhausted));
        let errored = || entry("broken", Some(CheckReason::Error));
        let cases = [
            (vec![pass()], false, All, Passed),
            (vec![fail()], false, All, Failed),
            (vec![pass(), fail()], false, Any, Passed),
            (vec![fail()], false, Any, Failed),
            (vec![], false, All, Failed),
            (vec![fail(), errored()], true, All, Failed),
            (vec![pass(), errored()], true, All, Undecided),
            (vec![pass(), errored()], true, Any, Passed),
            (vec![fail(), errored()], true, Any, Undecided),
        ];
        for (trackers, any_error, mode, expected) in cases {
            assert_eq!(
                check_outcome(&trackers, any_error, mode),
                expected,
                "{mode:?} {trackers:?}"
            );
        }
    }

    #[test]
    fn errors_without_a_tracker_id_leave_all_mode_undecided() {
        let unattributed = [TrackerError::new(
            "storage_error",
            "could not read trackers",
        )];
        // No tracker entries but an error: never a pass.
        let data = evaluate_check(&[], &unattributed, &criteria(None, false));
        assert!(data.trackers.is_empty());
        assert_eq!(data.outcome, CheckOutcome::Undecided);
        assert!(!data.passed);
        // Every attributed tracker passing does not outweigh the error.
        let trackers = [entry("pass", None)];
        assert_eq!(
            check_outcome(&trackers, true, CheckMode::All),
            CheckOutcome::Undecided
        );
        // Under --any, a pass still decides it.
        assert_eq!(
            check_outcome(&trackers, true, CheckMode::Any),
            CheckOutcome::Passed
        );
    }
}

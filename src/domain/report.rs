use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{TrackerError, TrackerManifest};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MetricKind {
    Quota,
    Balance,
    Counter,
    Gauge,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MetricTier {
    Primary,
    #[default]
    Detail,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Identity {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organization: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct UsageMetric {
    pub id: String,
    pub label: String,
    pub kind: MetricKind,
    #[serde(default)]
    pub tier: MetricTier,
    /// Marks a budget that is spent only after the tracker's main budget runs
    /// out, such as Claude extra usage or Codex credits. Fallback metrics do
    /// not decide the tracker's [`Assessment`](super::Assessment).
    #[serde(default, skip_serializing_if = "is_false")]
    pub fallback: bool,
    pub unit: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub period: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub attributes: Map<String, Value>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct UsageReport {
    pub observed_at: DateTime<Utc>,
    /// The provider's own statement on whether the account accepts requests,
    /// such as DeepSeek's `is_available`. `None` when the provider does not
    /// say. `Some(false)` makes the tracker's assessment `exhausted`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepts_requests: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<Identity>,
    pub metrics: Vec<UsageMetric>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub attributes: Map<String, Value>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TrackerReport {
    pub id: super::TrackerId,
    pub provider: super::ProviderId,
    pub name: String,
    pub description: Option<String>,
    /// When the provider was queried, also for reports served from cache.
    pub observed_at: DateTime<Utc>,
    /// Whether the report was served from cache instead of fetched now.
    pub cached: bool,
    /// Whole seconds between `observed_at` and when the report was returned.
    pub age_seconds: i64,
    /// Whether the fetch failed and this is an older cached report kept as a
    /// fallback. The fetch error is reported alongside it.
    pub stale: bool,
    pub identity: Option<Identity>,
    pub assessment: super::Assessment,
    pub metrics: Vec<ReportMetric>,
    pub attributes: Map<String, Value>,
    /// The tracker configuration the report was fetched with: the manifest's
    /// `updated_at`, truncated to the microseconds the history stores.
    #[serde(skip)]
    pub generation: DateTime<Utc>,
}

/// A metric in a tracker report, with its projection when one was made.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ReportMetric {
    #[serde(flatten)]
    pub metric: UsageMetric,
    /// Omitted when the history could not be read or the metric is never
    /// projected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub projection: Option<super::Projection>,
}

impl std::ops::Deref for ReportMetric {
    type Target = UsageMetric;

    fn deref(&self) -> &UsageMetric {
        &self.metric
    }
}

impl TrackerReport {
    pub fn from_report(tracker: &TrackerManifest, report: UsageReport) -> Self {
        Self {
            id: tracker.id.clone(),
            provider: tracker.provider.clone(),
            name: tracker.name.clone(),
            description: tracker.description.clone(),
            observed_at: report.observed_at,
            cached: false,
            age_seconds: 0,
            stale: false,
            identity: report.identity,
            assessment: super::assess(
                &report.metrics,
                report.accepts_requests,
                super::DEFAULT_LOW_THRESHOLD,
            ),
            metrics: report
                .metrics
                .into_iter()
                .map(|metric| ReportMetric {
                    metric,
                    projection: None,
                })
                .collect(),
            attributes: report.attributes,
            // History stores generations to the microsecond; manifests may
            // carry nanoseconds.
            generation: chrono::SubsecRound::trunc_subsecs(tracker.updated_at, 6),
        }
    }

    /// Projects each metric from `history`, earlier samples of this tracker
    /// keyed by metric ID, and summarizes the projections in the assessment.
    /// A projection never changes the assessment's status.
    pub fn with_projections(
        mut self,
        history: &std::collections::BTreeMap<String, Vec<super::ProjectionSample>>,
        now: DateTime<Utc>,
    ) -> Self {
        for metric in &mut self.metrics {
            let samples = history.get(&metric.id).map_or(&[][..], Vec::as_slice);
            metric.projection = super::project(
                &metric.metric,
                self.observed_at,
                self.generation,
                samples,
                now,
            );
        }
        let (exhaustion, before_reset) = super::summarize_projections(
            self.metrics
                .iter()
                .map(|metric| (&metric.metric, metric.projection.as_ref())),
        );
        self.assessment.projected_exhaustion_at = exhaustion;
        self.assessment.exhausts_before_reset = before_reset;
        self
    }

    /// Records where the report came from and how old it is at `now`.
    pub fn with_freshness(mut self, cached: bool, stale: bool, now: DateTime<Utc>) -> Self {
        self.cached = cached || stale;
        self.stale = stale;
        self.age_seconds = super::age_seconds(self.observed_at, now);
        self
    }
}

pub fn validate_report(report: &UsageReport) -> Result<(), TrackerError> {
    if report.identity.as_ref().is_some_and(|identity| {
        identity.account.is_none() && identity.organization.is_none() && identity.plan.is_none()
    }) {
        return Err(TrackerError::new(
            "invalid_provider_response",
            "provider returned an empty identity",
        ));
    }
    let mut ids = BTreeSet::new();
    for metric in &report.metrics {
        if !ids.insert(&metric.id) {
            return Err(TrackerError::new(
                "invalid_provider_response",
                "provider returned duplicate metric IDs",
            ));
        }
        if metric.id.parse::<super::ProviderId>().is_err()
            || metric.unit.parse::<super::ProviderId>().is_err()
        {
            return Err(TrackerError::new(
                "invalid_provider_response",
                "provider returned an invalid metric ID or unit",
            ));
        }
        let numbers = [metric.used, metric.remaining, metric.limit, metric.value];
        if numbers
            .into_iter()
            .flatten()
            .any(|number| !number.is_finite())
            || [metric.used, metric.remaining]
                .into_iter()
                .flatten()
                .any(|number| number < 0.0)
            || metric.limit.is_some_and(|number| number <= 0.0)
        {
            return Err(TrackerError::new(
                "invalid_provider_response",
                "provider returned invalid numeric metric data",
            ));
        }
        let valid_shape = match metric.kind {
            MetricKind::Quota => {
                // A quota the provider marks `unlimited` has no amounts to
                // report; its budget stays unknown rather than zero.
                (metric.used.is_some()
                    || metric.remaining.is_some()
                    || metric.limit.is_some()
                    || metric.attributes.get("unlimited") == Some(&Value::Bool(true)))
                    && metric.value.is_none()
            }
            MetricKind::Balance => {
                metric.value.is_some()
                    && metric.used.is_none()
                    && metric.remaining.is_none()
                    && metric.limit.is_none()
                    && metric.period.is_none()
                    && metric.resets_at.is_none()
            }
            MetricKind::Counter => {
                metric.value.is_some()
                    && metric.used.is_none()
                    && metric.remaining.is_none()
                    && metric.limit.is_none()
            }
            MetricKind::Gauge => {
                metric.value.is_some()
                    && metric.used.is_none()
                    && metric.remaining.is_none()
                    && metric.limit.is_none()
                    && metric.period.is_none()
                    && metric.resets_at.is_none()
            }
        };
        if !valid_shape {
            return Err(TrackerError::new(
                "invalid_provider_response",
                "provider returned an invalid metric shape",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quota(id: &str) -> UsageMetric {
        UsageMetric {
            id: id.into(),
            label: "Quota".into(),
            kind: MetricKind::Quota,
            tier: MetricTier::Detail,
            fallback: false,
            unit: "request".into(),
            used: None,
            remaining: Some(2.0),
            limit: Some(10.0),
            value: None,
            period: Some("month".into()),
            resets_at: None,
            attributes: Map::new(),
        }
    }

    #[test]
    fn rejects_duplicate_metrics() {
        let report = UsageReport {
            accepts_requests: None,
            observed_at: Utc::now(),
            identity: None,
            metrics: vec![quota("chat"), quota("chat")],
            attributes: Map::new(),
        };
        assert_eq!(
            validate_report(&report).unwrap_err().code,
            "invalid_provider_response"
        );
    }
}

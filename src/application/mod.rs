use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use chrono::{DateTime, Utc};
use futures::{StreamExt, stream};
use serde::Serialize;
use serde_json::Value;

use crate::{
    CheckCriteria, CheckData, HistoryData, HistoryEvent, HistoryQuery, MetricTier,
    ProviderDescriptor, ProviderId, ProviderSummary, SetupContext, SetupInput, TimeBound,
    TrackerContext, TrackerDetail, TrackerError, TrackerId, TrackerManifest, TrackerProvider,
    TrackerReport, TrackerSummary, UsageReport, evaluate_check,
    infrastructure::{FileRegistry, HistoryStore, WriterLock, build_http_client},
    validate_report, validate_setup_input,
};

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub concurrency: usize,
    pub tracker_timeout: Duration,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            concurrency: 8,
            tracker_timeout: Duration::from_secs(15),
        }
    }
}

#[derive(Clone, Debug)]
pub struct AddRequest {
    pub id: TrackerId,
    pub provider: ProviderId,
    pub name: Option<String>,
    pub description: Option<String>,
    pub input: SetupInput,
}

#[derive(Clone, Copy, Debug)]
pub struct UsageOptions {
    pub details: bool,
    /// The oldest cached report to serve instead of fetching. Zero always
    /// fetches.
    pub max_age: chrono::Duration,
}

impl Default for UsageOptions {
    fn default() -> Self {
        Self {
            details: false,
            max_age: crate::DEFAULT_CACHE_TTL,
        }
    }
}

/// What `yaait history` returns. Empty `trackers` means every registered
/// tracker.
#[derive(Clone, Debug)]
pub struct HistoryRequest {
    pub trackers: Vec<TrackerId>,
    pub metrics: Vec<String>,
    /// Every metric instead of only primary ones. `metrics` overrides it.
    pub details: bool,
    /// `None` means [`DEFAULT_HISTORY_SINCE`](crate::DEFAULT_HISTORY_SINCE)
    /// before `until`, or before now.
    pub since: Option<TimeBound>,
    pub until: Option<TimeBound>,
    pub limit: usize,
}

impl Default for HistoryRequest {
    fn default() -> Self {
        Self {
            trackers: Vec::new(),
            metrics: Vec::new(),
            details: false,
            since: None,
            until: None,
            limit: crate::DEFAULT_HISTORY_LIMIT,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ServiceResult<T: Serialize> {
    pub data: T,
    pub warnings: Vec<TrackerError>,
}

impl<T: Serialize> ServiceResult<T> {
    fn clean(data: T) -> Self {
        Self {
            data,
            warnings: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ProvidersData {
    pub providers: Vec<ProviderSummary>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProviderData {
    pub provider: ProviderDescriptor,
}

#[derive(Clone, Debug, Serialize)]
pub struct TrackersData {
    pub trackers: Vec<TrackerSummary>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TrackerData {
    pub tracker: TrackerDetail,
}

#[derive(Clone, Debug, Serialize)]
pub struct RemovedData {
    pub removed: Option<RemovedTracker>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RemovedTracker {
    pub id: TrackerId,
}

#[derive(Clone, Debug, Serialize)]
pub struct UsageData {
    pub trackers: Vec<TrackerReport>,
}

#[derive(Clone, Debug, Serialize)]
pub struct UsageResult {
    pub data: UsageData,
    pub warnings: Vec<TrackerError>,
    pub errors: Vec<TrackerError>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CheckResult {
    /// `None` when there is nothing to check; `errors` then says why.
    pub data: Option<CheckData>,
    pub warnings: Vec<TrackerError>,
    pub errors: Vec<TrackerError>,
}

pub struct App {
    registry: FileRegistry,
    history: HistoryStore,
    providers: BTreeMap<ProviderId, Arc<dyn TrackerProvider>>,
    http: reqwest::Client,
    config: AppConfig,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl App {
    pub fn new(registry: FileRegistry) -> Result<Self, TrackerError> {
        Ok(Self {
            history: HistoryStore::new(registry.paths().history_file()),
            registry,
            providers: BTreeMap::new(),
            http: build_http_client()?,
            config: AppConfig::default(),
            clock: Arc::new(Utc::now),
        })
    }

    pub fn with_config(mut self, config: AppConfig) -> Self {
        self.config = config;
        self
    }

    pub fn with_clock(mut self, clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    pub fn register_provider(&mut self, provider: Arc<dyn TrackerProvider>) {
        let id = provider.descriptor().id;
        self.providers.insert(id, provider);
    }

    pub fn providers(&self) -> ServiceResult<ProvidersData> {
        let providers = self
            .providers
            .values()
            .map(|provider| ProviderSummary::from(&provider.descriptor()))
            .collect();
        ServiceResult::clean(ProvidersData { providers })
    }

    pub fn describe_provider(
        &self,
        id: &ProviderId,
    ) -> Result<ServiceResult<ProviderData>, TrackerError> {
        let provider = self.providers.get(id).ok_or_else(|| {
            TrackerError::new("unknown_provider", "provider is not available")
                .provider(id.to_string())
        })?;
        Ok(ServiceResult::clean(ProviderData {
            provider: provider.descriptor(),
        }))
    }

    pub async fn add(
        &self,
        request: AddRequest,
    ) -> Result<ServiceResult<TrackerData>, TrackerError> {
        let _lock = WriterLock::acquire(&self.registry.paths().data_root)?;
        let provider = self.providers.get(&request.provider).ok_or_else(|| {
            TrackerError::new("unknown_provider", "provider is not available")
                .provider(request.provider.to_string())
        })?;
        validate_setup_input(&provider.descriptor().setup, &request.input)?;
        let context = SetupContext {
            tracker_id: request.id.clone(),
            data_dir: self.registry.paths().tracker_data(&request.id),
            cache_dir: self.registry.paths().tracker_cache(&request.id),
            http: self.http.clone(),
        };
        let prepared = provider
            .validate_setup(&context, request.input)
            .await
            .map_err(|error| {
                error
                    .tracker(request.id.to_string())
                    .provider(request.provider.to_string())
            })?;
        let initial_report = prepared.initial_report.map(normalize_report);
        if let Some(report) = &initial_report {
            validate_report(report)?;
        }
        let now = chrono::SubsecRound::trunc_subsecs((self.clock)(), 6);
        let manifest = TrackerManifest {
            schema_version: 1,
            id: request.id.clone(),
            provider: request.provider,
            name: request.name.unwrap_or_else(|| request.id.to_string()),
            description: request.description,
            enabled: true,
            created_at: now,
            updated_at: now,
            settings: prepared.public_settings,
            extensions: BTreeMap::new(),
        };
        self.registry.add(&manifest, &prepared.secrets)?;
        let mut warnings = Vec::new();
        // A new tracker never inherits history left behind by an earlier
        // tracker with the same ID, for example when `remove` could not
        // delete it.
        let history_cleared = match self.history.remove_tracker(&manifest.id) {
            Ok(()) => true,
            Err(error) => {
                warnings.push(history_warning(error).tracker(manifest.id.to_string()));
                false
            }
        };
        if let Some(report) = initial_report {
            crate::ReportCache::new(context.cache_dir).store(&report, manifest.updated_at);
            if history_cleared {
                warnings.extend(self.record_initial_report(&manifest, report));
            }
        }
        Ok(ServiceResult {
            data: TrackerData {
                tracker: (&manifest).into(),
            },
            warnings,
        })
    }

    pub fn list(&self) -> Result<ServiceResult<TrackersData>, TrackerError> {
        let mut discovery = self.registry.discover()?;
        discovery.trackers.retain(|tracker| {
            if self.providers.contains_key(&tracker.provider) {
                true
            } else {
                discovery.warnings.push(
                    TrackerError::new("unknown_provider", "tracker provider is not available")
                        .tracker(tracker.id.to_string())
                        .provider(tracker.provider.to_string()),
                );
                false
            }
        });
        sort_warnings(&mut discovery.warnings);
        Ok(ServiceResult {
            data: TrackersData {
                trackers: discovery
                    .trackers
                    .iter()
                    .map(TrackerSummary::from)
                    .collect(),
            },
            warnings: discovery.warnings,
        })
    }

    pub fn show(&self, id: &TrackerId) -> Result<ServiceResult<TrackerData>, TrackerError> {
        let manifest = self.registry.load_manifest(id)?;
        self.ensure_provider(&manifest)?;
        Ok(ServiceResult::clean(TrackerData {
            tracker: (&manifest).into(),
        }))
    }

    pub async fn setup(
        &self,
        id: &TrackerId,
        input: SetupInput,
    ) -> Result<ServiceResult<TrackerData>, TrackerError> {
        let _lock = WriterLock::acquire(&self.registry.paths().data_root)?;
        let mut manifest = self.registry.load_manifest(id)?;
        let provider = self.ensure_provider(&manifest)?;
        validate_setup_input(&provider.descriptor().setup, &input)?;
        let context = SetupContext {
            tracker_id: id.clone(),
            data_dir: self.registry.paths().tracker_data(id),
            cache_dir: self.registry.paths().tracker_cache(id),
            http: self.http.clone(),
        };
        let prepared = provider
            .validate_setup(&context, input)
            .await
            .map_err(|error| {
                error
                    .tracker(id.to_string())
                    .provider(manifest.provider.to_string())
            })?;
        let initial_report = prepared.initial_report.map(normalize_report);
        if let Some(report) = &initial_report {
            validate_report(report)?;
        }
        manifest.settings = prepared.public_settings;
        manifest.updated_at = chrono::SubsecRound::trunc_subsecs((self.clock)(), 6);
        self.registry.replace_setup(&manifest, &prepared.secrets)?;
        let mut warnings = Vec::new();
        if let Some(report) = initial_report {
            crate::ReportCache::new(context.cache_dir).store(&report, manifest.updated_at);
            warnings.extend(self.record_initial_report(&manifest, report));
        }
        Ok(ServiceResult {
            data: TrackerData {
                tracker: (&manifest).into(),
            },
            warnings,
        })
    }

    pub fn set_enabled(
        &self,
        id: &TrackerId,
        enabled: bool,
    ) -> Result<ServiceResult<TrackerData>, TrackerError> {
        let _lock = WriterLock::acquire(&self.registry.paths().data_root)?;
        let mut manifest = self.registry.load_manifest(id)?;
        self.ensure_provider(&manifest)?;
        if manifest.enabled != enabled {
            manifest.enabled = enabled;
            manifest.updated_at = chrono::SubsecRound::trunc_subsecs((self.clock)(), 6);
            self.registry.replace_manifest(&manifest)?;
        }
        Ok(ServiceResult::clean(TrackerData {
            tracker: (&manifest).into(),
        }))
    }

    pub fn remove(&self, id: &TrackerId) -> Result<ServiceResult<RemovedData>, TrackerError> {
        let _lock = WriterLock::acquire(&self.registry.paths().data_root)?;
        if !self.registry.remove(id)? {
            return Err(
                TrackerError::new("tracker_not_found", "tracker does not exist")
                    .tracker(id.to_string()),
            );
        }
        // The tracker is gone either way; history that could not be deleted
        // is only a warning, and `history` no longer shows it.
        let warnings = match self.history.remove_tracker(id) {
            Ok(()) => Vec::new(),
            Err(error) => vec![history_warning(error).tracker(id.to_string())],
        };
        Ok(ServiceResult {
            data: RemovedData {
                removed: Some(RemovedTracker { id: id.clone() }),
            },
            warnings,
        })
    }

    pub async fn usage(
        &self,
        filters: &[TrackerId],
        options: UsageOptions,
    ) -> Result<UsageResult, TrackerError> {
        let mut discovery = self.registry.discover()?;
        let selected = if filters.is_empty() {
            let mut selected = Vec::new();
            for tracker in discovery.trackers {
                if self.providers.contains_key(&tracker.provider) {
                    if tracker.enabled {
                        selected.push(tracker);
                    }
                } else {
                    discovery.warnings.push(
                        TrackerError::new("unknown_provider", "tracker provider is not available")
                            .tracker(tracker.id.to_string())
                            .provider(tracker.provider.to_string()),
                    );
                }
            }
            selected
        } else {
            let requested: BTreeSet<_> = filters.iter().cloned().collect();
            let mut selected = Vec::with_capacity(requested.len());
            for id in requested {
                let tracker = self.registry.load_manifest(&id)?;
                self.ensure_provider(&tracker)?;
                if !tracker.enabled {
                    return Err(TrackerError::new("tracker_disabled", "tracker is disabled")
                        .tracker(id.to_string())
                        .provider(tracker.provider.to_string()));
                }
                selected.push(tracker);
            }
            discovery.warnings.clear();
            selected
        };

        let jobs =
            selected.into_iter().map(|tracker| async move {
                let id = tracker.id.clone();
                let provider_id = tracker.provider.clone();
                let cache = crate::ReportCache::new(self.registry.paths().tracker_cache(&id));
                // Reports are cached for the configuration they were fetched
                // with, so a fetch that `setup` overtakes can't be served later.
                let generation = tracker.updated_at;
                let finish =
                    |report, cached, stale| {
                        let mut report = TrackerReport::from_report(&tracker, report)
                            .with_freshness(cached, stale, (self.clock)());
                        if !options.details {
                            report
                                .metrics
                                .retain(|metric| metric.tier == MetricTier::Primary);
                        }
                        report
                    };
                // The application decides freshness and owns the cache;
                // providers only fetch.
                if options.max_age > chrono::Duration::zero()
                    && let Some(report) = cache
                        .fresh(options.max_age, generation, (self.clock)())
                        .filter(|report| validate_report(report).is_ok())
                {
                    return (Some(finish(report, true, false)), None, None);
                }
                // Errors before the provider is asked, such as missing
                // credentials, are not fetch failures and stay out of the
                // history.
                let prepared = self
                    .ensure_provider(&tracker)
                    .and_then(|provider| Ok((provider.clone(), self.registry.load_secrets(&id)?)));
                let result = match prepared {
                    Err(error) => Err((error, false)),
                    Ok((provider, credentials)) => {
                        let context = TrackerContext {
                            tracker: tracker.clone(),
                            data_dir: self.registry.paths().tracker_data(&id),
                            cache_dir: self.registry.paths().tracker_cache(&id),
                            credentials,
                            http: self.http.clone(),
                        };
                        let fetch = async {
                            let report = normalize_report(provider.collect(&context).await?);
                            validate_report(&report)?;
                            cache.store(&report, generation);
                            Ok::<UsageReport, TrackerError>(report)
                        };
                        match tokio::time::timeout(self.config.tracker_timeout, fetch).await {
                            Ok(Ok(report)) => Ok(report),
                            Ok(Err(error)) => Err((error, true)),
                            Err(_) => Err((
                                TrackerError::new("timeout", "tracker request timed out"),
                                true,
                            )),
                        }
                    }
                };
                match result {
                    Ok(report) => {
                        let event = HistoryEvent::Observation {
                            tracker_id: id.clone(),
                            provider: provider_id.clone(),
                            generation,
                            report: report.clone(),
                        };
                        (Some(finish(report, false, false)), None, Some(event))
                    }
                    Err((error, fetched)) => {
                        // A failed or invalid fetch leaves the cache alone, so
                        // the last good report can stand in, marked stale, next
                        // to the error.
                        let now = (self.clock)();
                        let fallback = cache
                            .load(generation, now)
                            .filter(|report| {
                                now.signed_duration_since(report.observed_at)
                                    <= crate::STALE_FALLBACK_MAX_AGE
                            })
                            .filter(|report| validate_report(report).is_ok())
                            .map(|report| finish(report, true, true));
                        let event = fetched.then(|| HistoryEvent::Failure {
                            tracker_id: id.clone(),
                            provider: provider_id.clone(),
                            attempted_at: now,
                            code: error.code.clone(),
                        });
                        let error = error
                            .tracker(id.to_string())
                            .provider(provider_id.to_string());
                        (fallback, Some(error), event)
                    }
                }
            });

        let outcomes = stream::iter(jobs)
            .buffer_unordered(self.config.concurrency.max(1))
            .collect::<Vec<_>>()
            .await;
        let mut reports = Vec::new();
        let mut errors = Vec::new();
        let mut events = Vec::new();
        for (report, error, event) in outcomes {
            reports.extend(report);
            errors.extend(error);
            events.extend(event);
        }
        // Recorded only for fetches, never for cache hits. History is a side
        // effect: failing to record it never fails usage.
        let mut history_error = self.history.record(&events, (self.clock)()).err();
        // One read for every reported tracker. Without it reports carry no
        // projections, and usage still succeeds.
        let now = (self.clock)();
        let tracker_ids: Vec<TrackerId> = reports.iter().map(|report| report.id.clone()).collect();
        match self
            .history
            .projection_samples(&tracker_ids, now - crate::PROJECTION_LOOKBACK)
        {
            Ok(mut samples) => {
                reports = reports
                    .into_iter()
                    .map(|report| {
                        let history = samples.remove(report.id.as_str()).unwrap_or_default();
                        report.with_projections(&history, now)
                    })
                    .collect();
            }
            Err(error) => {
                history_error.get_or_insert(error);
            }
        }
        if let Some(error) = history_error {
            discovery.warnings.push(history_warning(error));
        }
        reports.sort_by(|a, b| a.id.cmp(&b.id));
        errors.sort_by(|a, b| a.tracker_id.cmp(&b.tracker_id));
        sort_warnings(&mut discovery.warnings);
        Ok(UsageResult {
            data: UsageData { trackers: reports },
            warnings: discovery.warnings,
            errors,
        })
    }

    /// Collects usage the same way as [`App::usage`], cache included, and
    /// checks each selected tracker's assessment against `criteria`.
    ///
    /// Stale fallback reports are dropped: a tracker whose fetch failed fails
    /// with its error, whatever its last good report said.
    pub async fn check(
        &self,
        filters: &[TrackerId],
        max_age: chrono::Duration,
        criteria: CheckCriteria,
    ) -> Result<CheckResult, TrackerError> {
        let mut usage = self
            .usage(
                filters,
                UsageOptions {
                    details: false,
                    max_age,
                },
            )
            .await?;
        usage.data.trackers.retain(|report| !report.stale);
        if usage.data.trackers.is_empty() && usage.errors.is_empty() {
            // Keep discovery warnings: they can explain why nothing is enabled.
            return Ok(CheckResult {
                data: None,
                warnings: usage.warnings,
                errors: vec![TrackerError::new(
                    "no_trackers",
                    "no enabled trackers to check",
                )],
            });
        }
        Ok(CheckResult {
            data: Some(evaluate_check(
                &usage.data.trackers,
                &usage.errors,
                &criteria,
            )),
            warnings: usage.warnings,
            errors: usage.errors,
        })
    }

    /// Returns recorded history, newest first, for registered trackers only.
    pub fn history(
        &self,
        request: HistoryRequest,
    ) -> Result<ServiceResult<HistoryData>, TrackerError> {
        let mut warnings = Vec::new();
        let trackers = if request.trackers.is_empty() {
            let discovery = self.registry.discover()?;
            warnings = discovery.warnings;
            discovery
                .trackers
                .into_iter()
                .map(|tracker| tracker.id)
                .collect()
        } else {
            let requested: BTreeSet<_> = request.trackers.into_iter().collect();
            for id in &requested {
                self.registry.load_manifest(id)?;
            }
            requested.into_iter().collect()
        };
        let now = (self.clock)();
        let until = request.until.map(|until| until.resolve(now));
        let since = match request.since {
            Some(since) => since.resolve(now),
            None => until.unwrap_or(now) - crate::DEFAULT_HISTORY_SINCE,
        };
        if until.is_some_and(|until| until < since) {
            return Err(TrackerError::invalid("--until must not be before --since"));
        }
        let data = self.history.query(&HistoryQuery {
            trackers,
            metrics: request.metrics,
            primary_only: !request.details,
            since,
            until,
            limit: request.limit,
        })?;
        sort_warnings(&mut warnings);
        Ok(ServiceResult { data, warnings })
    }

    /// Records the report `add` or `setup` fetched to check the credentials,
    /// and returns a warning if that fails.
    fn record_initial_report(
        &self,
        manifest: &TrackerManifest,
        report: UsageReport,
    ) -> Option<TrackerError> {
        let event = HistoryEvent::Observation {
            tracker_id: manifest.id.clone(),
            provider: manifest.provider.clone(),
            generation: manifest.updated_at,
            report,
        };
        self.history
            .record(&[event], (self.clock)())
            .err()
            .map(|error| history_warning(error).tracker(manifest.id.to_string()))
    }

    fn ensure_provider(
        &self,
        tracker: &TrackerManifest,
    ) -> Result<&Arc<dyn TrackerProvider>, TrackerError> {
        self.providers.get(&tracker.provider).ok_or_else(|| {
            TrackerError::new("unknown_provider", "tracker provider is not available")
                .tracker(tracker.id.to_string())
                .provider(tracker.provider.to_string())
        })
    }
}

/// Truncates a fetched report's timestamps to the microseconds the history
/// stores, once, so usage output, the cache, and history agree exactly.
fn normalize_report(mut report: UsageReport) -> UsageReport {
    use chrono::SubsecRound;
    report.observed_at = report.observed_at.trunc_subsecs(6);
    for metric in &mut report.metrics {
        metric.resets_at = metric.resets_at.map(|at| at.trunc_subsecs(6));
    }
    report
}

/// A history problem as a warning: the command itself succeeded.
fn history_warning(error: TrackerError) -> TrackerError {
    TrackerError::new(
        "history_unavailable",
        "could not update or read the usage history; reports are not affected",
    )
    .detail("cause", error.message)
}

fn sort_warnings(warnings: &mut [TrackerError]) {
    warnings.sort_by(|a, b| {
        a.tracker_id.cmp(&b.tracker_id).then_with(|| {
            a.details
                .get("entry")
                .map(Value::to_string)
                .cmp(&b.details.get("entry").map(Value::to_string))
        })
    });
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use serde_json::Map;

    use crate::{
        MetricKind, MetricTier, PreparedSetup, Secret, SetupField, SetupFieldKind, SetupSchema,
        UsageMetric, UsageReport,
    };

    use super::*;

    #[derive(Default)]
    struct FakeProvider {
        /// How many times `collect` was called.
        fetches: std::sync::Mutex<usize>,
        /// Trackers whose fetches fail from now on.
        fail: std::sync::Mutex<BTreeSet<String>>,
        /// Trackers whose fetches return a report that fails validation.
        invalid: std::sync::Mutex<BTreeSet<String>>,
        /// Percentage used of a five-hour window that resets in three hours,
        /// by tracker. Trackers not listed report no window.
        windows: std::sync::Mutex<BTreeMap<String, f64>>,
    }

    #[async_trait]
    impl TrackerProvider for FakeProvider {
        fn descriptor(&self) -> ProviderDescriptor {
            ProviderDescriptor {
                id: "fake".parse().unwrap(),
                name: "Fake".into(),
                description: "Test provider".into(),
                setup: SetupSchema {
                    fields: vec![SetupField {
                        key: "token".into(),
                        label: "Token".into(),
                        description: "A token".into(),
                        kind: SetupFieldKind::Secret,
                        required: true,
                        allowed_values: None,
                    }],
                },
                metrics: vec![],
            }
        }

        async fn validate_setup(
            &self,
            _ctx: &SetupContext,
            mut input: SetupInput,
        ) -> Result<crate::PreparedSetup, TrackerError> {
            let token = input.remove("token").unwrap().as_str().unwrap().to_owned();
            let mut secrets = crate::SecretMap::new();
            secrets.insert("token".into(), Secret::new(token));
            Ok(PreparedSetup {
                public_settings: Map::new(),
                secrets,
                initial_report: Some(fake_report()),
            })
        }

        async fn collect(&self, ctx: &TrackerContext) -> Result<UsageReport, TrackerError> {
            *self.fetches.lock().unwrap() += 1;
            if ctx.credentials["token"].expose() == "bad"
                || self.fail.lock().unwrap().contains(ctx.tracker.id.as_str())
            {
                return Err(TrackerError::new("authentication_failed", "token rejected"));
            }
            let mut report = fake_report();
            if let Some(used) = self.windows.lock().unwrap().get(ctx.tracker.id.as_str()) {
                report.metrics.push(window(*used, report.observed_at));
            }
            if self
                .invalid
                .lock()
                .unwrap()
                .contains(ctx.tracker.id.as_str())
            {
                let duplicate = report.metrics[0].clone();
                report.metrics.push(duplicate);
            }
            Ok(report)
        }
    }

    fn fake_report() -> UsageReport {
        UsageReport {
            accepts_requests: None,
            // Sub-microsecond digits, which the application truncates.
            observed_at: Utc::now() + chrono::Duration::nanoseconds(123),
            identity: None,
            metrics: vec![
                UsageMetric {
                    id: "requests".into(),
                    label: "Requests".into(),
                    kind: MetricKind::Counter,
                    tier: MetricTier::Primary,
                    fallback: false,
                    unit: "request".into(),
                    used: None,
                    remaining: None,
                    limit: None,
                    value: Some(1.0),
                    period: None,
                    resets_at: None,
                    attributes: Map::new(),
                },
                UsageMetric {
                    id: "tokens".into(),
                    label: "Tokens".into(),
                    kind: MetricKind::Counter,
                    tier: MetricTier::Detail,
                    fallback: false,
                    unit: "token".into(),
                    used: None,
                    remaining: None,
                    limit: None,
                    value: Some(10.0),
                    period: None,
                    resets_at: None,
                    attributes: Map::new(),
                },
            ],
            attributes: Map::new(),
        }
    }

    fn window(used: f64, observed_at: DateTime<Utc>) -> UsageMetric {
        use chrono::{DurationRound, SubsecRound};
        let resets_at = (observed_at + chrono::Duration::hours(3))
            .duration_trunc(chrono::Duration::minutes(1))
            .unwrap()
            .trunc_subsecs(0);
        UsageMetric {
            id: "window".into(),
            label: "Five-hour window".into(),
            kind: MetricKind::Quota,
            tier: MetricTier::Primary,
            fallback: false,
            unit: "percent".into(),
            used: Some(used),
            remaining: Some(100.0 - used),
            limit: Some(100.0),
            value: None,
            period: Some("5h".into()),
            resets_at: Some(resets_at),
            attributes: Map::new(),
        }
    }

    fn input(token: &str) -> SetupInput {
        let mut input = Map::new();
        input.insert("token".into(), Value::String(token.into()));
        input
    }

    #[tokio::test]
    async fn usage_keeps_success_when_another_instance_fails() {
        let temp = tempfile::tempdir().unwrap();
        let registry = FileRegistry::new(crate::AppPaths::isolated(temp.path()));
        let mut app = App::new(registry).unwrap();
        app.register_provider(Arc::new(FakeProvider::default()));
        for (id, token) in [("personal", "good"), ("work", "bad")] {
            app.add(AddRequest {
                id: id.parse().unwrap(),
                provider: "fake".parse().unwrap(),
                name: None,
                description: None,
                input: input(token),
            })
            .await
            .unwrap();
        }

        let result = app
            .usage(&[], max_age(chrono::Duration::zero()))
            .await
            .unwrap();
        // Work fails; its report from setup stays as a stale fallback.
        assert_eq!(result.data.trackers.len(), 2);
        assert_eq!(result.data.trackers[0].id.as_str(), "personal");
        assert!(!result.data.trackers[0].stale);
        assert_eq!(result.data.trackers[1].id.as_str(), "work");
        assert!(result.data.trackers[1].stale);
        assert_eq!(result.errors.len(), 1);
        assert_eq!(result.errors[0].tracker_id.as_deref(), Some("work"));
    }

    #[tokio::test]
    async fn setup_caches_reports_independently_and_failed_add_preserves_the_cache() {
        let temp = tempfile::tempdir().unwrap();
        let registry = FileRegistry::new(crate::AppPaths::isolated(temp.path()));
        let mut app = App::new(registry.clone()).unwrap();
        app.register_provider(Arc::new(FakeProvider::default()));
        let add = |id: &str| AddRequest {
            id: id.parse().unwrap(),
            provider: "fake".parse().unwrap(),
            name: None,
            description: None,
            input: input("good"),
        };
        app.add(add("personal")).await.unwrap();
        app.add(add("work")).await.unwrap();
        let personal =
            crate::ReportCache::new(registry.paths().tracker_cache(&"personal".parse().unwrap()));
        let work =
            crate::ReportCache::new(registry.paths().tracker_cache(&"work".parse().unwrap()));
        let personal_id: TrackerId = "personal".parse().unwrap();
        let work_id: TrackerId = "work".parse().unwrap();
        let generation = |id| registry.load_manifest(id).unwrap().updated_at;
        let original = personal.load(generation(&personal_id), Utc::now()).unwrap();
        let work_report = work.load(generation(&work_id), Utc::now()).unwrap();
        assert_eq!(
            app.add(add("personal")).await.unwrap_err().code,
            "tracker_exists"
        );
        assert_eq!(
            personal.load(generation(&personal_id), Utc::now()).unwrap(),
            original
        );
        app.setup(&"personal".parse().unwrap(), input("new"))
            .await
            .unwrap();
        assert_ne!(
            personal
                .load(generation(&personal_id), Utc::now())
                .unwrap()
                .observed_at,
            original.observed_at
        );
        assert_eq!(
            work.load(generation(&work_id), Utc::now()).unwrap(),
            work_report
        );
    }

    #[tokio::test]
    async fn setup_required_writes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let registry = FileRegistry::new(crate::AppPaths::isolated(temp.path()));
        let mut app = App::new(registry.clone()).unwrap();
        app.register_provider(Arc::new(FakeProvider::default()));
        let error = app
            .add(AddRequest {
                id: "work".parse().unwrap(),
                provider: "fake".parse().unwrap(),
                name: None,
                description: None,
                input: Map::new(),
            })
            .await
            .unwrap_err();
        assert_eq!(error.code, "setup_required");
        assert!(
            !registry
                .paths()
                .tracker_data(&"work".parse().unwrap())
                .exists()
        );
    }

    #[tokio::test]
    async fn reports_are_sorted_independently_of_registration_order() {
        let temp = tempfile::tempdir().unwrap();
        let registry = FileRegistry::new(crate::AppPaths::isolated(temp.path()));
        let mut app = App::new(registry).unwrap();
        app.register_provider(Arc::new(FakeProvider::default()));
        for id in ["zulu", "alpha"] {
            app.add(AddRequest {
                id: id.parse().unwrap(),
                provider: "fake".parse().unwrap(),
                name: None,
                description: None,
                input: input("good"),
            })
            .await
            .unwrap();
        }

        let reports = app
            .usage(&[], UsageOptions::default())
            .await
            .unwrap()
            .data
            .trackers;
        assert_eq!(reports[0].id.as_str(), "alpha");
        assert_eq!(reports[1].id.as_str(), "zulu");
    }

    #[tokio::test]
    async fn usage_returns_only_primary_metrics_unless_details_are_requested() {
        let temp = tempfile::tempdir().unwrap();
        let registry = FileRegistry::new(crate::AppPaths::isolated(temp.path()));
        let mut app = App::new(registry).unwrap();
        app.register_provider(Arc::new(FakeProvider::default()));
        app.add(AddRequest {
            id: "work".parse().unwrap(),
            provider: "fake".parse().unwrap(),
            name: None,
            description: None,
            input: input("good"),
        })
        .await
        .unwrap();

        let summary = app.usage(&[], UsageOptions::default()).await.unwrap();
        assert_eq!(summary.data.trackers[0].metrics.len(), 1);
        assert_eq!(summary.data.trackers[0].metrics[0].id, "requests");

        let details = app
            .usage(
                &[],
                UsageOptions {
                    details: true,
                    ..UsageOptions::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(details.data.trackers[0].metrics.len(), 2);
        assert_eq!(details.data.trackers[0].metrics[1].id, "tokens");
        // Both views carry the same verdict; counters alone cannot decide it.
        assert_eq!(
            summary.data.trackers[0].assessment,
            details.data.trackers[0].assessment
        );
        assert_eq!(
            details.data.trackers[0].assessment.status,
            crate::AssessmentStatus::Unknown
        );
    }

    /// An app whose clock runs `offset` ahead of real time, so cached reports
    /// age without waiting.
    fn app_with_offset(
        registry: FileRegistry,
        provider: Arc<FakeProvider>,
        offset: Arc<std::sync::Mutex<chrono::Duration>>,
    ) -> App {
        let mut app = App::new(registry).unwrap().with_clock(move || {
            Utc::now() + chrono::Duration::nanoseconds(789) + *offset.lock().unwrap()
        });
        app.register_provider(provider);
        app
    }

    async fn add_good(app: &App, id: &str) {
        app.add(AddRequest {
            id: id.parse().unwrap(),
            provider: "fake".parse().unwrap(),
            name: None,
            description: None,
            input: input("good"),
        })
        .await
        .unwrap();
    }

    fn max_age(max_age: chrono::Duration) -> UsageOptions {
        UsageOptions {
            max_age,
            ..UsageOptions::default()
        }
    }

    #[tokio::test]
    async fn usage_serves_reports_within_max_age_and_fetches_the_rest() {
        let temp = tempfile::tempdir().unwrap();
        let registry = FileRegistry::new(crate::AppPaths::isolated(temp.path()));
        let provider = Arc::new(FakeProvider::default());
        let offset = Arc::new(std::sync::Mutex::new(chrono::Duration::zero()));
        let app = app_with_offset(registry, provider.clone(), offset.clone());
        add_good(&app, "personal").await;
        add_good(&app, "work").await;

        // Setup cached a report for each tracker, so nothing is fetched.
        *offset.lock().unwrap() = chrono::Duration::minutes(2);
        let result = app.usage(&[], UsageOptions::default()).await.unwrap();
        assert_eq!(*provider.fetches.lock().unwrap(), 0);
        for report in &result.data.trackers {
            assert!(report.cached && !report.stale);
            assert!((120..=125).contains(&report.age_seconds), "{report:?}");
        }

        // A tighter max-age fetches both trackers and caches the new reports.
        let result = app
            .usage(&[], max_age(chrono::Duration::seconds(30)))
            .await
            .unwrap();
        assert_eq!(*provider.fetches.lock().unwrap(), 2);
        for report in &result.data.trackers {
            assert!(!report.cached && !report.stale);
            assert_eq!(report.age_seconds, 120);
        }
        // The age is measured from the provider's observation time, and the
        // test clock runs two minutes ahead of it.
        let fresh = app
            .usage(&[], max_age(chrono::Duration::minutes(3)))
            .await
            .unwrap();
        assert_eq!(*provider.fetches.lock().unwrap(), 2);
        assert!(fresh.data.trackers.iter().all(|report| report.cached));

        // Zero always fetches.
        app.usage(&[], max_age(chrono::Duration::zero()))
            .await
            .unwrap();
        assert_eq!(*provider.fetches.lock().unwrap(), 4);
    }

    #[tokio::test]
    async fn a_failed_fetch_falls_back_to_a_recent_report_marked_stale() {
        let temp = tempfile::tempdir().unwrap();
        let registry = FileRegistry::new(crate::AppPaths::isolated(temp.path()));
        let provider = Arc::new(FakeProvider::default());
        let offset = Arc::new(std::sync::Mutex::new(chrono::Duration::zero()));
        let app = app_with_offset(registry.clone(), provider.clone(), offset.clone());
        add_good(&app, "personal").await;
        add_good(&app, "work").await;
        let work: TrackerId = "work".parse().unwrap();
        let work_cache = crate::ReportCache::new(registry.paths().tracker_cache(&work));
        let generation = registry.load_manifest(&work).unwrap().updated_at;
        let load = || work_cache.load(generation, Utc::now());
        let cached = load().unwrap();
        provider.fail.lock().unwrap().insert("work".into());

        // Three hours later: personal fetches, work falls back to its cache.
        *offset.lock().unwrap() = chrono::Duration::hours(3);
        let result = app.usage(&[], UsageOptions::default()).await.unwrap();
        assert_eq!(result.data.trackers.len(), 2);
        let personal = &result.data.trackers[0];
        assert!(!personal.cached && !personal.stale);
        let stale = &result.data.trackers[1];
        assert_eq!(stale.id, work);
        assert!(stale.cached && stale.stale);
        assert_eq!(stale.observed_at, cached.observed_at);
        assert!((10_800..10_805).contains(&stale.age_seconds));
        assert_eq!(result.errors.len(), 1);
        assert_eq!(result.errors[0].tracker_id.as_deref(), Some("work"));
        assert_eq!(result.errors[0].code, "authentication_failed");
        // The failure left the cache alone.
        assert_eq!(load().unwrap(), cached);

        // Check never trusts the stale report: work fails with its error.
        let check = app
            .check(&[], crate::DEFAULT_CACHE_TTL, CheckCriteria::default())
            .await
            .unwrap();
        let data = check.data.unwrap();
        let work_check = data.trackers.iter().find(|t| t.id == "work").unwrap();
        assert_eq!(work_check.reason, Some(crate::CheckReason::Error));
        assert_eq!(work_check.assessment, None);
        assert_eq!(check.errors.len(), 1);

        // After a day, the report is too old to fall back to.
        *offset.lock().unwrap() = chrono::Duration::hours(25);
        let result = app
            .usage(std::slice::from_ref(&work), UsageOptions::default())
            .await
            .unwrap();
        assert!(result.data.trackers.is_empty());
        assert_eq!(result.errors.len(), 1);
        assert_eq!(load().unwrap(), cached);
    }

    #[tokio::test]
    async fn an_invalid_fetched_report_is_an_error_and_leaves_the_cache_alone() {
        let temp = tempfile::tempdir().unwrap();
        let registry = FileRegistry::new(crate::AppPaths::isolated(temp.path()));
        let provider = Arc::new(FakeProvider::default());
        let offset = Arc::new(std::sync::Mutex::new(chrono::Duration::zero()));
        let app = app_with_offset(registry.clone(), provider.clone(), offset);
        add_good(&app, "personal").await;
        add_good(&app, "work").await;
        let work: TrackerId = "work".parse().unwrap();
        let generation = registry.load_manifest(&work).unwrap().updated_at;
        let cache = crate::ReportCache::new(registry.paths().tracker_cache(&work));
        let cached = cache.load(generation, Utc::now()).unwrap();
        provider.invalid.lock().unwrap().insert("work".into());

        let result = app
            .usage(&[], max_age(chrono::Duration::zero()))
            .await
            .unwrap();
        assert_eq!(result.errors.len(), 1);
        assert_eq!(result.errors[0].code, "invalid_provider_response");
        assert_eq!(result.errors[0].tracker_id.as_deref(), Some("work"));
        let stale = result.data.trackers.iter().find(|r| r.id == work).unwrap();
        assert!(stale.stale);
        assert_eq!(stale.observed_at, cached.observed_at);
        assert_eq!(cache.load(generation, Utc::now()).unwrap(), cached);
    }

    #[tokio::test]
    async fn reports_from_beyond_the_allowed_clock_skew_are_not_used() {
        let temp = tempfile::tempdir().unwrap();
        let registry = FileRegistry::new(crate::AppPaths::isolated(temp.path()));
        let provider = Arc::new(FakeProvider::default());
        let offset = Arc::new(std::sync::Mutex::new(chrono::Duration::zero()));
        let app = app_with_offset(registry.clone(), provider.clone(), offset);
        add_good(&app, "personal").await;
        add_good(&app, "work").await;
        let work: TrackerId = "work".parse().unwrap();
        let generation = registry.load_manifest(&work).unwrap().updated_at;
        let cache = crate::ReportCache::new(registry.paths().tracker_cache(&work));
        let mut future = fake_report();
        future.observed_at = Utc::now() + crate::MAX_CLOCK_SKEW + chrono::Duration::minutes(1);
        cache.store(&future, generation);

        // Not served as fresh: work is fetched, personal comes from cache.
        let result = app
            .usage(&[], max_age(chrono::Duration::hours(1)))
            .await
            .unwrap();
        assert_eq!(*provider.fetches.lock().unwrap(), 1);
        let fetched = result.data.trackers.iter().find(|r| r.id == work).unwrap();
        assert!(!fetched.cached);
        assert!(fetched.observed_at < future.observed_at);

        // Not a fallback either.
        cache.store(&future, generation);
        provider.fail.lock().unwrap().insert("work".into());
        let result = app
            .usage(std::slice::from_ref(&work), UsageOptions::default())
            .await
            .unwrap();
        assert!(result.data.trackers.is_empty());
        assert_eq!(result.errors.len(), 1);
    }

    fn history_request(details: bool) -> HistoryRequest {
        HistoryRequest {
            details,
            ..HistoryRequest::default()
        }
    }

    #[tokio::test]
    async fn history_records_each_fetch_and_failure_but_not_cache_hits() {
        let temp = tempfile::tempdir().unwrap();
        let registry = FileRegistry::new(crate::AppPaths::isolated(temp.path()));
        let provider = Arc::new(FakeProvider::default());
        let offset = Arc::new(std::sync::Mutex::new(chrono::Duration::zero()));
        let app = app_with_offset(registry.clone(), provider.clone(), offset.clone());
        add_good(&app, "personal").await;
        add_good(&app, "work").await;
        let count = |id: &str| {
            let data = app.history(history_request(true)).unwrap().data;
            (
                data.observations
                    .iter()
                    .filter(|o| o.tracker_id == id)
                    .count(),
                data.failures
                    .iter()
                    .filter(|f| f.tracker_id == id)
                    .map(|f| f.code.clone())
                    .collect::<Vec<_>>(),
            )
        };
        // Setup recorded the report it fetched.
        assert_eq!(count("personal"), (1, vec![]));
        assert_eq!(count("work"), (1, vec![]));

        // Served from cache: nothing recorded.
        let result = app.usage(&[], UsageOptions::default()).await.unwrap();
        assert!(result.warnings.is_empty());
        assert_eq!(count("personal").0, 1);

        // Fetched: recorded with every metric, whatever the view.
        *offset.lock().unwrap() = chrono::Duration::seconds(1);
        app.usage(&[], max_age(chrono::Duration::zero()))
            .await
            .unwrap();
        assert_eq!(count("personal").0, 2);
        let data = app.history(history_request(true)).unwrap().data;
        assert_eq!(data.observations[0].metrics.len(), 2);
        let generation = registry
            .load_manifest(&"work".parse().unwrap())
            .unwrap()
            .updated_at;
        assert!(
            data.observations
                .iter()
                .filter(|o| o.tracker_id == "work")
                .all(|o| o.tracker_generation == Some(generation))
        );
        let primary = app.history(history_request(false)).unwrap().data;
        assert!(primary.observations.iter().all(|o| o.metrics.len() == 1));

        // A failed fetch records its code; its stale fallback is not
        // recorded again. So does an invalid response.
        provider.fail.lock().unwrap().insert("work".into());
        *offset.lock().unwrap() = chrono::Duration::seconds(2);
        let result = app
            .usage(&[], max_age(chrono::Duration::zero()))
            .await
            .unwrap();
        assert!(result.data.trackers.iter().any(|r| r.stale));
        assert_eq!(count("work"), (2, vec!["authentication_failed".into()]));
        provider.fail.lock().unwrap().clear();
        provider.invalid.lock().unwrap().insert("work".into());
        *offset.lock().unwrap() = chrono::Duration::seconds(3);
        app.usage(&[], max_age(chrono::Duration::zero()))
            .await
            .unwrap();
        assert_eq!(
            count("work"),
            (
                2,
                vec![
                    "invalid_provider_response".into(),
                    "authentication_failed".into()
                ]
            )
        );
        assert_eq!(count("personal"), (4, vec![]));

        // Removing a tracker deletes its history and leaves the other's.
        app.remove(&"work".parse().unwrap()).unwrap();
        assert_eq!(count("work"), (0, vec![]));
        assert_eq!(count("personal"), (4, vec![]));
        assert_eq!(
            app.history(HistoryRequest {
                trackers: vec!["work".parse().unwrap()],
                ..HistoryRequest::default()
            })
            .unwrap_err()
            .code,
            "tracker_not_found"
        );
    }

    #[tokio::test]
    async fn a_readded_tracker_does_not_inherit_old_history() {
        let temp = tempfile::tempdir().unwrap();
        let registry = FileRegistry::new(crate::AppPaths::isolated(temp.path()));
        let mut app = App::new(registry.clone()).unwrap();
        app.register_provider(Arc::new(FakeProvider::default()));
        // History left behind by an earlier "work", for example because
        // `remove` could not delete it.
        let leftover = HistoryEvent::Observation {
            tracker_id: "work".parse().unwrap(),
            provider: "fake".parse().unwrap(),
            generation: Utc::now() - chrono::Duration::days(1),
            report: fake_report(),
        };
        let failure = HistoryEvent::Failure {
            tracker_id: "work".parse().unwrap(),
            provider: "fake".parse().unwrap(),
            attempted_at: Utc::now(),
            code: "timeout".into(),
        };
        app.history
            .record(&[leftover, failure], Utc::now())
            .unwrap();
        add_good(&app, "personal").await;
        add_good(&app, "work").await;
        let data = app.history(history_request(true)).unwrap().data;
        let generation = registry
            .load_manifest(&"work".parse().unwrap())
            .unwrap()
            .updated_at;
        let work: Vec<_> = data
            .observations
            .iter()
            .filter(|o| o.tracker_id == "work")
            .collect();
        assert_eq!(work.len(), 1);
        assert_eq!(work[0].tracker_generation, Some(generation));
        assert!(data.failures.is_empty());
        assert_eq!(
            data.observations
                .iter()
                .filter(|o| o.tracker_id == "personal")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn fetched_timestamps_are_truncated_to_microseconds_everywhere() {
        let temp = tempfile::tempdir().unwrap();
        let registry = FileRegistry::new(crate::AppPaths::isolated(temp.path()));
        let mut app = App::new(registry.clone()).unwrap();
        app.register_provider(Arc::new(FakeProvider::default()));
        add_good(&app, "personal").await;
        add_good(&app, "work").await;
        let result = app
            .usage(&[], max_age(chrono::Duration::zero()))
            .await
            .unwrap();
        let data = app
            .history(HistoryRequest {
                limit: 2,
                ..history_request(true)
            })
            .unwrap()
            .data;
        for report in &result.data.trackers {
            assert_eq!(report.observed_at.timestamp_subsec_nanos() % 1_000, 0);
            let recorded = data
                .observations
                .iter()
                .find(|o| o.tracker_id == report.id.as_str())
                .unwrap();
            assert_eq!(recorded.observed_at, report.observed_at);
            let cached = crate::ReportCache::new(registry.paths().tracker_cache(&report.id))
                .load(
                    registry.load_manifest(&report.id).unwrap().updated_at,
                    Utc::now(),
                )
                .unwrap();
            assert_eq!(cached.observed_at, report.observed_at);
        }
    }

    #[tokio::test]
    async fn until_alone_looks_back_seven_days_from_until() {
        let temp = tempfile::tempdir().unwrap();
        let registry = FileRegistry::new(crate::AppPaths::isolated(temp.path()));
        let provider = Arc::new(FakeProvider::default());
        let offset = Arc::new(std::sync::Mutex::new(chrono::Duration::zero()));
        let app = app_with_offset(registry, provider, offset.clone());
        add_good(&app, "personal").await;
        add_good(&app, "work").await;
        let recorded = Utc::now();
        // A month later, the default window no longer reaches the reports.
        *offset.lock().unwrap() = chrono::Duration::days(30);
        assert!(
            app.history(HistoryRequest::default())
                .unwrap()
                .data
                .observations
                .is_empty()
        );
        let until = TimeBound::At(recorded + chrono::Duration::days(1));
        let data = app
            .history(HistoryRequest {
                until: Some(until),
                ..HistoryRequest::default()
            })
            .unwrap()
            .data;
        assert_eq!(data.observations.len(), 2);
        // Eight days after them, they are out of the window again.
        let data = app
            .history(HistoryRequest {
                until: Some(TimeBound::At(recorded + chrono::Duration::days(8))),
                ..HistoryRequest::default()
            })
            .unwrap()
            .data;
        assert!(data.observations.is_empty());
    }

    #[tokio::test]
    async fn errors_before_the_fetch_are_not_recorded_as_failures() {
        let temp = tempfile::tempdir().unwrap();
        let registry = FileRegistry::new(crate::AppPaths::isolated(temp.path()));
        let provider = Arc::new(FakeProvider::default());
        let offset = Arc::new(std::sync::Mutex::new(chrono::Duration::zero()));
        let app = app_with_offset(registry.clone(), provider.clone(), offset);
        add_good(&app, "personal").await;
        add_good(&app, "work").await;
        std::fs::remove_file(
            registry
                .paths()
                .tracker_data(&"work".parse().unwrap())
                .join("credentials.json"),
        )
        .unwrap();
        let result = app
            .usage(&[], max_age(chrono::Duration::zero()))
            .await
            .unwrap();
        assert_eq!(result.errors.len(), 1);
        assert_eq!(result.errors[0].tracker_id.as_deref(), Some("work"));
        assert_eq!(*provider.fetches.lock().unwrap(), 1);
        let data = app.history(history_request(true)).unwrap().data;
        assert!(data.failures.is_empty(), "{:?}", data.failures);
    }

    #[tokio::test]
    async fn an_unwritable_history_is_a_warning() {
        let temp = tempfile::tempdir().unwrap();
        let registry = FileRegistry::new(crate::AppPaths::isolated(temp.path()));
        std::fs::create_dir_all(registry.paths().history_file()).unwrap();
        let mut app = App::new(registry).unwrap();
        app.register_provider(Arc::new(FakeProvider::default()));
        let added = app
            .add(AddRequest {
                id: "work".parse().unwrap(),
                provider: "fake".parse().unwrap(),
                name: None,
                description: None,
                input: input("good"),
            })
            .await
            .unwrap();
        assert_eq!(added.warnings[0].code, "history_unavailable");
        let result = app
            .usage(&[], max_age(chrono::Duration::zero()))
            .await
            .unwrap();
        assert_eq!(result.data.trackers.len(), 1);
        assert!(result.errors.is_empty());
        assert_eq!(result.warnings.len(), 1);
        assert_eq!(result.warnings[0].code, "history_unavailable");
        assert_eq!(
            app.history(HistoryRequest::default()).unwrap_err().code,
            "history_unavailable"
        );
    }

    #[tokio::test]
    async fn a_report_fetched_before_setup_changed_the_tracker_is_not_used() {
        let temp = tempfile::tempdir().unwrap();
        let registry = FileRegistry::new(crate::AppPaths::isolated(temp.path()));
        let provider = Arc::new(FakeProvider::default());
        let offset = Arc::new(std::sync::Mutex::new(chrono::Duration::zero()));
        let app = app_with_offset(registry.clone(), provider.clone(), offset.clone());
        add_good(&app, "personal").await;
        add_good(&app, "work").await;
        let work: TrackerId = "work".parse().unwrap();
        let before = registry.load_manifest(&work).unwrap().updated_at;

        *offset.lock().unwrap() = chrono::Duration::seconds(1);
        app.setup(&work, input("new")).await.unwrap();
        let after = registry.load_manifest(&work).unwrap().updated_at;
        assert_ne!(before, after);
        // A usage fetch that started with the old credentials finishes after
        // setup and caches the old account's report.
        let cache = crate::ReportCache::new(registry.paths().tracker_cache(&work));
        let mut old_account = fake_report();
        old_account.metrics.truncate(1);
        cache.store(&old_account, before);

        let result = app
            .usage(std::slice::from_ref(&work), UsageOptions::default())
            .await
            .unwrap();
        assert_eq!(*provider.fetches.lock().unwrap(), 1);
        assert!(!result.data.trackers[0].cached);
        assert_eq!(cache.load(after, Utc::now()).unwrap().metrics.len(), 2);

        // Nor is it a fallback when the next fetch fails.
        cache.store(&old_account, before);
        provider.fail.lock().unwrap().insert("work".into());
        let result = app
            .usage(std::slice::from_ref(&work), UsageOptions::default())
            .await
            .unwrap();
        assert!(result.data.trackers.is_empty());
        assert_eq!(result.errors.len(), 1);
    }

    /// Records a report with only the five-hour window for `id`, observed
    /// `age` ago with the tracker's current configuration.
    fn seed_window(app: &App, id: &str, used: f64, age: chrono::Duration) {
        let manifest = app.registry.load_manifest(&id.parse().unwrap()).unwrap();
        let observed_at = Utc::now() - age;
        let mut report = fake_report();
        report.observed_at = observed_at;
        report.metrics = vec![window(used, observed_at + age)];
        app.history
            .record(
                &[HistoryEvent::Observation {
                    tracker_id: manifest.id.clone(),
                    provider: manifest.provider.clone(),
                    generation: manifest.updated_at,
                    report,
                }],
                observed_at,
            )
            .unwrap();
    }

    #[tokio::test]
    async fn usage_projects_each_tracker_from_its_own_history() {
        let temp = tempfile::tempdir().unwrap();
        let registry = FileRegistry::new(crate::AppPaths::isolated(temp.path()));
        let provider = Arc::new(FakeProvider::default());
        // A clock with sub-microsecond digits, as on Linux, so tracker
        // generations are finer than the microseconds history stores.
        let offset = Arc::new(std::sync::Mutex::new(chrono::Duration::nanoseconds(789)));
        let app = app_with_offset(registry, provider.clone(), offset);
        for id in ["personal", "work"] {
            add_good(&app, id).await;
            let manifest = app.registry.load_manifest(&id.parse().unwrap()).unwrap();
            // The clock has sub-microsecond digits, but generations are
            // stored at the microseconds history uses.
            assert_eq!(manifest.updated_at.timestamp_subsec_nanos() % 1_000, 0);
        }
        // Personal burned 30 points in the past hour; work none.
        provider
            .windows
            .lock()
            .unwrap()
            .extend([("personal".to_owned(), 40.0), ("work".to_owned(), 20.0)]);
        seed_window(&app, "personal", 10.0, chrono::Duration::hours(1));
        seed_window(&app, "work", 20.0, chrono::Duration::hours(1));

        let options = UsageOptions {
            details: true,
            max_age: chrono::Duration::zero(),
        };
        let result = app.usage(&[], options).await.unwrap();
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        let [personal, work] = &result.data.trackers[..] else {
            panic!("two reports expected");
        };
        let projection = |report: &TrackerReport, id: &str| {
            report
                .metrics
                .iter()
                .find(|metric| metric.id == id)
                .unwrap()
                .projection
                .clone()
        };

        let busy = projection(personal, "window").unwrap();
        assert_eq!(busy.status, crate::ProjectionStatus::Ok);
        assert_eq!(busy.sample_count, 2);
        assert!((busy.rate_per_hour.unwrap() - 30.0).abs() < 0.01);
        // 60 points left at 30 an hour: two hours, before the reset in three.
        assert_eq!(busy.exhausts_before_reset, Some(true));
        let window_metric = personal.metrics.iter().find(|m| m.id == "window").unwrap();
        assert_eq!(
            busy.window_started_at,
            Some(window_metric.resets_at.unwrap() - chrono::Duration::hours(5))
        );
        // 40% used, about 40% of the window elapsed.
        assert!((busy.pace.unwrap() - 1.0).abs() < 0.02, "{:?}", busy.pace);
        assert_eq!(
            personal.assessment.projected_exhaustion_at,
            busy.projected_exhaustion_at
        );
        assert_eq!(personal.assessment.exhausts_before_reset, Some(true));
        assert_eq!(
            personal.assessment.status,
            crate::AssessmentStatus::Available
        );

        let idle = projection(work, "window").unwrap();
        assert_eq!(idle.rate_per_hour, Some(0.0));
        assert_eq!(idle.projected_exhaustion_at, None);
        assert_eq!(idle.exhausts_before_reset, Some(false));
        assert_eq!(work.assessment.exhausts_before_reset, Some(false));

        // Counters are never projected.
        assert_eq!(projection(personal, "requests"), None);
        assert_eq!(projection(personal, "tokens"), None);

        // A cached report is projected the same way, as the latest sample.
        let cached = app
            .usage(&[], max_age(chrono::Duration::hours(1)))
            .await
            .unwrap();
        assert!(cached.data.trackers[0].cached);
        assert_eq!(projection(&cached.data.trackers[0], "window"), Some(busy));
    }
}

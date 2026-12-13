use std::{fs, path::PathBuf};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::UsageReport;

use super::registry::{set_private_dir, set_private_file};

/// Default freshness window for cached usage reports.
pub const DEFAULT_CACHE_TTL: Duration = Duration::minutes(5);

const CACHE_FILE: &str = "usage.json";

/// How far in the future a cached report's `observed_at` may lie before the
/// report is distrusted. A clock that has jumped back would otherwise keep a
/// report fresh, or a fallback, for as long as the clocks disagree.
pub const MAX_CLOCK_SKEW: Duration = Duration::seconds(60);

/// Version of the cache entry format. Bump it whenever the meaning of a
/// cached report changes, so entries written by older versions, whose missing
/// fields would deserialize to misleading defaults, become cache misses.
///
/// Version 1 added `fallback` metrics and `accepts_requests`. Version 2 added
/// `generation`. Entries from before versioning are bare reports and also
/// miss.
const CACHE_FORMAT_VERSION: u32 = 2;

#[derive(Serialize)]
struct EntryRef<'a> {
    format_version: u32,
    generation: DateTime<Utc>,
    report: &'a UsageReport,
}

#[derive(Deserialize)]
struct Entry {
    format_version: u32,
    generation: DateTime<Utc>,
    report: UsageReport,
}

/// File-backed cache for one tracker's usage report.
///
/// Each entry records the tracker configuration it was fetched with, its
/// generation: the manifest's `updated_at` when the fetch started. Reading
/// with another generation misses, so a fetch that started before `setup`
/// changed the tracker can't serve the old account's report afterwards.
///
/// All operations are best-effort: any I/O or decoding problem on read is a
/// cache miss, and a failed store is dropped so caching never breaks usage
/// collection.
#[derive(Clone, Debug)]
pub struct ReportCache {
    path: PathBuf,
}

impl ReportCache {
    pub fn new(cache_dir: impl Into<PathBuf>) -> Self {
        Self {
            path: cache_dir.into().join(CACHE_FILE),
        }
    }

    /// Returns the cached report when [`ReportCache::load`] does and it was
    /// observed within `ttl`.
    pub fn fresh(
        &self,
        ttl: Duration,
        generation: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Option<UsageReport> {
        self.load(generation, now)
            .filter(|report| now.signed_duration_since(report.observed_at) <= ttl)
    }

    /// Returns the cached report, however old, when it exists, was written in
    /// the current cache format for `generation`, and was not observed more
    /// than [`MAX_CLOCK_SKEW`] after `now`.
    pub fn load(&self, generation: DateTime<Utc>, now: DateTime<Utc>) -> Option<UsageReport> {
        let bytes = fs::read(&self.path).ok()?;
        let entry: Entry = serde_json::from_slice(&bytes).ok()?;
        (entry.format_version == CACHE_FORMAT_VERSION
            && entry.generation == generation
            && entry.report.observed_at <= now + MAX_CLOCK_SKEW)
            .then_some(entry.report)
    }

    /// Atomically replaces the cache entry with `report`, fetched for the
    /// tracker configuration `generation`.
    pub fn store(&self, report: &UsageReport, generation: DateTime<Utc>) {
        let Some(parent) = self.path.parent() else {
            return;
        };
        if fs::create_dir_all(parent).is_err() {
            return;
        }
        let _ = set_private_dir(parent);
        let Ok(mut temp) = NamedTempFile::new_in(parent) else {
            return;
        };
        let entry = EntryRef {
            format_version: CACHE_FORMAT_VERSION,
            generation,
            report,
        };
        if serde_json::to_writer(temp.as_file_mut(), &entry).is_err()
            || temp.as_file().sync_all().is_err()
        {
            return;
        }
        if temp.persist(&self.path).is_ok() {
            let _ = set_private_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Map;

    use super::*;

    fn report(observed_at: DateTime<Utc>) -> UsageReport {
        UsageReport {
            accepts_requests: None,
            observed_at,
            identity: None,
            metrics: Vec::new(),
            attributes: Map::new(),
        }
    }

    fn generation() -> DateTime<Utc> {
        "2026-09-01T00:00:00Z".parse().unwrap()
    }

    #[test]
    fn a_missing_cache_file_is_a_miss() {
        let temp = tempfile::tempdir().unwrap();
        let cache = ReportCache::new(temp.path());
        assert_eq!(
            cache.fresh(DEFAULT_CACHE_TTL, generation(), Utc::now()),
            None
        );
        assert_eq!(cache.load(generation(), Utc::now()), None);
    }

    #[test]
    fn a_report_is_fresh_until_the_ttl_passes() {
        let temp = tempfile::tempdir().unwrap();
        let cache = ReportCache::new(temp.path());
        let observed_at = Utc::now();
        cache.store(&report(observed_at), generation());

        assert_eq!(
            cache.fresh(
                DEFAULT_CACHE_TTL,
                generation(),
                observed_at + Duration::minutes(4)
            ),
            Some(report(observed_at))
        );
        let later = observed_at + Duration::minutes(6);
        assert_eq!(cache.fresh(DEFAULT_CACHE_TTL, generation(), later), None);
        // An expired report can still be loaded, for example as a fallback.
        assert_eq!(cache.load(generation(), later), Some(report(observed_at)));
    }

    #[test]
    fn a_report_for_another_tracker_configuration_is_a_miss() {
        let temp = tempfile::tempdir().unwrap();
        let cache = ReportCache::new(temp.path());
        let observed_at = Utc::now();
        cache.store(&report(observed_at), generation());
        let reconfigured = generation() + Duration::seconds(1);
        assert_eq!(
            cache.fresh(DEFAULT_CACHE_TTL, reconfigured, observed_at),
            None
        );
        assert_eq!(cache.load(reconfigured, observed_at), None);
    }

    #[test]
    fn a_report_from_beyond_the_allowed_clock_skew_is_a_miss() {
        let temp = tempfile::tempdir().unwrap();
        let cache = ReportCache::new(temp.path());
        let now = Utc::now();
        let ahead = now + MAX_CLOCK_SKEW;
        cache.store(&report(ahead), generation());
        assert_eq!(
            cache.fresh(DEFAULT_CACHE_TTL, generation(), now),
            Some(report(ahead))
        );
        let too_far = ahead + Duration::seconds(1);
        cache.store(&report(too_far), generation());
        assert_eq!(cache.fresh(DEFAULT_CACHE_TTL, generation(), now), None);
        assert_eq!(cache.load(generation(), now), None);
    }

    #[test]
    fn entries_from_another_cache_format_are_a_miss() {
        let temp = tempfile::tempdir().unwrap();
        let cache = ReportCache::new(temp.path());
        let observed_at = Utc::now();
        let bare = serde_json::to_vec(&report(observed_at)).unwrap();
        fs::write(temp.path().join(CACHE_FILE), bare).unwrap();
        assert_eq!(cache.load(generation(), observed_at), None);

        // Version 1 entries have no generation.
        let previous = serde_json::json!({
            "format_version": 1,
            "report": report(observed_at),
        });
        fs::write(temp.path().join(CACHE_FILE), previous.to_string()).unwrap();
        assert_eq!(cache.load(generation(), observed_at), None);

        let future = serde_json::json!({
            "format_version": CACHE_FORMAT_VERSION + 1,
            "generation": generation(),
            "report": report(observed_at),
        });
        fs::write(temp.path().join(CACHE_FILE), future.to_string()).unwrap();
        assert_eq!(cache.load(generation(), observed_at), None);

        cache.store(&report(observed_at), generation());
        assert_eq!(
            cache.load(generation(), observed_at),
            Some(report(observed_at))
        );
    }

    #[test]
    fn a_corrupt_cache_file_is_a_miss_and_can_be_replaced() {
        let temp = tempfile::tempdir().unwrap();
        let cache = ReportCache::new(temp.path());
        fs::write(temp.path().join(CACHE_FILE), b"not json").unwrap();
        assert_eq!(cache.load(generation(), Utc::now()), None);

        let observed_at = Utc::now();
        cache.store(&report(observed_at), generation());
        assert_eq!(
            cache.fresh(DEFAULT_CACHE_TTL, generation(), observed_at),
            Some(report(observed_at))
        );
    }
}

//! Usage history in a SQLite database in the application data directory.
//!
//! The schema is versioned with `PRAGMA user_version` and only migrated
//! forward. Timestamps are stored as RFC 3339 UTC text with a fixed
//! microsecond precision, so text order is time order. Unknown values are
//! stored as `NULL`, never as zero.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{
    Connection, OptionalExtension, TransactionBehavior, params, params_from_iter,
    types::Value as SqlValue,
};
use serde_json::{Map, Value};

use crate::{
    HistoryData, HistoryEvent, HistoryFailure, HistoryMetric, HistoryObservation, HistoryQuery,
    Identity, ProjectionSample, TrackerError, TrackerId,
};

/// Samples for projections by tracker ID, then metric ID, oldest first.
pub type ProjectionSamples = BTreeMap<String, BTreeMap<String, Vec<ProjectionSample>>>;

use super::registry::{set_private_dir, set_private_file};

/// The file name of the history database in the data directory.
pub const HISTORY_FILE: &str = "history.sqlite3";

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Forward-only migrations. Migration `n` (counting from 1) takes the schema
/// from `user_version` `n - 1` to `n`. Never edit a released migration; add
/// a new one.
const MIGRATIONS: &[&str] = &[
    // 1: observations, their metrics, and failed fetches.
    "CREATE TABLE observations (
        id INTEGER PRIMARY KEY,
        tracker_id TEXT NOT NULL,
        provider_id TEXT NOT NULL,
        tracker_generation TEXT,
        observed_at TEXT NOT NULL,
        recorded_at TEXT NOT NULL,
        identity_account TEXT,
        identity_organization TEXT,
        identity_plan TEXT,
        accepts_requests INTEGER,
        attributes TEXT,
        UNIQUE (tracker_id, observed_at)
    );
    CREATE TABLE metric_samples (
        observation_id INTEGER NOT NULL REFERENCES observations(id) ON DELETE CASCADE,
        metric_id TEXT NOT NULL,
        label TEXT NOT NULL,
        kind TEXT NOT NULL,
        tier TEXT NOT NULL,
        unit TEXT NOT NULL,
        used REAL,
        remaining REAL,
        limit_value REAL,
        value REAL,
        period TEXT,
        resets_at TEXT,
        fallback INTEGER NOT NULL,
        attributes TEXT,
        PRIMARY KEY (observation_id, metric_id)
    );
    CREATE INDEX metric_samples_metric_id ON metric_samples(metric_id);
    CREATE TABLE fetch_failures (
        id INTEGER PRIMARY KEY,
        tracker_id TEXT NOT NULL,
        provider_id TEXT NOT NULL,
        attempted_at TEXT NOT NULL,
        error_code TEXT NOT NULL
    );
    CREATE INDEX fetch_failures_tracker_time ON fetch_failures(tracker_id, attempted_at);",
];

/// The schema version this build writes.
pub const HISTORY_SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

/// The usage history database. Each operation opens its own connection, so
/// several yaait processes can read and write at once.
#[derive(Clone, Debug)]
pub struct HistoryStore {
    path: PathBuf,
}

impl HistoryStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Records `events` in one transaction. An observation already recorded
    /// for the same tracker and time is skipped.
    pub fn record(
        &self,
        events: &[HistoryEvent],
        recorded_at: DateTime<Utc>,
    ) -> Result<(), TrackerError> {
        if events.is_empty() {
            return Ok(());
        }
        let mut connection = self.open(Access::Write)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(unavailable)?;
        for event in events {
            match event {
                HistoryEvent::Observation {
                    tracker_id,
                    provider,
                    generation,
                    report,
                } => {
                    let identity = report.identity.clone().unwrap_or_default();
                    let inserted = transaction
                        .execute(
                            "INSERT INTO observations (tracker_id, provider_id,
                                tracker_generation, observed_at, recorded_at,
                                identity_account, identity_organization, identity_plan,
                                accepts_requests, attributes)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                             ON CONFLICT (tracker_id, observed_at) DO NOTHING",
                            params![
                                tracker_id.as_str(),
                                provider.as_str(),
                                timestamp(*generation),
                                timestamp(report.observed_at),
                                timestamp(recorded_at),
                                identity.account,
                                identity.organization,
                                identity.plan,
                                report.accepts_requests,
                                attributes(&report.attributes),
                            ],
                        )
                        .map_err(unavailable)?;
                    if inserted == 0 {
                        continue;
                    }
                    let observation_id = transaction.last_insert_rowid();
                    for metric in &report.metrics {
                        transaction
                            .execute(
                                "INSERT INTO metric_samples (observation_id, metric_id, label,
                                    kind, tier, unit, used, remaining, limit_value, value,
                                    period, resets_at, fallback, attributes)
                                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                                    ?13, ?14)",
                                params![
                                    observation_id,
                                    metric.id,
                                    metric.label,
                                    enum_text(&metric.kind),
                                    enum_text(&metric.tier),
                                    metric.unit,
                                    metric.used,
                                    metric.remaining,
                                    metric.limit,
                                    metric.value,
                                    metric.period,
                                    metric.resets_at.map(timestamp),
                                    metric.fallback,
                                    attributes(&metric.attributes),
                                ],
                            )
                            .map_err(unavailable)?;
                    }
                }
                HistoryEvent::Failure {
                    tracker_id,
                    provider,
                    attempted_at,
                    code,
                } => {
                    transaction
                        .execute(
                            "INSERT INTO fetch_failures (tracker_id, provider_id, attempted_at,
                                error_code)
                             VALUES (?1, ?2, ?3, ?4)",
                            params![
                                tracker_id.as_str(),
                                provider.as_str(),
                                timestamp(*attempted_at),
                                code,
                            ],
                        )
                        .map_err(unavailable)?;
                }
            }
        }
        transaction.commit().map_err(unavailable)
    }

    /// Deletes every observation and failure of a tracker. A missing database
    /// has nothing to delete and is not created.
    pub fn remove_tracker(&self, id: &TrackerId) -> Result<(), TrackerError> {
        if !self.exists()? {
            return Ok(());
        }
        let mut connection = self.open(Access::Write)?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(unavailable)?;
        transaction
            .execute(
                "DELETE FROM observations WHERE tracker_id = ?1",
                [id.as_str()],
            )
            .map_err(unavailable)?;
        transaction
            .execute(
                "DELETE FROM fetch_failures WHERE tracker_id = ?1",
                [id.as_str()],
            )
            .map_err(unavailable)?;
        transaction.commit().map_err(unavailable)
    }

    /// Returns the history `query` selects, newest first. A missing database
    /// is an empty history and is not created.
    pub fn query(&self, query: &HistoryQuery) -> Result<HistoryData, TrackerError> {
        if query.trackers.is_empty() || query.limit == 0 || !self.exists()? {
            return Ok(HistoryData::default());
        }
        let connection = self.open(Access::Read)?;
        let trackers: Vec<&str> = query.trackers.iter().map(TrackerId::as_str).collect();
        let limit = i64::try_from(query.limit).unwrap_or(i64::MAX);
        // Shared leading parameters: the trackers, then the time bounds.
        let mut bound: Vec<SqlValue> = trackers
            .iter()
            .map(|id| SqlValue::Text((*id).to_owned()))
            .collect();
        bound.push(SqlValue::Text(timestamp(query.since)));
        bound.push(match query.until {
            Some(until) => SqlValue::Text(timestamp(until)),
            None => SqlValue::Null,
        });
        let tracker_list = placeholders(1, trackers.len());
        let (since_index, until_index) = (trackers.len() + 1, trackers.len() + 2);

        let mut values = bound.clone();
        let mut metric_filter = String::new();
        if !query.metrics.is_empty() {
            let list = placeholders(values.len() + 1, query.metrics.len());
            metric_filter = format!(
                " AND EXISTS (SELECT 1 FROM metric_samples s
                    WHERE s.observation_id = o.id AND s.metric_id IN ({list}))"
            );
            values.extend(query.metrics.iter().cloned().map(SqlValue::Text));
        }
        values.push(SqlValue::Integer(limit));
        let rows = connection
            .prepare(&format!(
                "SELECT id, tracker_id, provider_id, tracker_generation, observed_at,
                    identity_account, identity_organization, identity_plan
                 FROM observations o
                 WHERE tracker_id IN ({tracker_list})
                    AND observed_at >= ?{since_index}
                    AND (?{until_index} IS NULL OR observed_at <= ?{until_index}){metric_filter}
                 ORDER BY observed_at DESC, id DESC
                 LIMIT ?{}",
                values.len()
            ))
            .map_err(unavailable)?
            .query_map(params_from_iter(values.iter()), |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    HistoryObservation {
                        tracker_id: row.get(1)?,
                        provider: row.get(2)?,
                        tracker_generation: optional_time(row, 3)?,
                        observed_at: time(row, 4)?,
                        identity: identity(row.get(5)?, row.get(6)?, row.get(7)?),
                        metrics: Vec::new(),
                    },
                ))
            })
            .map_err(unavailable)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(unavailable)?;

        let sample_filter = if !query.metrics.is_empty() {
            format!(
                " AND metric_id IN ({})",
                placeholders(2, query.metrics.len())
            )
        } else if query.primary_only {
            " AND tier = 'primary'".into()
        } else {
            String::new()
        };
        let mut samples = connection
            .prepare(&format!(
                "SELECT metric_id, kind, tier, unit, used, remaining, limit_value, value,
                    period, resets_at
                 FROM metric_samples
                 WHERE observation_id = ?1{sample_filter}
                 ORDER BY rowid"
            ))
            .map_err(unavailable)?;
        let mut observations = Vec::with_capacity(rows.len());
        for (id, mut observation) in rows {
            let mut sample_values = vec![SqlValue::Integer(id)];
            sample_values.extend(query.metrics.iter().cloned().map(SqlValue::Text));
            observation.metrics = samples
                .query_map(params_from_iter(sample_values.iter()), |row| {
                    Ok(HistoryMetric {
                        id: row.get(0)?,
                        kind: row.get(1)?,
                        tier: row.get(2)?,
                        unit: row.get(3)?,
                        used: row.get(4)?,
                        remaining: row.get(5)?,
                        limit: row.get(6)?,
                        value: row.get(7)?,
                        period: row.get(8)?,
                        resets_at: optional_time(row, 9)?,
                    })
                })
                .map_err(unavailable)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(unavailable)?;
            observations.push(observation);
        }

        let mut values = bound;
        values.push(SqlValue::Integer(limit));
        let failures = connection
            .prepare(&format!(
                "SELECT tracker_id, provider_id, attempted_at, error_code
                 FROM fetch_failures
                 WHERE tracker_id IN ({tracker_list})
                    AND attempted_at >= ?{since_index}
                    AND (?{until_index} IS NULL OR attempted_at <= ?{until_index})
                 ORDER BY attempted_at DESC, id DESC
                 LIMIT ?{}",
                values.len()
            ))
            .map_err(unavailable)?
            .query_map(params_from_iter(values.iter()), |row| {
                Ok(HistoryFailure {
                    tracker_id: row.get(0)?,
                    provider: row.get(1)?,
                    attempted_at: time(row, 2)?,
                    code: row.get(3)?,
                })
            })
            .map_err(unavailable)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(unavailable)?;
        Ok(HistoryData {
            observations,
            failures,
        })
    }

    /// Returns the quota and balance samples of `trackers` observed at or
    /// after `since`, keyed by tracker ID and then metric ID, oldest first,
    /// in one read. A missing database has no samples and is not created.
    pub fn projection_samples(
        &self,
        trackers: &[TrackerId],
        since: DateTime<Utc>,
    ) -> Result<ProjectionSamples, TrackerError> {
        let mut result = ProjectionSamples::new();
        if trackers.is_empty() || !self.exists()? {
            return Ok(result);
        }
        let connection = self.open(Access::Read)?;
        let mut values: Vec<SqlValue> = trackers
            .iter()
            .map(|id| SqlValue::Text(id.as_str().to_owned()))
            .collect();
        values.push(SqlValue::Text(timestamp(since)));
        let rows = connection
            .prepare(&format!(
                "SELECT o.tracker_id, s.metric_id, o.tracker_generation, o.observed_at,
                    s.used, s.remaining, s.limit_value, s.value, s.resets_at
                 FROM observations o JOIN metric_samples s ON s.observation_id = o.id
                 WHERE o.tracker_id IN ({})
                    AND o.observed_at >= ?{}
                    AND s.kind IN ('quota', 'balance')
                 ORDER BY o.observed_at, o.id",
                placeholders(1, trackers.len()),
                values.len()
            ))
            .map_err(unavailable)?
            .query_map(params_from_iter(values.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    ProjectionSample {
                        generation: optional_time(row, 2)?,
                        observed_at: time(row, 3)?,
                        used: row.get(4)?,
                        remaining: row.get(5)?,
                        limit: row.get(6)?,
                        value: row.get(7)?,
                        resets_at: optional_time(row, 8)?,
                    },
                ))
            })
            .map_err(unavailable)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(unavailable)?;
        for (tracker, metric, sample) in rows {
            result
                .entry(tracker)
                .or_default()
                .entry(metric)
                .or_default()
                .push(sample);
        }
        Ok(result)
    }

    fn exists(&self) -> Result<bool, TrackerError> {
        match fs::symlink_metadata(&self.path) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(_) => Err(TrackerError::new(
                "history_unavailable",
                "could not inspect the usage history database",
            )),
        }
    }

    /// Opens the database, creating it owner-only if needed, and migrates it
    /// to the current schema.
    fn open(&self, access: Access) -> Result<Connection, TrackerError> {
        let parent = self
            .path
            .parent()
            .ok_or_else(|| TrackerError::new("history_unavailable", "invalid history path"))?;
        if !parent.exists() {
            fs::create_dir_all(parent).map_err(|_| {
                TrackerError::new(
                    "history_unavailable",
                    "could not create the application data directory",
                )
            })?;
            set_private_dir(parent)?;
        }
        match fs::symlink_metadata(&self.path) {
            Ok(metadata) if !metadata.is_file() || metadata.file_type().is_symlink() => {
                return Err(TrackerError::new(
                    "history_unavailable",
                    "usage history path is not a regular file",
                ));
            }
            Ok(_) => {}
            Err(_) => {
                // Create the file owner-only before SQLite opens it; SQLite
                // gives its WAL and shared-memory files the same permissions.
                let mut options = fs::OpenOptions::new();
                options.create(true).truncate(false).write(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                options.open(&self.path).map_err(|_| {
                    TrackerError::new(
                        "history_unavailable",
                        "could not create the usage history database",
                    )
                })?;
            }
        }
        set_private_file(&self.path)
            .map_err(|_| TrackerError::new("history_unavailable", "could not secure history"))?;
        let mut connection = Connection::open(&self.path).map_err(unavailable)?;
        connection.busy_timeout(BUSY_TIMEOUT).map_err(unavailable)?;
        connection
            .pragma_update(None, "foreign_keys", true)
            .map_err(unavailable)?;
        enable_wal(&connection)?;
        migrate(&mut connection, access)?;
        Ok(connection)
    }
}

/// Switches a new database to write-ahead logging, which lets readers and a
/// writer work at once. The mode is stored in the file, so this only changes
/// anything on first use. SQLite doesn't wait for the busy timeout here when
/// another process opens the new database at the same time, so retry.
fn enable_wal(connection: &Connection) -> Result<(), TrackerError> {
    let started = std::time::Instant::now();
    loop {
        let mode = connection
            .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0));
        match mode {
            Ok(mode) if mode.eq_ignore_ascii_case("wal") => return Ok(()),
            Ok(_) => {
                return Err(TrackerError::new(
                    "history_unavailable",
                    "could not enable write-ahead logging for the usage history",
                ));
            }
            Err(rusqlite::Error::SqliteFailure(error, _))
                if error.code == rusqlite::ErrorCode::DatabaseBusy
                    && started.elapsed() < BUSY_TIMEOUT =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(unavailable(error)),
        }
    }
}

/// What a connection is opened for. A newer yaait only adds to the schema,
/// so this version can still read a newer database, but must not write to it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Read,
    Write,
}

fn migrate(connection: &mut Connection, access: Access) -> Result<(), TrackerError> {
    let version = |connection: &Connection| -> Result<i64, TrackerError> {
        connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(unavailable)
    };
    let current = version(connection)?;
    if current == HISTORY_SCHEMA_VERSION {
        return Ok(());
    }
    if current > HISTORY_SCHEMA_VERSION {
        if access == Access::Read {
            return Ok(());
        }
        return Err(TrackerError::new(
            "history_unavailable",
            "usage history was written by a newer yaait version",
        )
        .detail("schema_version", current));
    }
    // Another process may migrate at the same time: take the write lock, then
    // read the version again.
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(unavailable)?;
    let current: i64 = transaction
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .optional()
        .map_err(unavailable)?
        .unwrap_or(0);
    for (index, migration) in MIGRATIONS.iter().enumerate() {
        let target = index as i64 + 1;
        if target <= current {
            continue;
        }
        transaction.execute_batch(migration).map_err(unavailable)?;
        transaction
            .pragma_update(None, "user_version", target)
            .map_err(unavailable)?;
    }
    transaction.commit().map_err(unavailable)
}

/// The SQLite error stays out of the message: it can name file paths.
fn unavailable(_error: rusqlite::Error) -> TrackerError {
    TrackerError::new(
        "history_unavailable",
        "could not access the usage history database",
    )
}

fn placeholders(first: usize, count: usize) -> String {
    (first..first + count)
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// RFC 3339 UTC with a fixed precision, so text order is time order.
fn timestamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Micros, true)
}

/// A stored timestamp. One that doesn't parse is an error, never a made-up
/// time.
fn time(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<DateTime<Utc>> {
    let raw: String = row.get(index)?;
    DateTime::parse_from_rfc3339(&raw)
        .map(|at| at.with_timezone(&Utc))
        .map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                index,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })
}

fn optional_time(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<Option<DateTime<Utc>>> {
    match row.get_ref(index)? {
        rusqlite::types::ValueRef::Null => Ok(None),
        _ => time(row, index).map(Some),
    }
}

fn enum_text<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn attributes(attributes: &Map<String, Value>) -> Option<String> {
    (!attributes.is_empty()).then(|| Value::Object(attributes.clone()).to_string())
}

fn identity(
    account: Option<String>,
    organization: Option<String>,
    plan: Option<String>,
) -> Option<Identity> {
    (account.is_some() || organization.is_some() || plan.is_some()).then_some(Identity {
        account,
        organization,
        plan,
    })
}

#[cfg(test)]
mod tests {
    use chrono::Duration;

    use super::*;
    use crate::{MetricKind, MetricTier, UsageMetric, UsageReport};

    fn at(raw: &str) -> DateTime<Utc> {
        raw.parse().unwrap()
    }

    fn quota(id: &str, tier: MetricTier, used: Option<f64>, limit: Option<f64>) -> UsageMetric {
        UsageMetric {
            id: id.into(),
            label: id.into(),
            kind: MetricKind::Quota,
            tier,
            fallback: false,
            unit: "percent".into(),
            used,
            remaining: None,
            limit,
            value: None,
            period: Some("5h".into()),
            resets_at: Some(at("2026-12-13T15:00:00Z")),
            attributes: Map::new(),
        }
    }

    fn report(observed_at: DateTime<Utc>) -> UsageReport {
        UsageReport {
            observed_at,
            accepts_requests: None,
            identity: None,
            metrics: vec![
                quota("five-hour", MetricTier::Primary, Some(42.0), Some(100.0)),
                quota("opus", MetricTier::Detail, Some(1.5), None),
            ],
            attributes: Map::new(),
        }
    }

    fn observation(tracker: &str, observed_at: DateTime<Utc>) -> HistoryEvent {
        HistoryEvent::Observation {
            tracker_id: tracker.parse().unwrap(),
            provider: "claude-code".parse().unwrap(),
            generation: at("2026-12-01T00:00:00Z"),
            report: report(observed_at),
        }
    }

    fn failure(tracker: &str, attempted_at: DateTime<Utc>) -> HistoryEvent {
        HistoryEvent::Failure {
            tracker_id: tracker.parse().unwrap(),
            provider: "claude-code".parse().unwrap(),
            attempted_at,
            code: "timeout".into(),
        }
    }

    fn query(trackers: &[&str]) -> HistoryQuery {
        HistoryQuery {
            trackers: trackers.iter().map(|id| id.parse().unwrap()).collect(),
            metrics: Vec::new(),
            primary_only: false,
            since: at("2026-01-01T00:00:00Z"),
            until: None,
            limit: 1000,
        }
    }

    fn store() -> (tempfile::TempDir, HistoryStore) {
        let temp = tempfile::tempdir().unwrap();
        let store = HistoryStore::new(temp.path().join("data").join(HISTORY_FILE));
        (temp, store)
    }

    fn count(store: &HistoryStore, table: &str) -> i64 {
        Connection::open(store.path())
            .unwrap()
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
    }

    #[test]
    fn migrates_an_empty_database_and_reopens_idempotently() {
        let (_temp, store) = store();
        // Reading a missing database creates nothing.
        assert_eq!(
            store.query(&query(&["claude-work"])).unwrap(),
            HistoryData::default()
        );
        assert!(!store.path().exists());

        store
            .record(&[observation("claude-work", Utc::now())], Utc::now())
            .unwrap();
        let connection = store.open(Access::Write).unwrap();
        let version: i64 = connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, HISTORY_SCHEMA_VERSION);
        let mode: String = connection
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        let foreign_keys: bool = connection
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .unwrap();
        assert!(foreign_keys);
        drop(connection);
        store.open(Access::Write).unwrap();
        assert_eq!(count(&store, "observations"), 1);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(store.path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn refuses_a_schema_from_a_newer_version() {
        let (_temp, store) = store();
        store
            .record(&[failure("claude-work", Utc::now())], Utc::now())
            .unwrap();
        Connection::open(store.path())
            .unwrap()
            .pragma_update(None, "user_version", HISTORY_SCHEMA_VERSION + 1)
            .unwrap();
        let error = store
            .record(&[failure("claude-work", Utc::now())], Utc::now())
            .unwrap_err();
        assert_eq!(error.code, "history_unavailable");
        assert_eq!(
            store
                .remove_tracker(&"claude-work".parse().unwrap())
                .unwrap_err()
                .code,
            "history_unavailable"
        );
        // Newer schemas only add, so it can still be read.
        let data = store.query(&query(&["claude-work"])).unwrap();
        assert_eq!(data.failures.len(), 1);
    }

    #[test]
    fn an_unparseable_stored_timestamp_is_an_error() {
        let (_temp, store) = store();
        let base = at("2026-12-13T12:00:00Z");
        store
            .record(
                &[
                    observation("claude-work", base),
                    failure("claude-work", base),
                ],
                base,
            )
            .unwrap();
        let connection = Connection::open(store.path()).unwrap();
        connection
            .execute(
                "UPDATE fetch_failures SET attempted_at = '2026-12-13Tgarbage'",
                [],
            )
            .unwrap();
        let error = store.query(&query(&["claude-work"])).unwrap_err();
        assert_eq!(error.code, "history_unavailable");
        connection
            .execute("DELETE FROM fetch_failures", [])
            .unwrap();
        connection
            .execute("UPDATE metric_samples SET resets_at = 'soon'", [])
            .unwrap();
        let error = store.query(&query(&["claude-work"])).unwrap_err();
        assert_eq!(error.code, "history_unavailable");
    }

    #[test]
    fn records_and_queries_newest_first_per_tracker_and_metric() {
        let (_temp, store) = store();
        let base = at("2026-12-13T12:00:00Z");
        store
            .record(
                &[
                    observation("claude-work", base),
                    observation("claude-personal", base),
                    observation("claude-work", base + Duration::minutes(5)),
                    failure("claude-work", base + Duration::minutes(10)),
                    failure("claude-personal", base + Duration::minutes(10)),
                ],
                base + Duration::minutes(10),
            )
            .unwrap();
        // The same observation again is skipped.
        store
            .record(&[observation("claude-work", base)], base)
            .unwrap();
        assert_eq!(count(&store, "observations"), 3);
        assert_eq!(count(&store, "metric_samples"), 6);

        let data = store.query(&query(&["claude-work"])).unwrap();
        assert_eq!(data.observations.len(), 2);
        assert_eq!(
            data.observations[0].observed_at,
            base + Duration::minutes(5)
        );
        assert_eq!(data.observations[1].observed_at, base);
        assert_eq!(
            data.observations[0].tracker_generation,
            Some(at("2026-12-01T00:00:00Z"))
        );
        assert_eq!(data.observations[0].metrics.len(), 2);
        assert_eq!(data.failures.len(), 1);
        assert_eq!(data.failures[0].tracker_id, "claude-work");
        assert_eq!(data.failures[0].code, "timeout");

        let mut primary = query(&["claude-work", "claude-personal"]);
        primary.primary_only = true;
        let data = store.query(&primary).unwrap();
        assert_eq!(data.observations.len(), 3);
        assert!(
            data.observations
                .iter()
                .all(|o| o.metrics.len() == 1 && o.metrics[0].id == "five-hour")
        );

        // A named metric is returned even when it is a detail metric.
        let mut named = primary.clone();
        named.metrics = vec!["opus".into()];
        let data = store.query(&named).unwrap();
        assert_eq!(data.observations.len(), 3);
        assert!(data.observations.iter().all(|o| o.metrics[0].id == "opus"));
        named.metrics = vec!["missing".into()];
        assert!(store.query(&named).unwrap().observations.is_empty());

        let mut window = query(&["claude-work", "claude-personal"]);
        window.since = base + Duration::minutes(1);
        window.until = Some(base + Duration::minutes(5));
        let data = store.query(&window).unwrap();
        assert_eq!(data.observations.len(), 1);
        assert!(data.failures.is_empty());

        let mut limited = query(&["claude-work", "claude-personal"]);
        limited.limit = 1;
        let data = store.query(&limited).unwrap();
        assert_eq!(data.observations.len(), 1);
        assert_eq!(data.failures.len(), 1);
    }

    #[test]
    fn unknown_values_stay_null() {
        let (_temp, store) = store();
        let base = at("2026-12-13T12:00:00Z");
        store
            .record(&[observation("claude-work", base)], base)
            .unwrap();
        let data = store.query(&query(&["claude-work"])).unwrap();
        let opus = &data.observations[0].metrics[1];
        assert_eq!(opus.used, Some(1.5));
        assert_eq!(opus.limit, None);
        assert_eq!(opus.remaining, None);
        assert_eq!(opus.value, None);
        assert_eq!(data.observations[0].identity, None);
        let nulls: i64 = Connection::open(store.path())
            .unwrap()
            .query_row(
                "SELECT count(*) FROM metric_samples
                 WHERE metric_id = 'opus' AND limit_value IS NULL AND remaining IS NULL
                    AND value IS NULL AND attributes IS NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(nulls, 1);
        let accepts: Option<bool> = Connection::open(store.path())
            .unwrap()
            .query_row("SELECT accepts_requests FROM observations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(accepts, None);
    }

    #[test]
    fn removing_a_tracker_cascades_to_its_metrics_only() {
        let (_temp, store) = store();
        let base = at("2026-12-13T12:00:00Z");
        store
            .record(
                &[
                    observation("claude-work", base),
                    observation("claude-personal", base),
                    failure("claude-work", base),
                    failure("claude-personal", base),
                ],
                base,
            )
            .unwrap();
        store
            .remove_tracker(&"claude-work".parse().unwrap())
            .unwrap();
        assert_eq!(count(&store, "observations"), 1);
        assert_eq!(count(&store, "metric_samples"), 2);
        assert_eq!(count(&store, "fetch_failures"), 1);
        let data = store
            .query(&query(&["claude-work", "claude-personal"]))
            .unwrap();
        assert!(
            data.observations
                .iter()
                .all(|o| o.tracker_id == "claude-personal")
        );
        assert!(
            data.failures
                .iter()
                .all(|f| f.tracker_id == "claude-personal")
        );
    }

    #[test]
    fn concurrent_writers_all_succeed() {
        let (_temp, store) = store();
        let base = at("2026-12-13T12:00:00Z");
        let threads: Vec<_> = ["claude-work", "claude-personal"]
            .into_iter()
            .map(|tracker| {
                let store = store.clone();
                std::thread::spawn(move || {
                    for minute in 0..50 {
                        let when = base + Duration::minutes(minute);
                        store
                            .record(&[observation(tracker, when), failure(tracker, when)], when)
                            .unwrap();
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(count(&store, "observations"), 100);
        assert_eq!(count(&store, "metric_samples"), 200);
        assert_eq!(count(&store, "fetch_failures"), 100);
    }

    #[test]
    fn a_path_that_is_not_a_file_is_unavailable() {
        let (_temp, store) = store();
        fs::create_dir_all(store.path()).unwrap();
        let error = store
            .record(&[failure("claude-work", Utc::now())], Utc::now())
            .unwrap_err();
        assert_eq!(error.code, "history_unavailable");
        assert!(!error.message.contains(HISTORY_FILE));
    }
}

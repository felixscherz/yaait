use serde::Serialize;
use serde_json::Value;

use crate::TrackerError;

#[derive(Clone, Debug, Serialize)]
pub struct Envelope {
    pub schema_version: u32,
    pub command: String,
    pub ok: bool,
    pub partial: bool,
    pub data: Value,
    pub warnings: Vec<TrackerError>,
    pub errors: Vec<TrackerError>,
}

impl Envelope {
    pub fn success<T: Serialize>(
        command: impl Into<String>,
        data: T,
        warnings: Vec<TrackerError>,
    ) -> Self {
        Self {
            schema_version: 2,
            command: command.into(),
            ok: true,
            partial: false,
            data: serde_json::to_value(data).unwrap_or(Value::Null),
            warnings,
            errors: Vec::new(),
        }
    }

    pub fn failure(command: impl Into<String>, error: TrackerError) -> Self {
        Self {
            schema_version: 2,
            command: command.into(),
            ok: false,
            partial: false,
            data: Value::Null,
            warnings: Vec::new(),
            errors: vec![error],
        }
    }

    pub fn usage<T: Serialize>(
        data: T,
        warnings: Vec<TrackerError>,
        errors: Vec<TrackerError>,
    ) -> Self {
        let reports_present = serde_json::to_value(&data)
            .ok()
            .and_then(|value| {
                value
                    .get("trackers")?
                    .as_array()
                    .map(|items| !items.is_empty())
            })
            .unwrap_or(false);
        let failed = !errors.is_empty();
        Self {
            schema_version: 2,
            command: "usage".into(),
            ok: !failed,
            partial: failed && reports_present,
            data: serde_json::to_value(data).unwrap_or(Value::Null),
            warnings,
            errors,
        }
    }

    /// The response of `yaait check`. `ok` says whether every selected
    /// tracker reported, not whether the check passed; that is `data.passed`.
    fn check_exit_code(&self) -> u8 {
        let Some(passed) = self.data.get("passed").and_then(Value::as_bool) else {
            return 1;
        };
        if passed {
            return 0;
        }
        if self.ok {
            return 3;
        }
        // The check failed and some tracker errored. In `all` mode a failure
        // of a tracker that did report decides the outcome; otherwise the
        // erroring trackers could have changed it. In `any` mode nothing
        // passed, so the erroring trackers always could have.
        let definite_failure = self.data.get("mode").and_then(Value::as_str) == Some("all")
            && self
                .data
                .get("trackers")
                .and_then(Value::as_array)
                .is_some_and(|trackers| {
                    trackers.iter().any(|tracker| {
                        tracker.get("passed").and_then(Value::as_bool) == Some(false)
                            && tracker.get("reason").and_then(Value::as_str) != Some("error")
                    })
                });
        if definite_failure { 3 } else { 1 }
    }

    pub fn check<T: Serialize>(
        data: T,
        warnings: Vec<TrackerError>,
        errors: Vec<TrackerError>,
    ) -> Self {
        Self {
            schema_version: 2,
            command: "check".into(),
            ok: errors.is_empty(),
            partial: false,
            data: serde_json::to_value(data).unwrap_or(Value::Null),
            warnings,
            errors,
        }
    }

    /// The process exit status: `0` success, `1` failure, `2` partial usage
    /// results. `check` exits by its outcome, `0` passed or `3` failed, when
    /// the outcome holds whatever the trackers that failed to report would
    /// have said, and `1` otherwise.
    pub fn exit_code(&self) -> u8 {
        if self.command == "check" {
            return self.check_exit_code();
        }
        if self.partial {
            2
        } else if self.ok {
            0
        } else {
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn check_exit_codes_follow_the_decided_outcome() {
        let error = || vec![TrackerError::new("timeout", "timed out").tracker("broken")];
        let entry = |passed: bool, reason: Value| json!({"passed": passed, "reason": reason});
        let errored = entry(false, json!("error"));
        let data = |passed: bool, mode: &str, trackers: Vec<Value>| json!({"passed": passed, "mode": mode, "trackers": trackers});
        let cases = [
            // Every tracker reported.
            (data(true, "all", vec![entry(true, Value::Null)]), vec![], 0),
            (
                data(false, "all", vec![entry(false, json!("exhausted"))]),
                vec![],
                3,
            ),
            // all: a reported failure decides it.
            (
                data(
                    false,
                    "all",
                    vec![entry(false, json!("unknown")), errored.clone()],
                ),
                error(),
                3,
            ),
            // all: every reported tracker passed, the error could change it.
            (
                data(
                    false,
                    "all",
                    vec![entry(true, Value::Null), errored.clone()],
                ),
                error(),
                1,
            ),
            // any: one pass decides it.
            (
                data(true, "any", vec![entry(true, Value::Null), errored.clone()]),
                error(),
                0,
            ),
            // any: nothing passed, the error could change it.
            (
                data(
                    false,
                    "any",
                    vec![entry(false, json!("exhausted")), errored.clone()],
                ),
                error(),
                1,
            ),
        ];
        for (data, errors, code) in cases {
            let envelope = Envelope::check(&data, vec![], errors);
            assert!(!envelope.partial);
            assert_eq!(envelope.exit_code(), code, "{data}");
        }
        let nothing = Envelope::check(Value::Null, vec![], error());
        assert_eq!(nothing.exit_code(), 1);
        let check_error = Envelope::failure("check", TrackerError::invalid("bad"));
        assert_eq!(check_error.exit_code(), 1);
    }
}

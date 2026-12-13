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
    /// results. `check` instead exits `0` when the check passed, `3` when it
    /// failed and every tracker reported, and `1` otherwise.
    pub fn exit_code(&self) -> u8 {
        if self.command == "check" {
            return match self.data.get("passed").and_then(Value::as_bool) {
                Some(true) => 0,
                Some(false) if self.ok => 3,
                _ => 1,
            };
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
    fn check_exit_codes_separate_failure_from_errors() {
        let error = || vec![TrackerError::new("timeout", "timed out").tracker("work")];
        let passed = json!({"passed": true});
        let failed = json!({"passed": false});
        assert_eq!(Envelope::check(&passed, vec![], vec![]).exit_code(), 0);
        assert_eq!(Envelope::check(&passed, vec![], error()).exit_code(), 0);
        assert_eq!(Envelope::check(&failed, vec![], vec![]).exit_code(), 3);
        assert_eq!(Envelope::check(&failed, vec![], error()).exit_code(), 1);
        let check_error = Envelope::failure("check", TrackerError::invalid("bad"));
        assert_eq!(check_error.exit_code(), 1);
        assert!(!Envelope::check(&passed, vec![], error()).partial);
    }
}

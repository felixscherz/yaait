use serde::Serialize;
use serde_json::Value;

use crate::{CheckOutcome, TrackerError};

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

    /// `check` exits by the domain's outcome: `0` passed, `3` failed, and `1`
    /// undecided or when there is no outcome, such as an invalid argument.
    fn check_exit_code(&self) -> u8 {
        let outcome = self
            .data
            .get("outcome")
            .cloned()
            .and_then(|outcome| serde_json::from_value::<CheckOutcome>(outcome).ok());
        match outcome {
            Some(CheckOutcome::Passed) => 0,
            Some(CheckOutcome::Failed) => 3,
            Some(CheckOutcome::Undecided) | None => 1,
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
    fn check_exit_codes_map_the_outcome() {
        for (outcome, code) in [("passed", 0), ("failed", 3), ("undecided", 1)] {
            let data = json!({"passed": outcome == "passed", "outcome": outcome});
            let envelope = Envelope::check(&data, vec![], vec![]);
            assert!(!envelope.partial);
            assert_eq!(envelope.exit_code(), code, "{outcome}");
        }
        let error = vec![TrackerError::new("no_trackers", "none")];
        assert_eq!(Envelope::check(Value::Null, vec![], error).exit_code(), 1);
        let check_error = Envelope::failure("check", TrackerError::invalid("bad"));
        assert_eq!(check_error.exit_code(), 1);
    }
}

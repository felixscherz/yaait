use serde_json::Value;

use super::Envelope;
use crate::TrackerError;

pub struct Rendered {
    pub stdout: String,
    pub stderr: String,
}

/// Choices that change the human output but are not part of the response.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// The detailed usage view, which also says where each report came from.
    /// `history` sends every metric in its data either way.
    pub details: bool,
}

pub fn render(envelope: &Envelope) -> Rendered {
    render_with(envelope, Options::default())
}

pub fn render_with(envelope: &Envelope, options: Options) -> Rendered {
    let stdout = match envelope.command.as_str() {
        "usage" => {
            let rendered = render_usage(&envelope.data, options);
            if rendered.is_empty() && envelope.errors.is_empty() {
                "no trackers configured\n".into()
            } else {
                rendered
            }
        }
        "check" => render_check(&envelope.data),
        // A failed command has no data; its errors go to stderr.
        "history" if envelope.data.is_null() => String::new(),
        "history" => render_history(&envelope.data),
        "list" => render_tracker_list(&envelope.data),
        "show" => render_tracker_detail(&envelope.data),
        "add" => confirmation("added tracker", &envelope.data),
        "setup" => confirmation("updated tracker", &envelope.data),
        "enable" => confirmation("enabled tracker", &envelope.data),
        "disable" => confirmation("disabled tracker", &envelope.data),
        "remove" => render_remove(&envelope.data),
        "providers.list" => render_provider_list(&envelope.data),
        "providers.describe" => render_provider_detail(&envelope.data),
        "debug" => render_debug(&envelope.data),
        "update" => text(&envelope.data, "message")
            .unwrap_or_default()
            .to_owned(),
        _ => String::new(),
    };
    let mut stderr = String::new();
    for warning in &envelope.warnings {
        push_diagnostic(&mut stderr, "warning", warning);
    }
    for error in &envelope.errors {
        push_diagnostic(&mut stderr, "error", error);
    }
    Rendered {
        stdout: stdout.trim_end().to_owned(),
        stderr: stderr.trim_end().to_owned(),
    }
}

fn render_usage(data: &Value, options: Options) -> String {
    let mut out = String::new();
    let Some(trackers) = data.get("trackers").and_then(Value::as_array) else {
        return out;
    };
    for tracker in trackers {
        push_line(&mut out, 0, &tracker_header(tracker));
        if options.details
            && let Some(line) = observation_line(tracker)
        {
            push_line(&mut out, 4, &line);
        }
        let Some(metrics) = tracker.get("metrics").and_then(Value::as_array) else {
            continue;
        };
        let mut sorted: Vec<&Value> = metrics.iter().collect();
        sorted.sort_by_key(|metric| metric.get("tier").and_then(Value::as_str) != Some("primary"));
        let single = sorted.len() == 1;
        let observed_at = text(tracker, "observed_at");
        for metric in sorted {
            let mut lines = metric_lines(metric, observed_at);
            let projection = projection_line(metric, observed_at, options.details);
            if metric.get("value").is_some() {
                for line in lines {
                    push_line(&mut out, 4, &line);
                }
                if let Some(projection) = projection {
                    push_line(&mut out, 8, &projection);
                }
            } else if single {
                lines.extend(projection);
                for line in lines {
                    push_line(&mut out, 4, &line);
                }
            } else {
                lines.extend(projection);
                let label = text(metric, "label").unwrap_or("metric");
                push_line(&mut out, 4, &format!("{label}:"));
                for line in lines {
                    push_line(&mut out, 8, &line);
                }
            }
        }
    }
    out
}

fn render_check(data: &Value) -> String {
    let mut out = String::new();
    let Some(trackers) = data.get("trackers").and_then(Value::as_array) else {
        return out;
    };
    for tracker in trackers {
        let id = text(tracker, "id").unwrap_or("unknown");
        let passed = tracker.get("passed").and_then(Value::as_bool) == Some(true);
        let verdict = if passed { "pass" } else { "fail" };
        push_line(
            &mut out,
            0,
            &format!("{verdict}  {id} ({})", check_note(tracker, data)),
        );
    }
    let passing = trackers
        .iter()
        .filter(|tracker| tracker.get("passed").and_then(Value::as_bool) == Some(true))
        .count();
    let overall = if data.get("passed").and_then(Value::as_bool) == Some(true) {
        "passed"
    } else {
        "failed"
    };
    let required = match text(data, "mode") {
        Some("any") => "at least one required",
        _ => "all required",
    };
    push_line(
        &mut out,
        0,
        &format!(
            "check {overall}: {passing} of {} trackers pass, {required}",
            trackers.len()
        ),
    );
    out
}

/// One line per metric of each observation and one per failed fetch, newest
/// first, with the tracker IDs aligned.
fn render_history(data: &Value) -> String {
    let empty = Vec::new();
    let observations = data
        .get("observations")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let failures = data
        .get("failures")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    // (time, tracker, text), sorted newest first.
    let mut rows: Vec<(chrono::DateTime<chrono::FixedOffset>, &str, String)> = Vec::new();
    for observation in observations {
        let Some(at) = text(observation, "observed_at").and_then(parse_time) else {
            continue;
        };
        let tracker = text(observation, "tracker_id").unwrap_or("unknown");
        let metrics = observation
            .get("metrics")
            .and_then(Value::as_array)
            .unwrap_or(&empty);
        if metrics.is_empty() {
            rows.push((at, tracker, "no metrics".into()));
        }
        for metric in metrics {
            let id = text(metric, "id").unwrap_or("metric");
            rows.push((at, tracker, format!("{id}  {}", history_amount(metric))));
        }
    }
    for failure in failures {
        let Some(at) = text(failure, "attempted_at").and_then(parse_time) else {
            continue;
        };
        let tracker = text(failure, "tracker_id").unwrap_or("unknown");
        let code = text(failure, "code").unwrap_or("unknown");
        rows.push((at, tracker, format!("fetch failed: {code}")));
    }
    if rows.is_empty() {
        return "no history recorded in this period\n".into();
    }
    // Stable, so the metrics of one observation keep their order.
    rows.sort_by_key(|row| std::cmp::Reverse(row.0));
    let width = rows.iter().map(|row| row.1.len()).max().unwrap_or(0);
    let mut out = String::new();
    for (at, tracker, line) in rows {
        let at = at.format("%Y-%m-%d %H:%M:%SZ");
        push_line(&mut out, 0, &format!("{at}  {tracker:<width$}  {line}"));
    }
    out
}

/// A history metric's amounts in a few words, such as "used 42 of 100
/// percent". Unknown amounts read as unknown, never zero.
fn history_amount(metric: &Value) -> String {
    let unit = text(metric, "unit").unwrap_or("");
    if let Some(value) = number(metric, "value") {
        let kind = text(metric, "kind").unwrap_or("value");
        return format!("{kind} {}", amount_with_unit(value, unit));
    }
    let limit = number(metric, "limit");
    let remaining = number(metric, "remaining");
    let used = number(metric, "used").or_else(|| {
        limit
            .zip(remaining)
            .map(|(limit, remaining)| (limit - remaining).max(0.0))
    });
    match (used, remaining, limit) {
        (Some(used), _, Some(limit)) => format!(
            "used {} of {}{}",
            fmt_amount(used, unit),
            fmt_amount(limit, unit),
            unit_suffix(unit, limit)
        ),
        (Some(used), _, None) => format!("used {}", amount_with_unit(used, unit)),
        (None, Some(remaining), _) => format!("remaining {}", amount_with_unit(remaining, unit)),
        (None, None, Some(limit)) => format!("limit {}", amount_with_unit(limit, unit)),
        (None, None, None) => "unknown".into(),
    }
}

fn parse_time(raw: &str) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    chrono::DateTime::parse_from_rfc3339(raw).ok()
}

/// Why a tracker passed or failed the check, in a few words.
fn check_note(tracker: &Value, data: &Value) -> String {
    let assessment = tracker.get("assessment").unwrap_or(&Value::Null);
    let status = text(assessment, "status").unwrap_or("unknown");
    let ratio = number(assessment, "remaining_ratio");
    let with_ratio = |status: &str| match ratio {
        Some(ratio) => format!("{status}, {} left", fmt_floor_percent(ratio)),
        None => status.to_owned(),
    };
    let threshold = number(data, "min_remaining")
        .map(fmt_threshold)
        .unwrap_or_default();
    match text(tracker, "reason") {
        None if status == "unknown" => "unknown budget, allowed".into(),
        None if ratio.is_none() && data.get("min_remaining").is_some_and(Value::is_number) => {
            format!("{status}, balance has no ratio, allowed")
        }
        None => with_ratio(status),
        Some("exhausted") => match text(assessment, "available_again_at") {
            Some(again) => {
                let mut note = format!("exhausted until {}", fmt_timestamp(again));
                if let Some(relative) = text(tracker, "observed_at")
                    .and_then(|observed_at| relative_timestamp(again, observed_at))
                {
                    note.push_str(&format!(", {relative}"));
                }
                note
            }
            None => "exhausted".into(),
        },
        Some("unknown") => "unknown budget".into(),
        Some("ratio_unknown") => "balance has no ratio for --min-remaining".into(),
        Some("below_threshold") => format!("{}, below {threshold}", with_ratio(status)),
        Some("error") => "error, see stderr".into(),
        Some(other) => other.to_owned(),
    }
}

/// A remaining ratio as a whole percentage, rounded down so headroom is never
/// overstated. The ratio is rounded to hundredths of a percent first, so
/// float noise such as 0.29 * 100 = 28.999… does not lose a point.
fn fmt_floor_percent(ratio: f64) -> String {
    let percent = ((ratio * 10_000.0).round() / 100.0).clamp(0.0, 100.0);
    if percent > 0.0 && percent < 1.0 {
        return "<1%".into();
    }
    format!("{}%", percent.floor() as u32)
}

/// A `--min-remaining` threshold as a percentage. Thresholds are multiples
/// of 0.0001, the precision they are compared at, so two decimal places of a
/// percent show the compared value exactly.
fn fmt_threshold(ratio: f64) -> String {
    let percent = format!("{:.2}", ratio * 100.0);
    format!("{}%", percent.trim_end_matches('0').trim_end_matches('.'))
}

/// The tracker ID, annotated with its assessment when it needs attention and
/// with its age when the report is a stale fallback.
fn tracker_header(tracker: &Value) -> String {
    let id = text(tracker, "id").unwrap_or("unknown");
    let notes: Vec<String> = [assessment_note(tracker), stale_note(tracker)]
        .into_iter()
        .flatten()
        .collect();
    if notes.is_empty() {
        format!("{id}:")
    } else {
        format!("{id} ({}):", notes.join("; "))
    }
}

fn assessment_note(tracker: &Value) -> Option<String> {
    let assessment = tracker.get("assessment")?;
    match text(assessment, "status")? {
        "low" => Some(match number(assessment, "remaining_ratio") {
            Some(ratio) => {
                let threshold = number(assessment, "low_threshold").unwrap_or(1.0);
                format!("low, {} left", fmt_share(ratio, threshold))
            }
            None => "low".into(),
        }),
        "exhausted" => Some(match text(assessment, "available_again_at") {
            Some(again) => {
                let mut note = format!("exhausted until {}", fmt_timestamp(again));
                if let Some(relative) = text(tracker, "observed_at")
                    .and_then(|observed_at| relative_timestamp(again, observed_at))
                {
                    note.push_str(&format!(", {relative}"));
                }
                note
            }
            None => "exhausted".into(),
        }),
        _ => None,
    }
}

fn stale_note(tracker: &Value) -> Option<String> {
    if tracker.get("stale").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    Some(match tracker.get("age_seconds").and_then(Value::as_i64) {
        Some(age) => format!("stale, observed {}", describe_age(age)),
        None => "stale".into(),
    })
}

/// When the report was observed and whether it was fetched for this response.
fn observation_line(tracker: &Value) -> Option<String> {
    let observed_at = text(tracker, "observed_at")?;
    let flag = |key| tracker.get(key).and_then(Value::as_bool) == Some(true);
    let source = if flag("stale") {
        "stale"
    } else if flag("cached") {
        "cached"
    } else {
        "fetched"
    };
    let mut line = format!("observed: {} ({source}", fmt_timestamp(observed_at));
    if let Some(age) = tracker.get("age_seconds").and_then(Value::as_i64) {
        line.push_str(&format!(", {}", describe_age(age)));
    }
    line.push(')');
    Some(line)
}

/// A low tracker's remaining ratio as a whole percentage, rounded down and
/// kept below `threshold` so a tracker below the low threshold never reads as
/// being at it, even when the reported ratio was rounded up to it.
fn fmt_share(ratio: f64, threshold: f64) -> String {
    let percent = (ratio * 100.0).clamp(0.0, 100.0);
    if percent > 0.0 && percent < 1.0 {
        return "<1%".into();
    }
    let below_threshold = ((threshold * 100.0).ceil() - 1.0).max(0.0);
    format!("{}%", percent.floor().min(below_threshold) as u32)
}

fn metric_lines(metric: &Value, observed_at: Option<&str>) -> Vec<String> {
    let unit = text(metric, "unit").unwrap_or("");
    if let Some(value) = number(metric, "value") {
        let label = text(metric, "label").unwrap_or("value");
        return vec![format!("{label}: {}", amount_with_unit(value, unit))];
    }
    let mut lines = Vec::new();
    let limit = number(metric, "limit");
    let remaining = number(metric, "remaining");
    let used = number(metric, "used").or_else(|| {
        limit
            .zip(remaining)
            .map(|(limit, remaining)| (limit - remaining).max(0.0))
    });
    if let Some(used) = used {
        let mut line = format!("used: {}", fmt_amount(used, unit));
        if let Some(limit) = limit {
            line.push_str(&format!(" of {}", fmt_amount(limit, unit)));
        }
        line.push_str(&unit_suffix(unit, limit.unwrap_or(used)));
        if let Some(percent) = percent_of(used, limit) {
            line.push_str(&format!(" ({percent:.1}%)"));
        }
        lines.push(line);
    } else if let Some(remaining) = remaining {
        lines.push(format!("remaining: {}", amount_with_unit(remaining, unit)));
    }
    if lines.is_empty()
        && let Some(limit) = limit
    {
        lines.push(format!(
            "limit: {}{}",
            fmt_amount(limit, unit),
            unit_suffix(unit, limit)
        ));
    }
    if lines.is_empty()
        && metric
            .get("attributes")
            .and_then(|attributes| attributes.get("unlimited"))
            .and_then(Value::as_bool)
            == Some(true)
    {
        lines.push("unlimited".into());
    }
    if let Some(resets_at) = text(metric, "resets_at") {
        let mut line = format!("resets_at: {}", fmt_timestamp(resets_at));
        if let Some(observed_at) = observed_at
            && let Some(relative) = relative_timestamp(resets_at, observed_at)
        {
            line.push_str(&format!(" ({relative})"));
        }
        lines.push(line);
    }
    lines
}

/// One line on a metric's projection: pace and expected run-out when the
/// projection is ok, and with `details` also when there is too little data.
fn projection_line(metric: &Value, observed_at: Option<&str>, details: bool) -> Option<String> {
    let projection = metric.get("projection")?;
    match text(projection, "status")? {
        "ok" => {}
        "insufficient_data" if details => {
            let count = projection
                .get("sample_count")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let noun = if count == 1 { "sample" } else { "samples" };
            return Some(format!("projection: insufficient data ({count} {noun})"));
        }
        _ => return None,
    }
    let runs_out = text(projection, "projected_exhaustion_at")
        .zip(observed_at)
        .and_then(|(at, observed_at)| {
            let at = chrono::DateTime::parse_from_rfc3339(at).ok()?;
            let observed = chrono::DateTime::parse_from_rfc3339(observed_at).ok()?;
            Some(approximate_in(at.signed_duration_since(observed)))
        });
    let idle = number(projection, "rate_per_hour") == Some(0.0);
    let used_up = match number(metric, "value") {
        Some(value) => value <= 0.0,
        None => number(metric, "remaining")
            .or_else(|| {
                number(metric, "limit")
                    .zip(number(metric, "used"))
                    .map(|(l, u)| l - u)
            })
            .is_some_and(|remaining| remaining <= 0.0),
    };
    let outcome = if used_up {
        Some("exhausted".into())
    } else if metric.get("value").is_some() {
        match runs_out {
            Some(when) => Some(format!("runs out {when} at current rate")),
            None if idle => Some("not decreasing".into()),
            None => None,
        }
    } else {
        match (
            projection
                .get("exhausts_before_reset")
                .and_then(Value::as_bool),
            runs_out,
        ) {
            (Some(true), Some(when)) => Some(format!("runs out {when}, before reset")),
            (Some(false), _) => Some("lasts until reset".into()),
            (_, Some(when)) => Some(format!("runs out {when} at current rate")),
            (_, None) if idle => Some("no recent usage".into()),
            _ => None,
        }
    };
    let pace = number(projection, "pace").map(|pace| format!("pace: {pace:.1}x"));
    match (pace, outcome) {
        (Some(pace), Some(outcome)) => Some(format!("{pace} \u{2014} {outcome}")),
        (pace, outcome) => pace.or(outcome),
    }
}

/// A rough time ahead in its largest unit, such as "in ~2 days".
fn approximate_in(duration: chrono::Duration) -> String {
    let seconds = duration.num_seconds();
    let rounded = |unit: i64| (seconds as f64 / unit as f64).round() as i64;
    if seconds < 60 {
        "now".into()
    } else if seconds >= 86_400 {
        format!("in ~{}", time_unit(rounded(86_400), "day"))
    } else if seconds >= 3_600 {
        format!("in ~{}", time_unit(rounded(3_600), "hour"))
    } else {
        format!("in ~{}", time_unit(rounded(60), "minute"))
    }
}

fn render_tracker_list(data: &Value) -> String {
    let mut out = String::new();
    let Some(trackers) = data.get("trackers").and_then(Value::as_array) else {
        return out;
    };
    if trackers.is_empty() {
        return "no trackers configured\n".into();
    }
    for tracker in trackers {
        let id = text(tracker, "id").unwrap_or("unknown");
        let provider = text(tracker, "provider").unwrap_or("unknown");
        let status = if tracker
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            "enabled"
        } else {
            "disabled"
        };
        push_line(&mut out, 0, &format!("{id} ({provider}) {status}"));
    }
    out
}

fn render_tracker_detail(data: &Value) -> String {
    let mut out = String::new();
    let Some(tracker) = data.get("tracker") else {
        return out;
    };
    for key in [
        "id",
        "provider",
        "name",
        "description",
        "enabled",
        "created_at",
        "updated_at",
    ] {
        match tracker.get(key) {
            Some(Value::String(value)) => push_line(&mut out, 0, &format!("{key}: {value}")),
            Some(Value::Bool(value)) => push_line(&mut out, 0, &format!("{key}: {value}")),
            _ => {}
        }
    }
    if let Some(settings) = tracker.get("settings").and_then(Value::as_object) {
        for (key, value) in settings {
            push_line(&mut out, 0, &format!("{key}: {}", scalar(value)));
        }
    }
    out
}

fn confirmation(verb: &str, data: &Value) -> String {
    match data.get("tracker").and_then(|tracker| text(tracker, "id")) {
        Some(id) => format!("{verb} {id}\n"),
        None => String::new(),
    }
}

fn render_remove(data: &Value) -> String {
    match data.get("removed") {
        Some(Value::Null) | None => "nothing removed\n".into(),
        Some(removed) => format!(
            "removed tracker {}\n",
            text(removed, "id").unwrap_or("unknown")
        ),
    }
}

fn render_provider_list(data: &Value) -> String {
    let mut out = String::new();
    let Some(providers) = data.get("providers").and_then(Value::as_array) else {
        return out;
    };
    for provider in providers {
        let id = text(provider, "id").unwrap_or("unknown");
        let name = text(provider, "name").unwrap_or("");
        let description = text(provider, "description").unwrap_or("");
        push_line(&mut out, 0, &format!("{id}: {name} - {description}"));
    }
    out
}

fn render_provider_detail(data: &Value) -> String {
    let mut out = String::new();
    let Some(provider) = data.get("provider") else {
        return out;
    };
    let id = text(provider, "id").unwrap_or("unknown");
    let name = text(provider, "name").unwrap_or("");
    push_line(&mut out, 0, &format!("{id}: {name}"));
    if let Some(description) = text(provider, "description") {
        push_line(&mut out, 0, description);
    }
    if let Some(fields) = provider
        .get("setup")
        .and_then(|setup| setup.get("fields"))
        .and_then(Value::as_array)
        .filter(|fields| !fields.is_empty())
    {
        push_line(&mut out, 0, "setup fields:");
        for field in fields {
            let label = text(field, "label").unwrap_or("field");
            let key = text(field, "key").unwrap_or("unknown");
            let kind = text(field, "kind").unwrap_or("string");
            let required = if field
                .get("required")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                ", required"
            } else {
                ""
            };
            push_line(&mut out, 4, &format!("{label} ({key}: {kind}{required})"));
        }
    }
    if let Some(metrics) = provider
        .get("metrics")
        .and_then(Value::as_array)
        .filter(|metrics| !metrics.is_empty())
    {
        push_line(&mut out, 0, "metrics:");
        for metric in metrics {
            let label = text(metric, "label").unwrap_or("metric");
            let kind = text(metric, "kind").unwrap_or("unknown");
            let unit = text(metric, "unit").unwrap_or("");
            push_line(&mut out, 4, &format!("{label} ({kind}, {unit})"));
        }
    }
    out
}

fn render_debug(data: &Value) -> String {
    let mut out = String::new();
    for key in ["app_dir", "cache_dir", "history_file"] {
        if let Some(value) = text(data, key) {
            push_line(&mut out, 0, &format!("{key}: {value}"));
        }
    }
    out
}

fn push_diagnostic(out: &mut String, level: &str, error: &TrackerError) {
    let mut line = format!("{level}: [{}] {}", error.code, error.message);
    let mut context = Vec::new();
    if let Some(tracker) = &error.tracker_id {
        context.push(format!("tracker: {tracker}"));
    }
    if let Some(provider) = &error.provider {
        context.push(format!("provider: {provider}"));
    }
    if !context.is_empty() {
        line.push_str(&format!(" ({})", context.join(", ")));
    }
    out.push_str(&line);
    out.push('\n');
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

fn number(value: &Value, key: &str) -> Option<f64> {
    value.get(key)?.as_f64()
}

fn scalar(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        other => other.to_string(),
    }
}

fn push_line(out: &mut String, indent: usize, line: &str) {
    out.push_str(&" ".repeat(indent));
    out.push_str(line);
    out.push('\n');
}

fn percent_of(amount: f64, limit: Option<f64>) -> Option<f64> {
    limit.filter(|limit| *limit > 0.0).map(|limit| {
        let percent = amount / limit * 100.0;
        ((percent.clamp(0.0, 100.0) * 10.0).round()) / 10.0
    })
}

fn amount_with_unit(value: f64, unit: &str) -> String {
    format!("{}{}", fmt_amount(value, unit), unit_suffix(unit, value))
}

fn fmt_amount(value: f64, unit: &str) -> String {
    if unit == "usd" {
        format!("${value:.2}")
    } else {
        fmt_number(value)
    }
}

fn fmt_number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        group_thousands(value as i64)
    } else {
        format!("{value:.2}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    }
}

fn group_thousands(value: i64) -> String {
    let sign = if value < 0 { "-" } else { "" };
    let digits = value.unsigned_abs().to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    format!("{sign}{grouped}")
}

fn unit_suffix(unit: &str, basis: f64) -> String {
    match unit {
        "" | "usd" => String::new(),
        "cny" => " CNY".into(),
        "percent" => " percent".into(),
        unit if basis == 1.0 || unit.ends_with('s') => format!(" {unit}"),
        unit => format!(" {unit}s"),
    }
}

fn fmt_timestamp(raw: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(raw)
        .map(|timestamp| timestamp.format("%Y-%m-%d %H:%M:%SZ").to_string())
        .unwrap_or_else(|_| raw.to_owned())
}

fn relative_timestamp(resets_at: &str, observed_at: &str) -> Option<String> {
    let resets = chrono::DateTime::parse_from_rfc3339(resets_at).ok()?;
    let observed = chrono::DateTime::parse_from_rfc3339(observed_at).ok()?;
    Some(describe_duration(resets.signed_duration_since(observed)))
}

fn describe_duration(duration: chrono::Duration) -> String {
    if duration < chrono::Duration::zero() {
        return "in the past".into();
    }
    match largest_units(duration.num_seconds()) {
        Some(units) => format!("in {units}"),
        None => "in under a minute".into(),
    }
}

/// An age in whole seconds, such as "3 hours, 5 minutes ago".
fn describe_age(seconds: i64) -> String {
    match largest_units(seconds) {
        Some(units) => format!("{units} ago"),
        None => "under a minute ago".into(),
    }
}

/// The two largest units of a duration of at least a minute, such as
/// "14 hours, 32 minutes".
fn largest_units(seconds: i64) -> Option<String> {
    if seconds < 60 {
        return None;
    }
    let (days, hours, minutes) = (seconds / 86_400, seconds / 3_600 % 24, seconds / 60 % 60);
    let mut parts = Vec::new();
    if days > 0 {
        parts.push(time_unit(days, "day"));
    }
    if hours > 0 {
        parts.push(time_unit(hours, "hour"));
    }
    if parts.len() < 2 && minutes > 0 {
        parts.push(time_unit(minutes, "minute"));
    }
    parts.truncate(2);
    Some(parts.join(", "))
}

fn time_unit(value: i64, label: &str) -> String {
    let suffix = if value == 1 { "" } else { "s" };
    format!("{value} {label}{suffix}")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn envelope(command: &str, data: Value) -> Envelope {
        Envelope {
            schema_version: 2,
            command: command.into(),
            ok: true,
            partial: false,
            data,
            warnings: Vec::new(),
            errors: Vec::new(),
        }
    }

    #[test]
    fn usage_renders_request_quota_on_indented_lines() {
        let data = json!({"trackers": [{
            "id": "copilot-rct",
            "provider": "github-copilot",
            "metrics": [{
                "id": "premium-interactions",
                "label": "Premium interactions",
                "kind": "quota",
                "unit": "request",
                "remaining": 4353.0,
                "limit": 10000.0,
                "resets_at": "2026-10-01T00:00:00Z",
                "attributes": {"percent_remaining": 43.5}
            }]
        }]});
        let rendered = render(&envelope("usage", data));
        assert_eq!(
            rendered.stdout,
            "copilot-rct:\n    used: 5,647 of 10,000 requests (56.5%)\n    resets_at: 2026-10-01 00:00:00Z"
        );
        assert!(rendered.stderr.is_empty());
    }

    #[test]
    fn usage_renders_percentage_quota_with_invariant_unit() {
        let data = json!({"trackers": [{
            "id": "codex-personal",
            "provider": "codex",
            "metrics": [{
                "id": "primary",
                "label": "5-hour limit",
                "kind": "quota",
                "unit": "percent",
                "used": 3.0,
                "remaining": 97.0,
                "limit": 100.0
            }]
        }]});
        let rendered = render(&envelope("usage", data));
        assert_eq!(
            rendered.stdout,
            "codex-personal:\n    used: 3 of 100 percent (3.0%)"
        );
    }

    #[test]
    fn usage_renders_usd_budget_with_used_share() {
        let data = json!({"trackers": [{
            "id": "litellm-work",
            "provider": "litellm",
            "metrics": [{
                "id": "budget",
                "label": "User budget",
                "kind": "quota",
                "unit": "usd",
                "used": 7.604783539999995,
                "remaining": 32.39521646000001,
                "limit": 40.0,
                "resets_at": "2026-10-01T00:00:00Z",
                "attributes": {"scope": "user"}
            }]
        }]});
        let rendered = render(&envelope("usage", data));
        assert_eq!(
            rendered.stdout,
            "litellm-work:\n    used: $7.60 of $40.00 (19.0%)\n    resets_at: 2026-10-01 00:00:00Z"
        );
    }

    #[test]
    fn usage_clamps_over_budget_usd_percentages() {
        let data = json!({"trackers": [{
            "id": "litellm-exxeta",
            "provider": "litellm",
            "metrics": [{
                "id": "budget",
                "label": "Key budget",
                "kind": "quota",
                "unit": "usd",
                "used": 9.71647,
                "remaining": 0.0,
                "limit": 0.01
            }]
        }]});
        let rendered = render(&envelope("usage", data));
        assert_eq!(
            rendered.stdout,
            "litellm-exxeta:\n    used: $9.72 of $0.01 (100.0%)"
        );
    }

    #[test]
    fn usage_groups_quota_metrics_under_their_label() {
        let data = json!({"trackers": [{
            "id": "litellm-work",
            "provider": "litellm",
            "metrics": [
                {
                    "id": "budget",
                    "label": "User budget",
                    "kind": "quota",
                    "unit": "usd",
                    "remaining": 32.4,
                    "limit": 40.0
                },
                {
                    "id": "total-tokens",
                    "label": "Total tokens",
                    "kind": "counter",
                    "unit": "token",
                    "value": 152334.0
                }
            ]
        }]});
        let rendered = render(&envelope("usage", data));
        assert_eq!(
            rendered.stdout,
            "litellm-work:\n    User budget:\n        used: $7.60 of $40.00 (19.0%)\n    Total tokens: 152,334 tokens"
        );
    }

    #[test]
    fn usage_shows_time_until_reset_relative_to_observation() {
        let data = json!({"trackers": [{
            "id": "copilot-rct",
            "provider": "github-copilot",
            "observed_at": "2026-09-15T09:19:44Z",
            "metrics": [{
                "id": "premium-interactions",
                "label": "Premium interactions",
                "kind": "quota",
                "unit": "request",
                "remaining": 4353.0,
                "limit": 10000.0,
                "resets_at": "2026-10-01T00:00:00Z",
                "attributes": {"percent_remaining": 43.5}
            }]
        }]});
        let rendered = render(&envelope("usage", data));
        assert_eq!(
            rendered.stdout,
            "copilot-rct:\n    used: 5,647 of 10,000 requests (56.5%)\n    resets_at: 2026-10-01 00:00:00Z (in 15 days, 14 hours)"
        );
    }

    #[test]
    fn usage_headers_flag_low_and_exhausted_trackers() {
        let data = json!({"trackers": [
            {
                "id": "claude-personal",
                "observed_at": "2026-09-28T00:00:00Z",
                "assessment": {"status": "available", "limiting_metric": "five-hour",
                    "remaining_ratio": 0.75, "available_again_at": null, "low_threshold": 0.2},
                "metrics": []
            },
            {
                "id": "claude-work",
                "observed_at": "2026-09-28T00:00:00Z",
                "assessment": {"status": "low", "limiting_metric": "seven-day",
                    "remaining_ratio": 0.1299, "available_again_at": null, "low_threshold": 0.2},
                "metrics": []
            },
            {
                "id": "copilot-work",
                "observed_at": "2026-09-28T00:00:00Z",
                "assessment": {"status": "exhausted", "limiting_metric": "premium-interactions",
                    "remaining_ratio": 0.0, "available_again_at": "2026-10-01T00:00:00Z",
                    "low_threshold": 0.2},
                "metrics": []
            },
            {
                "id": "litellm-work",
                "assessment": {"status": "exhausted", "limiting_metric": "budget",
                    "remaining_ratio": 0.0, "available_again_at": null, "low_threshold": 0.2},
                "metrics": []
            },
            {
                "id": "litellm-spend",
                "assessment": {"status": "unknown", "limiting_metric": null,
                    "remaining_ratio": null, "available_again_at": null, "low_threshold": 0.2},
                "metrics": []
            }
        ]});
        assert_eq!(
            render(&envelope("usage", data)).stdout,
            "claude-personal:\nclaude-work (low, 12% left):\n\
             copilot-work (exhausted until 2026-10-01 00:00:00Z, in 3 days):\n\
             litellm-work (exhausted):\nlitellm-spend:"
        );
    }

    #[test]
    fn usage_flags_stale_reports_and_details_show_where_reports_came_from() {
        let data = json!({"trackers": [
            {
                "id": "claude-work",
                "observed_at": "2026-09-28T00:00:00Z",
                "cached": true, "stale": false, "age_seconds": 125,
                "assessment": {"status": "available", "limiting_metric": "five-hour",
                    "remaining_ratio": 0.75, "available_again_at": null, "low_threshold": 0.2},
                "metrics": []
            },
            {
                "id": "copilot-work",
                "observed_at": "2026-09-27T21:00:00Z",
                "cached": true, "stale": true, "age_seconds": 10_860,
                "assessment": {"status": "low", "limiting_metric": "premium-interactions",
                    "remaining_ratio": 0.1, "available_again_at": null, "low_threshold": 0.2},
                "metrics": []
            },
            {
                "id": "litellm-work",
                "observed_at": "2026-09-28T00:00:00Z",
                "cached": false, "stale": false, "age_seconds": 0,
                "metrics": []
            }
        ]});
        let envelope = envelope("usage", data);
        assert_eq!(
            render(&envelope).stdout,
            "claude-work:\n\
             copilot-work (low, 10% left; stale, observed 3 hours, 1 minute ago):\n\
             litellm-work:"
        );
        assert_eq!(
            render_with(&envelope, Options { details: true }).stdout,
            "claude-work:\n    observed: 2026-09-28 00:00:00Z (cached, 2 minutes ago)\n\
             copilot-work (low, 10% left; stale, observed 3 hours, 1 minute ago):\n    \
             observed: 2026-09-27 21:00:00Z (stale, 3 hours, 1 minute ago)\n\
             litellm-work:\n    observed: 2026-09-28 00:00:00Z (fetched, under a minute ago)"
        );
    }

    #[test]
    fn usage_renders_unlimited_quotas() {
        let data = json!({"trackers": [{
            "id": "copilot-work",
            "metrics": [{
                "id": "premium-interactions",
                "label": "Premium interactions",
                "kind": "quota",
                "unit": "request",
                "resets_at": "2026-10-01T00:00:00Z",
                "attributes": {"unlimited": true}
            }]
        }]});
        assert_eq!(
            render(&envelope("usage", data)).stdout,
            "copilot-work:\n    unlimited\n    resets_at: 2026-10-01 00:00:00Z"
        );
    }

    #[test]
    fn shares_round_down() {
        assert_eq!(fmt_share(0.199, 0.2), "19%");
        assert_eq!(fmt_share(0.2, 0.2), "19%");
        assert_eq!(fmt_share(0.12, 0.2), "12%");
        assert_eq!(fmt_share(0.004, 0.2), "<1%");
        assert_eq!(fmt_share(0.0, 0.2), "0%");
    }

    #[test]
    fn durations_use_the_two_largest_units() {
        assert_eq!(
            describe_duration(chrono::Duration::seconds(45)),
            "in under a minute"
        );
        assert_eq!(
            describe_duration(chrono::Duration::minutes(45)),
            "in 45 minutes"
        );
        assert_eq!(
            describe_duration(chrono::Duration::hours(14) + chrono::Duration::minutes(32)),
            "in 14 hours, 32 minutes"
        );
        assert_eq!(describe_duration(chrono::Duration::days(1)), "in 1 day");
        assert_eq!(describe_duration(chrono::Duration::days(-2)), "in the past");
    }

    #[test]
    fn usage_explains_when_no_trackers_exist() {
        let rendered = render(&envelope("usage", json!({"trackers": []})));
        assert_eq!(rendered.stdout, "no trackers configured");
    }

    #[test]
    fn usage_reports_errors_on_stderr() {
        let mut envelope = envelope("usage", json!({"trackers": []}));
        envelope.ok = false;
        envelope.errors.push(
            TrackerError::new("authentication_failed", "token rejected")
                .tracker("work")
                .provider("fake"),
        );
        let rendered = render(&envelope);
        assert!(rendered.stdout.is_empty());
        assert_eq!(
            rendered.stderr,
            "error: [authentication_failed] token rejected (tracker: work, provider: fake)"
        );
    }

    #[test]
    fn list_renders_tracker_status_lines() {
        let data = json!({"trackers": [
            {"id": "work", "provider": "fake", "enabled": true},
            {"id": "old", "provider": "fake", "enabled": false}
        ]});
        let rendered = render(&envelope("list", data));
        assert_eq!(rendered.stdout, "work (fake) enabled\nold (fake) disabled");
    }

    #[test]
    fn list_explains_when_no_trackers_exist() {
        let rendered = render(&envelope("list", json!({"trackers": []})));
        assert_eq!(rendered.stdout, "no trackers configured");
    }

    #[test]
    fn mutations_confirm_the_tracker_id() {
        let data = json!({"tracker": {"id": "work"}});
        assert_eq!(
            render(&envelope("add", data.clone())).stdout,
            "added tracker work"
        );
        assert_eq!(
            render(&envelope("disable", data)).stdout,
            "disabled tracker work"
        );
    }

    #[test]
    fn remove_reports_the_outcome() {
        assert_eq!(
            render(&envelope("remove", json!({"removed": {"id": "work"}}))).stdout,
            "removed tracker work"
        );
        assert_eq!(
            render(&envelope("remove", json!({"removed": null}))).stdout,
            "nothing removed"
        );
    }

    #[test]
    fn numbers_are_grouped_and_trimmed() {
        assert_eq!(fmt_number(152334.0), "152,334");
        assert_eq!(fmt_number(32.4), "32.4");
        assert_eq!(fmt_number(0.5), "0.5");
    }

    #[test]
    fn check_lines_explain_each_verdict() {
        let data = json!({
            "passed": false,
            "mode": "all",
            "min_remaining": 0.3,
            "trackers": [
                {"id": "claude-work", "passed": true, "reason": null,
                 "observed_at": "2026-09-15T09:00:00Z",
                 "assessment": {"status": "available", "remaining_ratio": 0.64}},
                {"id": "codex-work", "passed": false, "reason": "below_threshold",
                 "observed_at": "2026-09-15T09:00:00Z",
                 "assessment": {"status": "available", "remaining_ratio": 0.29}},
                {"id": "copilot-work", "passed": false, "reason": "exhausted",
                 "observed_at": "2026-09-15T09:00:00Z",
                 "assessment": {"status": "exhausted", "remaining_ratio": 0.0,
                                "available_again_at": "2026-09-15T11:30:00Z"}},
                {"id": "litellm-work", "passed": false, "reason": "error",
                 "observed_at": null, "assessment": null}
            ]
        });
        assert_eq!(
            render(&envelope("check", data)).stdout,
            "pass  claude-work (available, 64% left)\n\
             fail  codex-work (available, 29% left, below 30%)\n\
             fail  copilot-work (exhausted until 2026-09-15 11:30:00Z, in 2 hours, 30 minutes)\n\
             fail  litellm-work (error, see stderr)\n\
             check failed: 1 of 4 trackers pass, all required"
        );
    }

    #[test]
    fn check_percentages_round_down_without_float_noise() {
        assert_eq!(fmt_floor_percent(0.29), "29%");
        assert_eq!(fmt_floor_percent(0.57), "57%");
        assert_eq!(fmt_floor_percent(0.6499), "64%");
        assert_eq!(fmt_floor_percent(0.004), "<1%");
        assert_eq!(fmt_threshold(0.125), "12.5%");
        assert_eq!(fmt_threshold(0.2), "20%");
        assert_eq!(fmt_threshold(0.2001), "20.01%");
    }

    fn projection(status: &str, extra: Value) -> Value {
        let mut projection = json!({
            "status": status,
            "sample_count": 1,
            "sampled_from": "2026-12-13T12:00:00Z",
            "rate_per_hour": null,
            "projected_exhaustion_at": null,
            "exhausts_before_reset": null,
            "window_started_at": null,
            "pace": null
        });
        for (key, value) in extra.as_object().unwrap() {
            projection[key] = value.clone();
        }
        projection
    }

    fn projected_usage(details: bool) -> Rendered {
        let window = |id: &str, label: &str, used: f64, projection: Value| {
            json!({
                "id": id,
                "label": label,
                "kind": "quota",
                "tier": "primary",
                "unit": "percent",
                "used": used,
                "remaining": 100.0 - used,
                "limit": 100.0,
                "resets_at": "2026-12-16T12:00:00Z",
                "projection": projection
            })
        };
        let data = json!({"trackers": [
            {
                "id": "claude-work",
                "observed_at": "2026-12-13T12:00:00Z",
                "metrics": [
                    window("five-hour", "Five-hour window", 70.0, projection("ok", json!({
                        "sample_count": 4,
                        "rate_per_hour": 15.0,
                        "projected_exhaustion_at": "2026-12-15T12:00:00Z",
                        "exhausts_before_reset": true,
                        "pace": 1.4
                    }))),
                    window("seven-day", "Weekly window", 20.0, projection("ok", json!({
                        "sample_count": 4,
                        "rate_per_hour": 0.1,
                        "projected_exhaustion_at": "2026-12-20T00:00:00Z",
                        "exhausts_before_reset": false,
                        "pace": 0.62
                    }))),
                ]
            },
            {
                "id": "claude-personal",
                "observed_at": "2026-12-13T12:00:00Z",
                "metrics": [
                    window("five-hour", "Five-hour window", 10.0, projection("insufficient_data", json!({"pace": 0.5}))),
                ]
            },
            {
                "id": "deepseek",
                "observed_at": "2026-12-13T12:00:00Z",
                "metrics": [{
                    "id": "balance-usd",
                    "label": "Balance",
                    "kind": "balance",
                    "tier": "primary",
                    "unit": "usd",
                    "value": 12.5,
                    "projection": projection("ok", json!({
                        "sample_count": 2,
                        "rate_per_hour": 0.05,
                        "projected_exhaustion_at": "2026-12-22T09:00:00Z"
                    }))
                }]
            }
        ]});
        render_with(&envelope("usage", data), Options { details })
    }

    #[test]
    fn usage_shows_pace_and_run_out_for_ok_projections() {
        assert_eq!(
            projected_usage(false).stdout,
            "claude-work:\n    Five-hour window:\n        used: 70 of 100 percent (70.0%)\n        resets_at: 2026-12-16 12:00:00Z (in 3 days)\n        pace: 1.4x \u{2014} runs out in ~2 days, before reset\n    Weekly window:\n        used: 20 of 100 percent (20.0%)\n        resets_at: 2026-12-16 12:00:00Z (in 3 days)\n        pace: 0.6x \u{2014} lasts until reset\nclaude-personal:\n    used: 10 of 100 percent (10.0%)\n    resets_at: 2026-12-16 12:00:00Z (in 3 days)\ndeepseek:\n    Balance: $12.50\n        runs out in ~9 days at current rate"
        );
    }

    #[test]
    fn usage_details_show_projections_without_enough_data() {
        let stdout = projected_usage(true).stdout;
        assert!(
            stdout.contains("    resets_at: 2026-12-16 12:00:00Z (in 3 days)\n    projection: insufficient data (1 sample)\n"),
            "{stdout}"
        );
        assert!(stdout.contains("pace: 1.4x \u{2014} runs out in ~2 days, before reset"));
    }

    #[test]
    fn projection_lines_cover_idle_and_unknown_resets() {
        let quota =
            |projection: Value| json!({"kind": "quota", "used": 1.0, "projection": projection});
        let at = Some("2026-12-13T12:00:00Z");
        let idle = quota(projection("ok", json!({"rate_per_hour": 0.0})));
        assert_eq!(
            projection_line(&idle, at, false).as_deref(),
            Some("no recent usage")
        );
        let no_reset = quota(projection(
            "ok",
            json!({
                "rate_per_hour": 2.0,
                "projected_exhaustion_at": "2026-12-13T12:40:00Z"
            }),
        ));
        assert_eq!(
            projection_line(&no_reset, at, false).as_deref(),
            Some("runs out in ~40 minutes at current rate")
        );
        let exhausted = json!({"kind": "quota", "used": 100.0, "remaining": 0.0, "limit": 100.0,
        "projection": projection("ok", json!({
            "rate_per_hour": 2.0,
            "projected_exhaustion_at": "2026-12-13T12:00:00Z",
            "exhausts_before_reset": true,
            "pace": 1.3
        }))});
        assert_eq!(
            projection_line(&exhausted, at, false).as_deref(),
            Some("pace: 1.3x \u{2014} exhausted")
        );
        let empty_balance = json!({"kind": "balance", "value": 0.0,
        "projection": projection("ok", json!({
            "rate_per_hour": 1.0,
            "projected_exhaustion_at": "2026-12-13T12:00:00Z"
        }))});
        assert_eq!(
            projection_line(&empty_balance, at, false).as_deref(),
            Some("exhausted")
        );
        let flat_balance = json!({"kind": "balance", "value": 3.0,
            "projection": projection("ok", json!({"rate_per_hour": 0.0}))});
        assert_eq!(
            projection_line(&flat_balance, at, false).as_deref(),
            Some("not decreasing")
        );
        let none = json!({"kind": "quota", "used": 1.0});
        assert_eq!(projection_line(&none, at, true), None);
        let few = quota(projection("insufficient_data", json!({"sample_count": 0})));
        assert_eq!(projection_line(&few, at, false), None);
        assert_eq!(
            projection_line(&few, at, true).as_deref(),
            Some("projection: insufficient data (0 samples)")
        );
    }
}

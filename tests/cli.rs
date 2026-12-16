use std::process::Command;

#[cfg(windows)]
use directories::ProjectDirs;
use serde_json::Value;

/// A yaait command. Its home is a directory under the target dir, never the
/// real user's, so no test reads, writes, or moves real tracker data.
fn yaait() -> Command {
    let home = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("cli-home");
    let mut command = Command::new(env!("CARGO_BIN_EXE_yaait"));
    command
        .env("HOME", home)
        .env_remove("XDG_DATA_HOME")
        .env_remove("XDG_CACHE_HOME");
    command
}

/// Paths the binary resolves for its data and cache when run by `yaait_in`.
#[cfg(unix)]
fn isolated_paths(home: &std::path::Path) -> yaait::AppPaths {
    // Data follows XDG on every Unix; macOS keeps its cache in Library.
    let (data, cache) = if cfg!(target_os = "macos") {
        (".local/share", "Library/Caches")
    } else {
        (".local/share", ".cache")
    };
    yaait::AppPaths {
        data_root: home.join(data).join("yaait"),
        cache_root: home.join(cache).join("yaait"),
    }
}

/// A yaait command whose data and cache live under the given home directory.
#[cfg(unix)]
fn yaait_in(home: &std::path::Path) -> Command {
    let mut command = yaait();
    command
        .env("HOME", home)
        .env_remove("XDG_DATA_HOME")
        .env_remove("XDG_CACHE_HOME");
    command
}

#[test]
fn provider_discovery_uses_the_versioned_json_envelope() {
    let output = yaait()
        .args(["--format", "json", "providers", "list"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["schema_version"], 2);
    assert_eq!(response["command"], "providers.list");
    assert_eq!(response["ok"], true);
    let ids: Vec<_> = response["data"]["providers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|provider| provider["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        vec![
            "claude-code",
            "codex",
            "deepseek",
            "github-copilot",
            "kimi",
            "litellm",
            "openrouter"
        ]
    );
}

#[test]
fn kimi_setup_is_discoverable_in_human_and_json_output() {
    let output = yaait()
        .args(["--format", "json", "providers", "describe", "kimi"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["schema_version"], 2);
    let provider = &response["data"]["provider"];
    assert_eq!(provider["id"], "kimi");
    let fields = provider["setup"]["fields"].as_array().unwrap();
    assert_eq!(fields[0]["key"], "token");
    assert_eq!(fields[0]["kind"], "secret");
    assert_eq!(fields[0]["required"], true);
    assert_eq!(fields[1]["key"], "region");
    assert_eq!(
        fields[1]["allowed_values"],
        serde_json::json!(["international", "china"])
    );
    assert_eq!(provider["metrics"].as_array().unwrap().len(), 6);
    let output = yaait()
        .args(["providers", "describe", "kimi"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Kimi"));
    assert!(stdout.contains("token"));
    assert!(stdout.contains("region"));
    assert!(stdout.contains("Kimi Code"));
}

#[test]
fn invalid_cli_arguments_are_json_and_fail() {
    let output = yaait()
        .args(["--format", "json", "not-a-command"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stderr.is_empty());
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["command"], "cli");
    assert_eq!(response["ok"], false);
    assert_eq!(response["errors"][0]["code"], "invalid_input");
}

#[test]
fn add_without_tracker_id_names_the_missing_argument_for_every_provider() {
    for provider in [
        "claude-code",
        "codex",
        "deepseek",
        "github-copilot",
        "kimi",
        "litellm",
        "openrouter",
    ] {
        let output = yaait()
            .args(["--format", "json", "add", "--provider", provider])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{provider}");
        assert!(output.stderr.is_empty(), "{provider}");
        let response: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(response["command"], "cli", "{provider}");
        assert_eq!(response["errors"][0]["code"], "invalid_input", "{provider}");
        assert!(
            response["errors"][0]["message"]
                .as_str()
                .unwrap()
                .contains("<TRACKER_ID>")
        );
    }
}

#[test]
fn human_add_error_identifies_the_missing_tracker_id() {
    let output = yaait()
        .args(["add", "--provider", "deepseek"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("<TRACKER_ID>"), "{stderr}");
}

#[test]
fn missing_add_provider_reports_the_required_argument() {
    let output = yaait().args(["add"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("--provider <PROVIDER>"), "{stderr}");
}

#[test]
fn help_remains_plain_text() {
    let output = yaait().arg("--help").output().unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8(output.stdout).unwrap().contains("Usage:"));
}

#[test]
fn no_command_shows_the_onboarding_help_on_stdout() {
    let implicit = yaait().output().unwrap();
    let explicit = yaait().arg("--help").output().unwrap();
    assert!(implicit.status.success());
    assert!(implicit.stderr.is_empty());
    assert_eq!(implicit.stdout, explicit.stdout);
    let help = String::from_utf8(implicit.stdout).unwrap();
    assert!(help.contains("yaait providers list"));
    assert!(help.contains("yaait providers describe github-copilot"));
    assert!(help.contains("yaait add --provider github-copilot copilot-personal"));
    assert!(help.contains("yaait --format json usage --details"));
}

#[test]
fn onboarding_subcommands_explain_provider_discovery_and_setup_input() {
    for (args, expected) in [
        (vec!["providers", "--help"], "required setup fields"),
        (vec!["add", "--help"], "yaait providers list"),
        (vec!["setup", "--help"], "JSON object from stdin"),
    ] {
        let output = yaait().args(args).output().unwrap();
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        assert!(String::from_utf8(output.stdout).unwrap().contains(expected));
    }
}

#[test]
fn human_format_renders_provider_list_as_text() {
    let output = yaait()
        .args(["--format", "human", "providers", "list"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("github-copilot:"));
    assert!(stdout.contains("litellm:"));
    assert!(serde_json::from_str::<Value>(&stdout).is_err());
}

#[test]
fn human_output_is_the_default() {
    let output = yaait().args(["providers", "list"]).output().unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("github-copilot:"));
    assert!(serde_json::from_str::<Value>(&stdout).is_err());
}

#[test]
fn human_shortcut_renders_provider_list_as_text() {
    let output = yaait()
        .args(["--human", "providers", "list"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("github-copilot:"));
    assert!(stdout.contains("litellm:"));
    assert!(serde_json::from_str::<Value>(&stdout).is_err());
}

#[test]
fn human_format_renders_debug_as_text() {
    let output = yaait()
        .args(["debug", "--format", "human"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("app_dir:"));
    assert!(stdout.contains("cache_dir:"));
}

#[test]
fn human_shortcut_reports_invalid_arguments_on_stderr() {
    let output = yaait().args(["--human", "not-a-command"]).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("error: [invalid_input]"));
}

#[test]
fn human_format_reports_invalid_arguments_on_stderr() {
    let output = yaait()
        .args(["--format", "human", "not-a-command"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("error: [invalid_input]"));
}

#[test]
fn usage_primary_view_is_available() {
    let home = tempfile::tempdir().unwrap();
    let output = yaait()
        .env("HOME", home.path())
        .args(["usage", "--primary"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "no trackers configured\n"
    );
}

#[test]
fn usage_defaults_to_the_primary_human_view() {
    let home = tempfile::tempdir().unwrap();
    let output = yaait()
        .env("HOME", home.path())
        .arg("usage")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "no trackers configured\n"
    );
}

#[test]
fn usage_details_view_is_available() {
    let home = tempfile::tempdir().unwrap();
    let output = yaait()
        .env("HOME", home.path())
        .args(["usage", "--details"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "no trackers configured\n"
    );
}

#[test]
fn usage_metric_views_are_mutually_exclusive() {
    let output = yaait()
        .args(["usage", "--primary", "--details"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("cannot be used with"));
}

#[cfg(unix)]
#[test]
fn debug_shows_the_effective_application_directories() {
    let home = tempfile::tempdir().unwrap();
    let output = yaait_in(home.path())
        .args(["--format", "json", "debug"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());

    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    let expected = isolated_paths(home.path());
    assert_eq!(response["command"], "debug");
    assert_eq!(response["ok"], true);
    assert_eq!(response["warnings"], serde_json::json!([]));
    assert_eq!(
        response["data"]["app_dir"],
        expected.data_root.to_string_lossy().as_ref()
    );
    assert_eq!(
        response["data"]["cache_dir"],
        expected.cache_root.to_string_lossy().as_ref()
    );
    assert_eq!(
        response["data"]["history_file"],
        expected
            .data_root
            .join("history.sqlite3")
            .to_string_lossy()
            .as_ref()
    );
}

/// Windows keeps its platform directories; nothing is moved there.
#[cfg(windows)]
#[test]
fn debug_shows_the_effective_application_directories() {
    let output = yaait()
        .args(["--format", "json", "debug"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    let expected = ProjectDirs::from("", "", "yaait").unwrap();
    assert_eq!(
        response["data"]["app_dir"],
        expected.data_dir().to_string_lossy().as_ref()
    );
    assert_eq!(
        response["data"]["cache_dir"],
        expected.cache_dir().to_string_lossy().as_ref()
    );
}

#[test]
fn update_rejects_invalid_versions_with_a_json_failure() {
    let output = yaait()
        .args(["--format", "json", "update", "--version", "bad"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stderr.is_empty());
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["schema_version"], 2);
    assert_eq!(response["command"], "update");
    assert_eq!(response["errors"][0]["code"], "invalid_input");
}

#[test]
fn unmanaged_update_reports_original_installation_instructions() {
    let temp = tempfile::tempdir().unwrap();
    for json in [false, true] {
        let mut command = yaait();
        if json {
            command.args(["--format", "json"]);
        }
        let output = command
            .arg("update")
            .env("AXOUPDATER_CONFIG_PATH", temp.path())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        if json {
            assert!(output.stderr.is_empty());
            let response: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(response["errors"][0]["code"], "update_unsupported");
            assert_eq!(
                response["errors"][0]["details"]["installation_method"],
                "unmanaged"
            );
        } else {
            assert!(output.stdout.is_empty());
            assert!(
                String::from_utf8_lossy(&output.stderr).contains("original installation method")
            );
        }
    }
}

#[test]
fn deepseek_setup_is_discoverable() {
    let output = yaait()
        .args(["--format", "json", "providers", "describe", "deepseek"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(response.to_string().contains("token"));
    assert!(response.to_string().contains("secret"));
    let output = yaait().args(["providers", "list"]).output().unwrap();
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("deepseek:")
    );
}

#[test]
fn openrouter_setup_is_discoverable() {
    let output = yaait()
        .args(["--format", "json", "providers", "describe", "openrouter"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(response.to_string().contains("token"));
    assert!(response.to_string().contains("secret"));
    let output = yaait().args(["providers", "list"]).output().unwrap();
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("openrouter:")
    );
}

#[cfg(unix)]
#[test]
fn litellm_budget_exceeded_is_successful_in_human_and_json_usage() {
    use chrono::Utc;
    use httpmock::{Method::GET, MockServer};
    use yaait::{FileRegistry, Secret, TrackerManifest};

    let server = MockServer::start();
    for (token, spend, limit) in [("sk-exhausted", 41.5, 40.0), ("sk-active", 2.0, 10.0)] {
        server.mock(|when, then| {
            when.method(GET).path("/key/info")
                .header("authorization", format!("Bearer {token}"));
            if token == "sk-exhausted" {
                then.status(422).json_body(serde_json::json!({"error": {
                    "type": "budget_exceeded",
                    "message": format!("Budget has been exceeded! TeamMember={token} Current cost: {spend}, Max budget: {limit}")
                }}));
            } else {
                then.status(200).json_body(serde_json::json!({"info": {
                    "spend": spend, "max_budget": limit
                }}));
            }
        });
    }
    server.mock(|when, then| {
        when.method(GET)
            .path("/user/daily/activity/aggregated")
            .header("authorization", "Bearer sk-active");
        then.status(200)
            .json_body(serde_json::json!({"metadata": {"total_spend": 2.0}}));
    });

    let home = tempfile::tempdir().unwrap();
    let registry = FileRegistry::new(isolated_paths(home.path()));
    for (id, token) in [
        ("litellm-exhausted", "sk-exhausted"),
        ("litellm-active", "sk-active"),
    ] {
        let tracker = TrackerManifest {
            schema_version: 1,
            id: id.parse().unwrap(),
            provider: "litellm".parse().unwrap(),
            name: id.into(),
            description: None,
            enabled: true,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            settings: serde_json::json!({"base_url": server.base_url(), "window": "30d"})
                .as_object()
                .unwrap()
                .clone(),
            extensions: Default::default(),
        };
        registry
            .add(&tracker, &[("token".into(), Secret::new(token))].into())
            .unwrap();
    }
    for json in [false, true] {
        for details in [false, true] {
            let mut command = yaait_in(home.path());
            if json {
                command.args(["--format", "json"]);
            }
            command.args(["usage", "--refresh"]);
            if details {
                command.arg("--details");
            }
            let output = command.output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(output.stderr.is_empty());
            let stdout = String::from_utf8(output.stdout).unwrap();
            assert!(!stdout.contains("sk-exhausted"));
            assert!(!stdout.contains("sk-active"));
            if json {
                let response: Value = serde_json::from_str(&stdout).unwrap();
                assert_eq!(response["ok"], true);
                assert_eq!(response["partial"], false);
                assert_eq!(response["errors"], serde_json::json!([]));
                let trackers = response["data"]["trackers"].as_array().unwrap();
                assert_eq!(trackers.len(), 2);
                let exhausted = trackers
                    .iter()
                    .find(|t| t["id"] == "litellm-exhausted")
                    .unwrap();
                let budget = &exhausted["metrics"][0];
                assert_eq!(budget["remaining"], 0.0);
                assert_eq!(budget["used"], 41.5);
                assert_eq!(budget["limit"], 40.0);
                assert!(budget.get("resets_at").is_none());
                assert_eq!(
                    exhausted["assessment"],
                    serde_json::json!({
                        "status": "exhausted",
                        "limiting_metric": "budget",
                        "remaining_ratio": 0.0,
                        "available_again_at": null,
                        "low_threshold": 0.2,
                        "projected_exhaustion_at": null,
                        "exhausts_before_reset": null
                    })
                );
                let active = trackers
                    .iter()
                    .find(|t| t["id"] == "litellm-active")
                    .unwrap();
                assert_eq!(
                    active["assessment"],
                    serde_json::json!({
                        "status": "available",
                        "limiting_metric": "budget",
                        "remaining_ratio": 0.8,
                        "available_again_at": null,
                        "low_threshold": 0.2,
                        "projected_exhaustion_at": null,
                        "exhausts_before_reset": null
                    })
                );
            } else {
                assert!(stdout.contains("litellm-active:\n"), "{stdout}");
                assert!(
                    stdout.contains("litellm-exhausted (exhausted):\n"),
                    "{stdout}"
                );
                assert!(
                    stdout.contains("used: $41.50 of $40.00 (100.0%)"),
                    "{stdout}"
                );
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn litellm_without_a_budget_shows_spend_in_human_and_json_usage() {
    use chrono::Utc;
    use httpmock::{Method::GET, MockServer};
    use yaait::{FileRegistry, Secret, TrackerManifest};

    let server = MockServer::start();
    let home = tempfile::tempdir().unwrap();
    let registry = FileRegistry::new(isolated_paths(home.path()));
    for (id, token, spend) in [
        ("litellm-personal", "sk-personal", 2.0),
        ("litellm-work", "sk-work", 3.5),
    ] {
        server.mock(|when, then| {
            when.method(GET)
                .path("/key/info")
                .header("authorization", format!("Bearer {token}"));
            then.status(200)
                .json_body(serde_json::json!({"info": {"max_budget": null}}));
        });
        server.mock(|when, then| {
            when.method(GET)
                .path("/v2/user/info")
                .header("authorization", format!("Bearer {token}"));
            then.status(200)
                .json_body(serde_json::json!({"max_budget": null}));
        });
        server.mock(|when, then| {
            when.method(GET)
                .path("/user/daily/activity/aggregated")
                .header("authorization", format!("Bearer {token}"));
            then.status(200).json_body(serde_json::json!({"metadata": {
                "total_spend": spend, "total_tokens": 100.0
            }}));
        });
        let tracker = TrackerManifest {
            schema_version: 1,
            id: id.parse().unwrap(),
            provider: "litellm".parse().unwrap(),
            name: id.into(),
            description: None,
            enabled: true,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            settings: serde_json::json!({"base_url": server.base_url(), "window": "30d"})
                .as_object()
                .unwrap()
                .clone(),
            extensions: Default::default(),
        };
        registry
            .add(&tracker, &[("token".into(), Secret::new(token))].into())
            .unwrap();
    }
    for json in [false, true] {
        for details in [false, true] {
            let mut command = yaait_in(home.path());
            if json {
                command.args(["--format", "json"]);
            }
            command.args(["usage", "--refresh"]);
            if details {
                command.arg("--details");
            }
            let output = command.output().unwrap();
            assert!(output.status.success());
            assert!(output.stderr.is_empty());
            let stdout = String::from_utf8(output.stdout).unwrap();
            assert!(!stdout.contains("sk-personal"));
            assert!(!stdout.contains("sk-work"));
            if json {
                let response: Value = serde_json::from_str(&stdout).unwrap();
                assert_eq!(response["schema_version"], 2);
                assert_eq!(response["ok"], true);
                let trackers = response["data"]["trackers"].as_array().unwrap();
                assert_eq!(trackers.len(), 2);
                for (id, value) in [("litellm-personal", 2.0), ("litellm-work", 3.5)] {
                    let tracker = trackers.iter().find(|t| t["id"] == id).unwrap();
                    let metrics = tracker["metrics"].as_array().unwrap();
                    assert_eq!(metrics.len(), if details { 3 } else { 1 });
                    let spend = metrics.iter().find(|m| m["id"] == "month-spend").unwrap();
                    assert_eq!(spend["tier"], "primary");
                    assert_eq!(spend["value"], value);
                    assert_eq!(spend["period"], "month");
                    assert!(spend.get("limit").is_none());
                    assert!(spend.get("remaining").is_none());
                    assert_eq!(tracker["assessment"]["status"], "unknown");
                    assert_eq!(tracker["assessment"]["limiting_metric"], Value::Null);
                }
            } else {
                // The detailed view says when and how each report was observed.
                let observed = if details {
                    "(fetched, under a minute ago)\n"
                } else {
                    ""
                };
                for (id, spend) in [("litellm-personal", "$2.00"), ("litellm-work", "$3.50")] {
                    let header = format!("{id}:\n");
                    let start = stdout.find(&header).expect(&stdout) + header.len();
                    let block = &stdout[start..];
                    assert_eq!(block.starts_with("    observed: "), details, "{stdout}");
                    assert!(
                        block.contains(&format!("{observed}    Month-to-date spend: {spend}")),
                        "{stdout}"
                    );
                }
                assert_eq!(stdout.contains("Total tokens:"), details);
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn litellm_setup_accepts_a_key_whose_budget_is_exceeded() {
    use httpmock::{Method::GET, MockServer};
    use std::io::Write;
    use std::process::Stdio;

    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/key/info")
            .header("authorization", "Bearer sk-exhausted");
        then.status(422).json_body(serde_json::json!({"error": {
            "type": "budget_exceeded",
            "message": "Budget has been exceeded! TeamMember=sk-exhausted Current cost: 41.5, Max budget: 40.0"
        }}));
    });
    server.mock(|when, then| {
        when.method(GET)
            .path("/key/info")
            .header("authorization", "Bearer sk-active");
        then.status(200).json_body(serde_json::json!({"info": {
            "user_id": "user-7", "spend": 2.0, "max_budget": 10.0
        }}));
    });
    server.mock(|when, then| {
        when.method(GET)
            .path("/user/daily/activity/aggregated")
            .header("authorization", "Bearer sk-active");
        then.status(200)
            .json_body(serde_json::json!({"metadata": {"total_spend": 2.0}}));
    });

    let home = tempfile::tempdir().unwrap();
    for (id, token) in [
        ("litellm-exhausted", "sk-exhausted"),
        ("litellm-active", "sk-active"),
    ] {
        let mut child = yaait_in(home.path())
            .args(["--format", "json", "add", "--provider", "litellm"])
            .args(["--input", "-", id])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let input = serde_json::json!({"base_url": server.base_url(), "token": token});
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(!stdout.contains(token));
        let response: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(response["ok"], true);
    }

    let output = yaait_in(home.path())
        .args(["--format", "json", "usage"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["partial"], false);
    let trackers = response["data"]["trackers"].as_array().unwrap();
    assert_eq!(trackers.len(), 2);
    let exhausted = trackers
        .iter()
        .find(|t| t["id"] == "litellm-exhausted")
        .unwrap();
    assert_eq!(exhausted["metrics"][0]["remaining"], 0.0);
    assert_eq!(exhausted["metrics"][0]["used"], 41.5);
    let active = trackers
        .iter()
        .find(|t| t["id"] == "litellm-active")
        .unwrap();
    assert_eq!(active["metrics"][0]["remaining"], 8.0);
}

/// Registers an enabled tracker with a token under the isolated home.
#[cfg(unix)]
fn register_tracker(
    home: &std::path::Path,
    id: &str,
    provider: &str,
    token: &str,
    settings: Value,
) {
    use chrono::Utc;
    use yaait::{FileRegistry, Secret, TrackerManifest};

    let tracker = TrackerManifest {
        schema_version: 1,
        id: id.parse().unwrap(),
        provider: provider.parse().unwrap(),
        name: id.into(),
        description: None,
        enabled: true,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        settings: settings.as_object().unwrap().clone(),
        extensions: Default::default(),
    };
    FileRegistry::new(isolated_paths(home))
        .add(&tracker, &[("token".into(), Secret::new(token))].into())
        .unwrap();
}

/// Mocks LiteLLM keys: `sk-active` has $8 of $10 left, `sk-exhausted` is
/// over budget, and `sk-broken` fails with a server error.
#[cfg(unix)]
fn litellm_check_server() -> httpmock::MockServer {
    use httpmock::{Method::GET, MockServer};

    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET)
            .path("/key/info")
            .header("authorization", "Bearer sk-active");
        then.status(200)
            .json_body(serde_json::json!({"info": {"spend": 2.0, "max_budget": 10.0}}));
    });
    server.mock(|when, then| {
        when.method(GET)
            .path("/key/info")
            .header("authorization", "Bearer sk-exhausted");
        then.status(422).json_body(serde_json::json!({"error": {
            "type": "budget_exceeded",
            "message": "Budget has been exceeded! Current cost: 41.5, Max budget: 40.0"
        }}));
    });
    server.mock(|when, then| {
        when.method(GET)
            .path("/key/info")
            .header("authorization", "Bearer sk-broken");
        then.status(500).body("internal error");
    });
    server.mock(|when, then| {
        when.method(GET).path("/user/daily/activity/aggregated");
        then.status(200)
            .json_body(serde_json::json!({"metadata": {"total_spend": 2.0}}));
    });
    server
}

/// Adds LiteLLM trackers whose tokens select a mocked response.
#[cfg(unix)]
fn add_litellm_trackers(
    home: &std::path::Path,
    server: &httpmock::MockServer,
    trackers: &[(&str, &str)],
) {
    use std::io::Write;
    use std::process::Stdio;

    for (id, token) in trackers {
        let mut child = yaait_in(home)
            .args(["--format", "json", "add", "--provider", "litellm"])
            .args(["--input", "-", id])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let input = serde_json::json!({"base_url": server.base_url(), "token": token});
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}

/// Runs `yaait check` in JSON and human form and returns both outputs. Both
/// runs must exit with `code`.
#[cfg(unix)]
fn run_check(home: &std::path::Path, args: &[&str], code: i32) -> (Value, String, String) {
    let output = yaait_in(home)
        .args(["--format", "json", "check"])
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(code),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(output.stderr.is_empty());
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["schema_version"], 2);
    assert_eq!(response["command"], "check");
    assert_eq!(response["partial"], false);
    let human = yaait_in(home).arg("check").args(args).output().unwrap();
    assert_eq!(human.status.code(), Some(code), "{args:?}");
    let stdout = String::from_utf8(human.stdout).unwrap();
    let stderr = String::from_utf8(human.stderr).unwrap();
    for text in [&stdout, &stderr, &response.to_string()] {
        assert!(!text.contains("sk-"), "credential leaked: {text}");
    }
    (response, stdout, stderr)
}

#[cfg(unix)]
fn check_entry<'a>(response: &'a Value, id: &str) -> &'a Value {
    response["data"]["trackers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tracker| tracker["id"] == id)
        .unwrap()
}

#[cfg(unix)]
#[test]
fn check_requires_every_tracker_or_any_with_two_trackers_of_one_provider() {
    let server = litellm_check_server();
    let home = tempfile::tempdir().unwrap();
    add_litellm_trackers(
        home.path(),
        &server,
        &[
            ("litellm-active", "sk-active"),
            ("litellm-exhausted", "sk-exhausted"),
        ],
    );

    let (response, stdout, stderr) = run_check(home.path(), &["--refresh"], 3);
    assert_eq!(response["ok"], true);
    assert_eq!(response["errors"], serde_json::json!([]));
    let data = &response["data"];
    assert_eq!(data["passed"], false);
    assert_eq!(data["mode"], "all");
    assert_eq!(data["min_remaining"], Value::Null);
    assert_eq!(data["trackers"].as_array().unwrap().len(), 2);
    let active = check_entry(&response, "litellm-active");
    assert_eq!(active["provider"], "litellm");
    assert_eq!(active["passed"], true);
    assert_eq!(active["reason"], Value::Null);
    assert_eq!(active["assessment"]["status"], "available");
    assert_eq!(active["assessment"]["remaining_ratio"], 0.8);
    assert!(active["observed_at"].is_string());
    let exhausted = check_entry(&response, "litellm-exhausted");
    assert_eq!(exhausted["passed"], false);
    assert_eq!(exhausted["reason"], "exhausted");
    assert_eq!(exhausted["assessment"]["status"], "exhausted");
    assert_eq!(
        stdout,
        "pass  litellm-active (available, 80% left)\n\
         fail  litellm-exhausted (exhausted)\n\
         check failed: 1 of 2 trackers pass, all required\n"
    );
    assert!(stderr.is_empty());

    let (response, stdout, _) = run_check(home.path(), &["--any"], 0);
    assert_eq!(response["ok"], true);
    assert_eq!(response["data"]["passed"], true);
    assert_eq!(response["data"]["mode"], "any");
    assert!(stdout.ends_with("check passed: 1 of 2 trackers pass, at least one required\n"));

    let (response, stdout, _) = run_check(home.path(), &["--tracker", "litellm-active"], 0);
    assert_eq!(response["data"]["trackers"].as_array().unwrap().len(), 1);
    assert_eq!(
        stdout,
        "pass  litellm-active (available, 80% left)\n\
         check passed: 1 of 1 trackers pass, all required\n"
    );

    for (threshold, code) in [("80%", 0), ("0.8", 0), ("90%", 3), ("0.85", 3)] {
        let (response, stdout, _) = run_check(
            home.path(),
            &["--tracker", "litellm-active", "--min-remaining", threshold],
            code,
        );
        let expected = threshold
            .strip_suffix('%')
            .map(|percent| percent.parse::<f64>().unwrap() / 100.0)
            .unwrap_or_else(|| threshold.parse().unwrap());
        assert_eq!(response["data"]["min_remaining"], expected);
        let active = check_entry(&response, "litellm-active");
        if code == 0 {
            assert_eq!(active["reason"], Value::Null);
        } else {
            assert_eq!(active["reason"], "below_threshold");
            assert!(
                stdout.contains("fail  litellm-active (available, 80% left, below "),
                "{stdout}"
            );
        }
    }

    // Thresholds finer than a ratio's precision are rounded up, so the
    // threshold shown is the one compared.
    let (response, stdout, _) = run_check(
        home.path(),
        &["--tracker", "litellm-active", "--min-remaining", "0.800001"],
        3,
    );
    assert_eq!(response["data"]["min_remaining"], 0.8001);
    assert!(
        stdout.starts_with("fail  litellm-active (available, 80% left, below 80.01%)\n"),
        "{stdout}"
    );

    // A threshold does not rescue an exhausted tracker under --any.
    let (response, _, _) = run_check(home.path(), &["--any", "--min-remaining", "90%"], 3);
    assert_eq!(response["data"]["passed"], false);
}

#[cfg(unix)]
#[test]
fn check_handles_balances_and_unknown_budgets() {
    use chrono::Utc;
    use serde_json::Map;
    use yaait::{MetricKind, MetricTier, ReportCache, UsageMetric, UsageReport};

    let home = tempfile::tempdir().unwrap();
    let paths = isolated_paths(home.path());
    for id in ["deepseek-balance", "deepseek-unknown"] {
        register_tracker(
            home.path(),
            id,
            "deepseek",
            "sk-unused",
            serde_json::json!({}),
        );
        let metrics = if id == "deepseek-balance" {
            vec![UsageMetric {
                id: "balance-usd".into(),
                label: "Balance".into(),
                kind: MetricKind::Balance,
                tier: MetricTier::Primary,
                fallback: false,
                unit: "usd".into(),
                used: None,
                remaining: None,
                limit: None,
                value: Some(12.5),
                period: None,
                resets_at: None,
                attributes: Map::new(),
            }]
        } else {
            Vec::new()
        };
        // A fresh cached report stands in for the provider's response.
        ReportCache::new(paths.tracker_cache(&id.parse().unwrap())).store(
            &UsageReport {
                observed_at: Utc::now(),
                accepts_requests: None,
                identity: None,
                metrics,
                attributes: Map::new(),
            },
            generation(home.path(), id),
        );
    }

    let (response, stdout, _) = run_check(home.path(), &["--tracker", "deepseek-balance"], 0);
    let balance = check_entry(&response, "deepseek-balance");
    assert_eq!(balance["assessment"]["status"], "available");
    assert_eq!(balance["assessment"]["remaining_ratio"], Value::Null);
    assert!(
        stdout.starts_with("pass  deepseek-balance (available)\n"),
        "{stdout}"
    );

    let (response, stdout, _) = run_check(
        home.path(),
        &["--tracker", "deepseek-balance", "--min-remaining", "10%"],
        3,
    );
    assert_eq!(
        check_entry(&response, "deepseek-balance")["reason"],
        "ratio_unknown"
    );
    assert!(
        stdout.starts_with("fail  deepseek-balance (balance has no ratio for --min-remaining)\n"),
        "{stdout}"
    );

    let (response, stdout, _) = run_check(
        home.path(),
        &[
            "--tracker",
            "deepseek-balance",
            "--min-remaining",
            "10%",
            "--allow-unknown",
        ],
        0,
    );
    assert_eq!(
        check_entry(&response, "deepseek-balance")["reason"],
        Value::Null
    );
    assert!(
        stdout.starts_with("pass  deepseek-balance (available, balance has no ratio, allowed)\n"),
        "{stdout}"
    );

    let (response, stdout, _) = run_check(home.path(), &["--tracker", "deepseek-unknown"], 3);
    let unknown = check_entry(&response, "deepseek-unknown");
    assert_eq!(unknown["reason"], "unknown");
    assert_eq!(unknown["assessment"]["status"], "unknown");
    assert!(
        stdout.starts_with("fail  deepseek-unknown (unknown budget)\n"),
        "{stdout}"
    );

    let (response, stdout, _) = run_check(
        home.path(),
        &["--tracker", "deepseek-unknown", "--allow-unknown"],
        0,
    );
    assert_eq!(check_entry(&response, "deepseek-unknown")["passed"], true);
    assert!(
        stdout.starts_with("pass  deepseek-unknown (unknown budget, allowed)\n"),
        "{stdout}"
    );

    // Both trackers, all required: the unknown one fails the check.
    let (response, _, _) = run_check(home.path(), &[], 3);
    assert_eq!(response["data"]["trackers"].as_array().unwrap().len(), 2);
    run_check(home.path(), &["--allow-unknown"], 0);
}

#[cfg(unix)]
#[test]
fn check_attributes_tracker_errors_and_exits_by_the_decided_outcome() {
    let server = litellm_check_server();
    let home = tempfile::tempdir().unwrap();
    add_litellm_trackers(
        home.path(),
        &server,
        &[
            ("litellm-active", "sk-active"),
            ("litellm-exhausted", "sk-exhausted"),
        ],
    );
    // Setup would reject the failing key, so register it directly.
    register_tracker(
        home.path(),
        "litellm-broken",
        "litellm",
        "sk-broken",
        serde_json::json!({"base_url": server.base_url(), "window": "30d"}),
    );

    let check = |args: &[&str], code: i32| {
        let output = yaait_in(home.path())
            .args(["--format", "json", "check"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{args:?}");
        let response: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(response["command"], "check");
        assert_eq!(response["ok"], false, "{args:?}");
        assert_eq!(response["partial"], false);
        let errors = response["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1, "{args:?}");
        assert_eq!(errors[0]["tracker_id"], "litellm-broken");
        let broken = check_entry(&response, "litellm-broken");
        assert_eq!(broken["passed"], false);
        assert_eq!(broken["reason"], "error");
        assert_eq!(broken["provider"], "litellm");
        assert_eq!(broken["assessment"], Value::Null);
        assert_eq!(broken["observed_at"], Value::Null);
        response
    };
    let active = ["--tracker", "litellm-active", "--tracker", "litellm-broken"];
    let exhausted = [
        "--tracker",
        "litellm-exhausted",
        "--tracker",
        "litellm-broken",
    ];

    // all: every tracker that reported passed, so the error could change it.
    let response = check(&[&["--refresh"][..], &active].concat(), 1);
    assert_eq!(response["data"]["passed"], false);
    assert_eq!(check_entry(&response, "litellm-active")["passed"], true);
    // all: a reported failure decides the outcome despite the error.
    let response = check(&exhausted, 3);
    assert_eq!(response["data"]["passed"], false);
    assert_eq!(
        check_entry(&response, "litellm-exhausted")["reason"],
        "exhausted"
    );
    // any: a reported pass decides the outcome despite the error.
    let response = check(&[&["--any"][..], &active].concat(), 0);
    assert_eq!(response["data"]["passed"], true);
    // any: nothing passed, so the error could change it.
    let response = check(&[&["--any"][..], &exhausted].concat(), 1);
    assert_eq!(response["data"]["passed"], false);

    let human = yaait_in(home.path())
        .arg("check")
        .args(active)
        .output()
        .unwrap();
    assert_eq!(human.status.code(), Some(1));
    let stdout = String::from_utf8(human.stdout).unwrap();
    let stderr = String::from_utf8(human.stderr).unwrap();
    assert!(
        stdout.contains("fail  litellm-broken (error, see stderr)\n"),
        "{stdout}"
    );
    assert!(stderr.contains("litellm-broken"), "{stderr}");
    assert!(!stderr.contains("sk-"), "{stderr}");
    let human = yaait_in(home.path())
        .arg("check")
        .args(exhausted)
        .output()
        .unwrap();
    assert_eq!(human.status.code(), Some(3));
}

#[test]
fn check_rejects_invalid_thresholds() {
    for threshold in ["1.5", "-0.1", "150%", "abc", "20"] {
        let output = yaait()
            .args(["--format", "json", "check"])
            .arg(format!("--min-remaining={threshold}"))
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{threshold}");
        let response: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(response["ok"], false);
        assert_eq!(response["errors"][0]["code"], "invalid_input");
        assert!(
            response["errors"][0]["message"]
                .as_str()
                .unwrap()
                .contains("--min-remaining"),
            "{threshold}"
        );
    }
}

#[cfg(unix)]
#[test]
fn check_without_trackers_is_an_error_that_keeps_discovery_warnings() {
    let home = tempfile::tempdir().unwrap();
    let output = yaait_in(home.path())
        .args(["--format", "json", "check"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["command"], "check");
    assert_eq!(response["ok"], false);
    assert_eq!(response["data"], Value::Null);
    assert_eq!(response["errors"][0]["code"], "no_trackers");
    assert_eq!(response["warnings"], serde_json::json!([]));

    // The only tracker uses a provider this build does not know.
    register_tracker(
        home.path(),
        "retired-work",
        "retired-provider",
        "sk-unused",
        serde_json::json!({}),
    );
    let output = yaait_in(home.path())
        .args(["--format", "json", "check"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["errors"][0]["code"], "no_trackers");
    assert_eq!(response["warnings"][0]["code"], "unknown_provider");
    assert_eq!(response["warnings"][0]["tracker_id"], "retired-work");

    let human = yaait_in(home.path()).arg("check").output().unwrap();
    assert_eq!(human.status.code(), Some(1));
    assert!(human.stdout.is_empty());
    let stderr = String::from_utf8(human.stderr).unwrap();
    assert!(stderr.contains("unknown_provider"), "{stderr}");
    assert!(stderr.contains("no_trackers"), "{stderr}");
}

/// Rewrites a tracker's cached report as if it had been observed `age` ago,
/// and returns the rewritten report.
#[cfg(unix)]
fn age_cached_report(
    home: &std::path::Path,
    from: &str,
    to: &str,
    age: chrono::Duration,
) -> yaait::UsageReport {
    use yaait::ReportCache;

    let paths = isolated_paths(home);
    let mut report = cached_report(home, from).unwrap();
    report.observed_at = chrono::Utc::now() - age;
    ReportCache::new(paths.tracker_cache(&to.parse().unwrap()))
        .store(&report, generation(home, to));
    report
}

/// The configuration generation a tracker's cache entries must carry.
#[cfg(unix)]
fn generation(home: &std::path::Path, id: &str) -> chrono::DateTime<chrono::Utc> {
    yaait::FileRegistry::new(isolated_paths(home))
        .load_manifest(&id.parse().unwrap())
        .unwrap()
        .updated_at
}

#[cfg(unix)]
fn cached_report(home: &std::path::Path, id: &str) -> Option<yaait::UsageReport> {
    yaait::ReportCache::new(isolated_paths(home).tracker_cache(&id.parse().unwrap()))
        .load(generation(home, id), chrono::Utc::now())
}

/// Runs `yaait --format json usage` and checks the exit status.
#[cfg(unix)]
fn run_usage(home: &std::path::Path, args: &[&str], code: i32) -> Value {
    let output = yaait_in(home)
        .args(["--format", "json", "usage"])
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(code),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(output.stderr.is_empty());
    serde_json::from_slice(&output.stdout).unwrap()
}

#[cfg(unix)]
fn usage_entry<'a>(response: &'a Value, id: &str) -> &'a Value {
    response["data"]["trackers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tracker| tracker["id"] == id)
        .unwrap_or_else(|| panic!("{id} missing: {response}"))
}

#[cfg(unix)]
#[test]
fn usage_max_age_decides_between_cached_and_fetched_reports() {
    let server = litellm_check_server();
    let home = tempfile::tempdir().unwrap();
    add_litellm_trackers(
        home.path(),
        &server,
        &[("litellm-a", "sk-active"), ("litellm-b", "sk-active")],
    );
    for id in ["litellm-a", "litellm-b"] {
        age_cached_report(home.path(), id, id, chrono::Duration::minutes(10));
    }
    let ten_minutes = 600..610;

    // Both ten-minute-old reports are within an hour: served from cache.
    let response = run_usage(home.path(), &["--max-age", "1h"], 0);
    for id in ["litellm-a", "litellm-b"] {
        let tracker = usage_entry(&response, id);
        assert_eq!(tracker["cached"], true, "{id}");
        assert_eq!(tracker["stale"], false, "{id}");
        let age = tracker["age_seconds"].as_i64().unwrap();
        assert!(ten_minutes.contains(&age), "{id}: {age}");
    }
    let human = yaait_in(home.path())
        .args(["usage", "--details", "--max-age", "1h"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(human.stdout).unwrap();
    assert!(stdout.starts_with("litellm-a:\n    observed: "), "{stdout}");
    assert!(stdout.contains(" (cached, 10 minutes ago)\n"), "{stdout}");
    // Staleness is the only freshness note in the default view.
    let human = yaait_in(home.path())
        .args(["usage", "--max-age", "1h"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(human.stdout).unwrap();
    assert!(!stdout.contains("observed"), "{stdout}");
    assert!(stdout.starts_with("litellm-a:\n"), "{stdout}");

    // A tighter max-age fetches one tracker and leaves the other cached.
    let response = run_usage(
        home.path(),
        &["--max-age", "30s", "--tracker", "litellm-a"],
        0,
    );
    let fetched = usage_entry(&response, "litellm-a");
    assert_eq!(fetched["cached"], false);
    assert!(fetched["age_seconds"].as_i64().unwrap() < 5);
    let response = run_usage(home.path(), &["--max-age", "1h"], 0);
    assert_eq!(usage_entry(&response, "litellm-a")["cached"], true);
    assert!(
        usage_entry(&response, "litellm-a")["age_seconds"]
            .as_i64()
            .unwrap()
            < 5
    );
    let other = usage_entry(&response, "litellm-b");
    assert!(ten_minutes.contains(&other["age_seconds"].as_i64().unwrap()));

    // The default five minutes fetches the ten-minute-old report.
    let response = run_usage(home.path(), &[], 0);
    assert_eq!(usage_entry(&response, "litellm-b")["cached"], false);

    // Zero, like --refresh, always fetches, even a report seconds old.
    for args in [&["--max-age", "0"][..], &["--refresh"]] {
        let response = run_usage(home.path(), args, 0);
        for id in ["litellm-a", "litellm-b"] {
            assert_eq!(usage_entry(&response, id)["cached"], false, "{args:?}");
        }
    }
    let response = run_check(home.path(), &["--max-age", "1h"], 0).0;
    assert_eq!(check_entry(&response, "litellm-a")["cached"], true);
    assert!(check_entry(&response, "litellm-a")["age_seconds"].is_i64());
}

#[cfg(unix)]
#[test]
fn usage_falls_back_to_a_recent_report_when_a_fetch_fails() {
    let server = litellm_check_server();
    let home = tempfile::tempdir().unwrap();
    add_litellm_trackers(home.path(), &server, &[("litellm-active", "sk-active")]);
    // Setup would reject the failing key, so register it directly and give
    // it a cached report from three hours ago.
    register_tracker(
        home.path(),
        "litellm-broken",
        "litellm",
        "sk-broken",
        serde_json::json!({"base_url": server.base_url(), "window": "30d"}),
    );
    let cached = age_cached_report(
        home.path(),
        "litellm-active",
        "litellm-broken",
        chrono::Duration::hours(3),
    );

    let response = run_usage(home.path(), &["--max-age", "0"], 2);
    assert_eq!(response["ok"], false);
    assert_eq!(response["partial"], true);
    let errors = response["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["tracker_id"], "litellm-broken");
    let active = usage_entry(&response, "litellm-active");
    assert_eq!(active["cached"], false);
    assert_eq!(active["stale"], false);
    let stale = usage_entry(&response, "litellm-broken");
    assert_eq!(stale["stale"], true);
    assert_eq!(stale["cached"], true);
    let age = stale["age_seconds"].as_i64().unwrap();
    assert!((10_800..10_810).contains(&age), "{age}");
    let observed_at: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(stale["observed_at"].clone()).unwrap();
    assert_eq!(observed_at, cached.observed_at);
    assert!(stale["assessment"]["status"].is_string());
    // The failed fetch did not touch the cache.
    assert_eq!(
        cached_report(home.path(), "litellm-broken"),
        Some(cached.clone())
    );

    // A stale report alone is still partial.
    run_usage(home.path(), &["--tracker", "litellm-broken"], 2);

    for (details, observed) in [(false, None), (true, Some(" (stale, 3 hours ago)\n"))] {
        let mut command = yaait_in(home.path());
        command.arg("usage");
        if details {
            command.arg("--details");
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stdout.contains("litellm-broken (stale, observed 3 hours ago):\n"),
            "{stdout}"
        );
        assert!(stdout.contains("litellm-active:\n"), "{stdout}");
        assert_eq!(stdout.contains("observed: "), details, "{stdout}");
        if let Some(observed) = observed {
            assert!(stdout.contains(observed), "{stdout}");
            assert!(
                stdout.contains("litellm-active:\n    observed: "),
                "{stdout}"
            );
        }
        assert!(stderr.contains("litellm-broken"), "{stderr}");
        assert!(!stdout.contains("sk-") && !stderr.contains("sk-"));
    }

    // check never trusts a stale report: the tracker fails with its error.
    let output = yaait_in(home.path())
        .args(["--format", "json", "check", "--tracker", "litellm-broken"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    let broken = check_entry(&response, "litellm-broken");
    assert_eq!(broken["reason"], "error");
    assert_eq!(broken["assessment"], Value::Null);
    assert_eq!(broken["cached"], Value::Null);
    assert_eq!(response["errors"][0]["tracker_id"], "litellm-broken");

    // A report older than a day is no fallback: only the error remains.
    let old = age_cached_report(
        home.path(),
        "litellm-broken",
        "litellm-broken",
        chrono::Duration::hours(25),
    );
    let response = run_usage(home.path(), &["--tracker", "litellm-broken"], 1);
    assert_eq!(response["ok"], false);
    assert_eq!(response["partial"], false);
    assert_eq!(response["data"]["trackers"], serde_json::json!([]));
    assert_eq!(response["errors"][0]["tracker_id"], "litellm-broken");
    assert_eq!(cached_report(home.path(), "litellm-broken"), Some(old));
    let response = run_usage(home.path(), &[], 2);
    assert_eq!(response["data"]["trackers"].as_array().unwrap().len(), 1);
    assert_eq!(usage_entry(&response, "litellm-active")["stale"], false);
}

#[test]
fn max_age_rejects_invalid_durations_and_conflicts_with_refresh() {
    for command in ["usage", "check"] {
        for value in ["30", "-5m", "1.5h", "5ms", "1d", "abc", ""] {
            let output = yaait()
                .args(["--format", "json", command])
                .arg(format!("--max-age={value}"))
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(1), "{command} {value}");
            let response: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(response["errors"][0]["code"], "invalid_input");
            let message = response["errors"][0]["message"].as_str().unwrap();
            assert!(message.contains("--max-age"), "{message}");
            assert!(message.contains("30s, 5m, or 1h"), "{message}");
        }
        let output = yaait()
            .args(["--format", "json", command, "--refresh", "--max-age", "5m"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{command}");
        let response: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(response["errors"][0]["code"], "invalid_input");
        let message = response["errors"][0]["message"].as_str().unwrap();
        assert!(
            message.contains("--refresh") && message.contains("--max-age"),
            "{message}"
        );
    }
}

/// Runs `yaait --format json history` and checks the exit status.
#[cfg(unix)]
fn run_history(home: &std::path::Path, args: &[&str], code: i32) -> Value {
    let output = yaait_in(home)
        .args(["--format", "json", "history"])
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(code),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(output.stderr.is_empty());
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["schema_version"], 2);
    assert_eq!(response["command"], "history");
    response
}

/// Observations per tracker ID in a `history` response.
#[cfg(unix)]
fn observation_count(response: &Value, id: &str) -> usize {
    response["data"]["observations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|observation| observation["tracker_id"] == id)
        .count()
}

/// Rows of a tracker in a history table, read straight from the database.
#[cfg(unix)]
fn history_rows(home: &std::path::Path, table: &str, id: &str) -> i64 {
    let connection = rusqlite::Connection::open(isolated_paths(home).history_file()).unwrap();
    connection
        .query_row(
            &format!("SELECT count(*) FROM {table} WHERE tracker_id = ?1"),
            [id],
            |row| row.get(0),
        )
        .unwrap()
}

#[cfg(unix)]
#[test]
fn history_records_fetches_and_failures_of_two_trackers_of_one_provider() {
    let server = litellm_check_server();
    let home = tempfile::tempdir().unwrap();
    add_litellm_trackers(
        home.path(),
        &server,
        &[("litellm-a", "sk-active"), ("litellm-b", "sk-active")],
    );
    // Setup fetched and recorded one report per tracker.
    let response = run_history(home.path(), &[], 0);
    assert_eq!(observation_count(&response, "litellm-a"), 1);
    assert_eq!(observation_count(&response, "litellm-b"), 1);

    // Cached reports are not recorded again; fetched ones are.
    run_usage(home.path(), &[], 0);
    let response = run_history(home.path(), &[], 0);
    assert_eq!(observation_count(&response, "litellm-a"), 1);
    run_usage(home.path(), &["--refresh"], 0);
    let response = run_history(home.path(), &["--details"], 0);
    assert_eq!(observation_count(&response, "litellm-a"), 2);
    assert_eq!(observation_count(&response, "litellm-b"), 2);
    assert_eq!(response["ok"], true);
    let observation = &response["data"]["observations"][0];
    for key in [
        "tracker_id",
        "provider",
        "tracker_generation",
        "observed_at",
        "identity",
        "metrics",
    ] {
        assert!(observation.get(key).is_some(), "{key}: {observation}");
    }
    assert_eq!(observation["provider"], "litellm");
    let budget = observation["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|metric| metric["id"] == "budget")
        .unwrap_or_else(|| panic!("{observation}"));
    assert_eq!(budget["id"], "budget");
    assert_eq!(budget["kind"], "quota");
    assert_eq!(budget["tier"], "primary");
    assert_eq!(budget["unit"], "usd");
    assert_eq!(budget["used"], 2.0);
    assert_eq!(budget["limit"], 10.0);
    // Unknown values are null, not zero or missing.
    assert_eq!(budget["value"], Value::Null);
    assert_eq!(budget["resets_at"], Value::Null);
    assert_eq!(response["data"]["failures"], serde_json::json!([]));
    // Newest first.
    let times: Vec<chrono::DateTime<chrono::Utc>> = response["data"]["observations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| serde_json::from_value(o["observed_at"].clone()).unwrap())
        .collect();
    assert!(times.windows(2).all(|pair| pair[0] >= pair[1]), "{times:?}");
    // The primary view leaves detail metrics out; --details includes them.
    let primary = run_history(home.path(), &[], 0);
    for observation in primary["data"]["observations"].as_array().unwrap() {
        for metric in observation["metrics"].as_array().unwrap() {
            assert_eq!(metric["tier"], "primary", "{metric}");
        }
    }
    let details_metrics = response["data"]["observations"][0]["metrics"]
        .as_array()
        .unwrap()
        .len();
    assert!(details_metrics > 1, "{response}");

    // A failing tracker falls back to a stale report, which isn't recorded;
    // the failure is.
    register_tracker(
        home.path(),
        "litellm-broken",
        "litellm",
        "sk-broken",
        serde_json::json!({"base_url": server.base_url(), "window": "30d"}),
    );
    age_cached_report(
        home.path(),
        "litellm-a",
        "litellm-broken",
        chrono::Duration::hours(1),
    );
    let usage = run_usage(home.path(), &["--tracker", "litellm-broken"], 2);
    assert_eq!(usage_entry(&usage, "litellm-broken")["stale"], true);
    let response = run_history(home.path(), &["--tracker", "litellm-broken"], 0);
    assert_eq!(response["data"]["observations"], serde_json::json!([]));
    let failures = response["data"]["failures"].as_array().unwrap();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["tracker_id"], "litellm-broken");
    assert_eq!(failures[0]["provider"], "litellm");
    assert_eq!(failures[0]["code"], "invalid_provider_response");
    assert!(failures[0]["attempted_at"].is_string());

    // Filters: trackers, metrics, time, and limit.
    let response = run_history(home.path(), &["--tracker", "litellm-b"], 0);
    assert_eq!(observation_count(&response, "litellm-a"), 0);
    assert_eq!(observation_count(&response, "litellm-b"), 2);
    assert_eq!(response["data"]["failures"], serde_json::json!([]));
    let response = run_history(home.path(), &["--metric", "budget", "--limit", "1"], 0);
    assert_eq!(
        response["data"]["observations"].as_array().unwrap().len(),
        1
    );
    assert_eq!(response["data"]["failures"].as_array().unwrap().len(), 1);
    let response = run_history(home.path(), &["--metric", "no-such-metric"], 0);
    assert_eq!(response["data"]["observations"], serde_json::json!([]));
    let response = run_history(
        home.path(),
        &[
            "--since",
            "2000-01-01T00:00:00Z",
            "--until",
            "2000-01-02T00:00:00Z",
        ],
        0,
    );
    assert_eq!(response["data"]["observations"], serde_json::json!([]));
    assert_eq!(response["data"]["failures"], serde_json::json!([]));
    let response = run_history(home.path(), &["--since", "1h"], 0);
    assert_eq!(
        response["data"]["observations"].as_array().unwrap().len(),
        4
    );
    let response = run_history(home.path(), &["--tracker", "no-such-tracker"], 1);
    assert_eq!(response["errors"][0]["code"], "tracker_not_found");

    // Human output: one line per observation and primary metric, newest
    // first, with failures in between.
    let output = yaait_in(home.path()).arg("history").output().unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 5, "{stdout}");
    assert!(
        lines[0].ends_with("  litellm-broken  fetch failed: invalid_provider_response"),
        "{stdout}"
    );
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.ends_with("  budget  used $2.00 of $10.00"))
            .count(),
        4,
        "{stdout}"
    );
    // Tracker IDs are padded to the longest one.
    assert!(
        lines
            .iter()
            .any(|line| line.contains("  litellm-a       budget  ")),
        "{stdout}"
    );
    let details = yaait_in(home.path())
        .args(["history", "--details", "--tracker", "litellm-a"])
        .output()
        .unwrap();
    let details = String::from_utf8(details.stdout).unwrap();
    assert!(details.lines().count() > 2, "{details}");
    assert!(details.contains("  counter "), "{details}");
    let empty = yaait_in(home.path())
        .args([
            "history",
            "--since",
            "2000-01-01T00:00:00Z",
            "--until",
            "2000-01-02T00:00:00Z",
        ])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(empty.stdout).unwrap(),
        "no history recorded in this period\n"
    );
    for text in [&stdout, &details] {
        assert!(!text.contains("sk-"), "credential leaked: {text}");
    }
    let database = std::fs::read(isolated_paths(home.path()).history_file()).unwrap();
    assert!(
        !database.windows(3).any(|window| window == b"sk-"),
        "credential stored in history"
    );

    // Removing a tracker deletes its history and keeps the other's.
    let output = yaait_in(home.path())
        .args(["--format", "json", "remove", "--yes", "litellm-a"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let removed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(removed["warnings"], serde_json::json!([]));
    assert_eq!(history_rows(home.path(), "observations", "litellm-a"), 0);
    assert_eq!(history_rows(home.path(), "observations", "litellm-b"), 2);
    assert_eq!(
        history_rows(home.path(), "fetch_failures", "litellm-broken"),
        1
    );
    let response = run_history(home.path(), &[], 0);
    assert_eq!(observation_count(&response, "litellm-a"), 0);
    assert_eq!(observation_count(&response, "litellm-b"), 2);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(isolated_paths(home.path()).history_file())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[cfg(unix)]
#[test]
fn an_unwritable_history_warns_but_usage_succeeds() {
    let server = litellm_check_server();
    let home = tempfile::tempdir().unwrap();
    add_litellm_trackers(
        home.path(),
        &server,
        &[("litellm-a", "sk-active"), ("litellm-b", "sk-active")],
    );
    let history = isolated_paths(home.path()).history_file();
    std::fs::remove_file(&history).unwrap();
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", history.display()));
    }
    std::fs::create_dir(&history).unwrap();

    let response = run_usage(home.path(), &["--refresh"], 0);
    assert_eq!(response["ok"], true);
    assert_eq!(response["data"]["trackers"].as_array().unwrap().len(), 2);
    let warnings = response["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{response}");
    assert_eq!(warnings[0]["code"], "history_unavailable");
    assert!(
        !warnings[0]
            .to_string()
            .contains(&*history.to_string_lossy())
    );

    let output = yaait_in(home.path())
        .args(["usage", "--refresh"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stdout.contains("litellm-a:"), "{stdout}");
    assert!(
        stderr.contains("warning: [history_unavailable]"),
        "{stderr}"
    );

    // Without history there is nothing to project from, so no projection.
    for id in ["litellm-a", "litellm-b"] {
        let tracker = usage_entry(&response, id);
        assert!(
            tracker["metrics"][0].get("projection").is_none(),
            "{tracker}"
        );
        assert_eq!(
            tracker["assessment"]["projected_exhaustion_at"],
            Value::Null
        );
    }

    // Reading the history is the command's job, so there it is an error.
    let response = run_history(home.path(), &[], 1);
    assert_eq!(response["errors"][0]["code"], "history_unavailable");
}

#[test]
fn history_rejects_invalid_arguments() {
    for args in [
        &["--since", "7"][..],
        &["--since", "1w"],
        &["--until", "yesterday"],
        &["--limit", "0"],
        &["--limit", "-1"],
    ] {
        let output = yaait()
            .args(["--format", "json", "history"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        let response: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(response["errors"][0]["code"], "invalid_input", "{args:?}");
    }
}

#[cfg(unix)]
#[test]
fn history_until_must_not_precede_since() {
    let home = tempfile::tempdir().unwrap();
    let response = run_history(home.path(), &["--since", "1h", "--until", "2h"], 1);
    assert_eq!(response["errors"][0]["code"], "invalid_input");
    // Without trackers there is no history, and no database is created.
    let response = run_history(home.path(), &[], 0);
    assert_eq!(
        response["data"],
        serde_json::json!({"observations": [], "failures": []})
    );
    assert!(!isolated_paths(home.path()).history_file().exists());
}

#[cfg(unix)]
#[test]
fn failed_history_commands_print_only_errors() {
    let server = litellm_check_server();
    let home = tempfile::tempdir().unwrap();
    add_litellm_trackers(
        home.path(),
        &server,
        &[("litellm-a", "sk-active"), ("litellm-b", "sk-active")],
    );
    let output = yaait_in(home.path())
        .args(["history", "--tracker", "nope"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "{:?}", output.stdout);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("[tracker_not_found]"), "{stderr}");

    // A corrupt database fails history, and only warns for usage.
    let history = isolated_paths(home.path()).history_file();
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", history.display()));
    }
    std::fs::write(&history, vec![b'x'; 4096]).unwrap();
    let output = yaait_in(home.path()).arg("history").output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty(), "{:?}", output.stdout);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("[history_unavailable]"), "{stderr}");
    let response = run_history(home.path(), &[], 1);
    assert_eq!(response["data"], Value::Null);
    assert_eq!(response["errors"][0]["code"], "history_unavailable");
    let response = run_usage(home.path(), &["--refresh"], 0);
    assert_eq!(response["warnings"][0]["code"], "history_unavailable");
    assert_eq!(response["data"]["trackers"].as_array().unwrap().len(), 2);
}

#[cfg(unix)]
#[test]
fn usage_and_history_report_the_same_observation_time() {
    let server = litellm_check_server();
    let home = tempfile::tempdir().unwrap();
    add_litellm_trackers(
        home.path(),
        &server,
        &[("litellm-a", "sk-active"), ("litellm-b", "sk-active")],
    );
    let usage = run_usage(home.path(), &["--refresh"], 0);
    let history = run_history(home.path(), &["--limit", "2"], 0);
    for id in ["litellm-a", "litellm-b"] {
        let recorded = history["data"]["observations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|o| o["tracker_id"] == id)
            .unwrap();
        let from_usage: chrono::DateTime<chrono::Utc> =
            serde_json::from_value(usage_entry(&usage, id)["observed_at"].clone()).unwrap();
        let from_history: chrono::DateTime<chrono::Utc> =
            serde_json::from_value(recorded["observed_at"].clone()).unwrap();
        assert_eq!(from_usage, from_history, "{id}");
    }
}

/// Records a LiteLLM budget observation for `id` as if fetched `age` ago with
/// the tracker's current configuration.
#[cfg(unix)]
fn seed_budget_history(home: &std::path::Path, id: &str, used: f64, age: chrono::Duration) {
    use yaait::{HistoryEvent, HistoryStore, MetricKind, MetricTier, UsageMetric, UsageReport};

    let observed_at = chrono::Utc::now() - age;
    let mut attributes = serde_json::Map::new();
    attributes.insert("scope".into(), Value::String("key".into()));
    let report = UsageReport {
        observed_at,
        accepts_requests: None,
        identity: None,
        metrics: vec![UsageMetric {
            id: "budget".into(),
            label: "Key budget".into(),
            kind: MetricKind::Quota,
            tier: MetricTier::Primary,
            fallback: false,
            unit: "usd".into(),
            used: Some(used),
            remaining: Some(10.0 - used),
            limit: Some(10.0),
            value: None,
            period: None,
            resets_at: None,
            attributes,
        }],
        attributes: serde_json::Map::new(),
    };
    HistoryStore::new(isolated_paths(home).history_file())
        .record(
            &[HistoryEvent::Observation {
                tracker_id: id.parse().unwrap(),
                provider: "litellm".parse().unwrap(),
                generation: generation(home, id),
                report,
            }],
            observed_at,
        )
        .unwrap();
}

#[cfg(unix)]
#[test]
fn usage_projects_run_out_per_tracker_from_its_own_history() {
    let server = litellm_check_server();
    let home = tempfile::tempdir().unwrap();
    // Two keys of one provider with the same current spend: $2 of $10.
    add_litellm_trackers(
        home.path(),
        &server,
        &[("budget-busy", "sk-active"), ("budget-new", "sk-active")],
    );
    // Only the busy key spent a dollar in the past hour.
    seed_budget_history(home.path(), "budget-busy", 1.0, chrono::Duration::hours(1));

    for details in [false, true] {
        let mut args = vec!["--refresh"];
        if details {
            args.push("--details");
        }
        let response = run_usage(home.path(), &args, 0);
        assert_eq!(response["schema_version"], 2);

        let budget = |tracker: &Value| {
            tracker["metrics"]
                .as_array()
                .unwrap()
                .iter()
                .find(|metric| metric["id"] == "budget")
                .unwrap()
                .clone()
        };
        let busy = usage_entry(&response, "budget-busy");
        let projection = &budget(busy)["projection"];
        assert_eq!(projection["status"], "ok", "{busy}");
        // The seeded sample, the one `add` fetched, and one per earlier run.
        assert_eq!(projection["sample_count"], if details { 4 } else { 3 });
        let rate = projection["rate_per_hour"].as_f64().unwrap();
        assert!((rate - 1.0).abs() < 0.01, "{rate}");
        let observed_at: chrono::DateTime<chrono::Utc> =
            busy["observed_at"].as_str().unwrap().parse().unwrap();
        let exhausts_at: chrono::DateTime<chrono::Utc> = projection["projected_exhaustion_at"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let ahead = exhausts_at - observed_at;
        assert!(
            ahead > chrono::Duration::minutes(470) && ahead < chrono::Duration::minutes(481),
            "{ahead}"
        );
        // No reset or window length is known for this budget.
        assert_eq!(projection["exhausts_before_reset"], Value::Null);
        assert_eq!(projection["window_started_at"], Value::Null);
        assert_eq!(projection["pace"], Value::Null);
        assert_eq!(
            busy["assessment"]["projected_exhaustion_at"],
            projection["projected_exhaustion_at"]
        );
        assert_eq!(busy["assessment"]["exhausts_before_reset"], Value::Null);
        // A projection never changes the status.
        assert_eq!(busy["assessment"]["status"], "available");

        // The new key has only the report `add` fetched moments ago.
        let new = usage_entry(&response, "budget-new");
        let projection = &budget(new)["projection"];
        assert_eq!(
            *projection,
            serde_json::json!({
                "status": "insufficient_data",
                "sample_count": if details { 3 } else { 2 },
                "sampled_from": projection["sampled_from"],
                "rate_per_hour": null,
                "projected_exhaustion_at": null,
                "exhausts_before_reset": null,
                "window_started_at": null,
                "pace": null
            })
        );
        assert_eq!(new["assessment"]["projected_exhaustion_at"], Value::Null);
        // Counters are never projected.
        if details {
            let spend = new["metrics"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["id"] == "spend");
            assert!(spend.unwrap().get("projection").is_none());
        }
    }

    let human = |details: bool| {
        let mut command = yaait_in(home.path());
        command.args(["usage", "--refresh"]);
        if details {
            command.arg("--details");
        }
        let output = command.output().unwrap();
        assert_eq!(output.status.code(), Some(0));
        assert!(output.stderr.is_empty());
        String::from_utf8(output.stdout).unwrap()
    };
    let summary = human(false);
    assert!(
        summary.contains("budget-busy:\n    used: $2.00 of $10.00 (20.0%)\n    runs out in ~8 hours at current rate\n"),
        "{summary}"
    );
    assert!(!summary.contains("insufficient"), "{summary}");
    let details = human(true);
    assert!(
        details.contains("runs out in ~8 hours at current rate"),
        "{details}"
    );
    // Each run adds a sample, but they are all minutes apart.
    assert!(
        details.contains("projection: insufficient data (5 samples)"),
        "{details}"
    );
}

/// On macOS, data in the former `~/Library/Application Support/yaait` moves to
/// `$XDG_DATA_HOME/yaait` on the first run, and later runs say nothing.
#[cfg(target_os = "macos")]
#[test]
fn macos_moves_data_from_application_support_to_xdg_data_home() {
    let home = tempfile::tempdir().unwrap();
    let legacy = home.path().join("Library/Application Support/yaait");
    // Data as an earlier yaait stored it.
    let tracker = legacy.join("trackers/work");
    std::fs::create_dir_all(&tracker).unwrap();
    std::fs::write(legacy.join("history.sqlite3"), b"").unwrap();
    let xdg = home.path().join("xdg-data");

    let first = yaait_in(home.path())
        .env("XDG_DATA_HOME", &xdg)
        .args(["--format", "json", "debug"])
        .output()
        .unwrap();
    assert!(first.status.success());
    let json: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(json["warnings"][0]["code"], "data_migrated");
    assert_eq!(
        json["data"]["app_dir"],
        xdg.join("yaait").display().to_string()
    );
    assert!(!legacy.exists());
    assert!(xdg.join("yaait/trackers/work").is_dir());
    assert!(xdg.join("yaait/history.sqlite3").is_file());

    let second = yaait_in(home.path())
        .env("XDG_DATA_HOME", &xdg)
        .args(["--format", "json", "debug"])
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(json["warnings"], serde_json::json!([]));

    // Human output reports the move on stderr only.
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join("history.sqlite3"), b"").unwrap();
    let human = yaait_in(home.path())
        .env("XDG_DATA_HOME", &xdg)
        .arg("debug")
        .output()
        .unwrap();
    let stderr = String::from_utf8(human.stderr).unwrap();
    assert!(stderr.contains("legacy_data_ignored"), "{stderr}");
    assert!(!String::from_utf8(human.stdout).unwrap().contains("legacy"));
}

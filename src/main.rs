use std::{
    io::{self, IsTerminal, Read, Write},
    process::ExitCode,
    str::FromStr,
    sync::Arc,
};

use clap::{Args, Parser, Subcommand, ValueEnum, error::ErrorKind};
use dialoguer::Select;
use serde::Serialize;
use serde_json::{Map, Value};
use yaait::{
    AddRequest, App, AppPaths, CheckCriteria, CheckMode, FileRegistry, HistoryRequest,
    ProviderDescriptor, ProviderId, SetupFieldKind, SetupInput, TimeBound, TrackerError, TrackerId,
    UsageOptions,
    application::{RemovedData, ServiceResult},
    presentation::{Envelope, human},
    providers::{
        ClaudeCodeProvider, CodexProvider, DeepSeekProvider, GitHubCopilotProvider, KimiProvider,
        LiteLlmProvider, OpenRouterProvider,
    },
};

#[derive(Parser)]
#[command(
    name = "yaait",
    version,
    about = "Track AI usage and remaining budgets across providers and subscriptions",
    after_help = "Getting started:\n  1. Discover providers:     yaait providers list\n  2. Inspect setup fields:   yaait providers describe github-copilot\n  3. Add a subscription:     yaait add --provider github-copilot copilot-personal\n  4. Check remaining usage:  yaait usage\n\nEach tracker represents one subscription or API account. Add another tracker\nwith a different ID for a work subscription or another account, even for the\nsame provider. Interactive setup prompts for the provider's credentials.\nFor automated setup, pass --input - to read a JSON object from stdin; use\nproviders describe <PROVIDER_ID> to discover the required fields.\n\nReporting:\n  yaait usage --tracker copilot-personal  Report one tracker\n  yaait usage --refresh                  Fetch fresh usage instead of cached data\n  yaait usage --max-age 30s              Accept cached usage up to 30 seconds old\n  yaait usage --details                  Include all available metrics\n  yaait --format json usage --details    Detailed structured output for agents\n\nChecking budgets (exit 0 = pass, 3 = fail, 1 = error):\n  yaait check                            Every enabled tracker has budget left\n  yaait check --tracker claude-work --min-remaining 20%\n  yaait check --any                      At least one tracker has budget left\n\nHistory of fetched usage:\n  yaait history                          The past 7 days, newest first\n  yaait history --tracker claude-work --since 24h\n\nRun yaait <COMMAND> --help for command options, or yaait providers --help\nfor provider discovery commands."
)]
struct Cli {
    /// Output format for command results
    #[arg(long, global = true, value_enum, default_value_t = OutputFormat::Human)]
    format: OutputFormat,
    /// Shortcut for --format human
    #[arg(long, global = true, conflicts_with = "format")]
    human: bool,
    /// Pretty-print JSON output
    #[arg(long, global = true)]
    pretty: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
enum OutputFormat {
    Json,
    Human,
}

#[derive(Subcommand)]
enum Command {
    /// Discover supported providers and their setup requirements
    Providers(ProvidersArgs),
    /// Onboard a subscription or API account as a new named tracker
    Add(AddArgs),
    /// List configured trackers
    List,
    /// Show a tracker's configuration without credentials
    Show { tracker_id: String },
    /// Update an existing tracker's settings and credentials
    Setup(SetupArgs),
    /// Include a tracker in default usage reports
    Enable { tracker_id: String },
    /// Exclude a tracker from default usage reports
    Disable { tracker_id: String },
    /// Remove a tracker and its stored data
    Remove(RemoveArgs),
    /// Report remaining budgets for enabled trackers
    Usage(UsageArgs),
    /// Pass or fail depending on whether trackers have budget left
    #[command(
        after_help = "Exit status: 0 when the check passes and 3 when it fails, also when a tracker\nfailed to report but its result could not change the outcome. 1 on errors,\nincluding when a tracker that failed to report could have changed the\noutcome.\n\nA tracker passes when its assessment is available or low and, with\n--min-remaining, its remaining ratio is at least the threshold. Exhausted\ntrackers fail. Unknown trackers fail unless --allow-unknown is given. With\n--min-remaining, trackers without a ratio, such as balances, fail unless\n--allow-unknown is given.\n\n--min-remaining takes a percentage such as 20%, the recommended form, or a\nbare number read as a fraction: 0.2 is 20% and 1 is 100%.\n\nExamples:\n  yaait check --tracker claude-work --min-remaining 20%\n  yaait check --tracker copilot-personal --tracker copilot-work --any\n  yaait --format json check --min-remaining 10%"
    )]
    Check(CheckArgs),
    /// Show recorded usage history, newest first
    #[command(
        after_help = "Every report fetched from a provider is recorded, and every failed fetch with\nits error code. Cached reports are not recorded again. yaait remove deletes a\ntracker's history. The database is history.sqlite3 in the data directory\nshown by yaait debug.\n\n--since and --until take a duration before now, such as 30m, 24h, or 7d, or an\nRFC 3339 timestamp such as 2026-12-01T00:00:00Z.\n\nExamples:\n  yaait history --tracker claude-work --since 24h\n  yaait history --metric five-hour --details\n  yaait --format json history --since 2026-12-01T00:00:00Z --limit 100"
    )]
    History(HistoryArgs),
    /// Update yaait to the latest stable release or a specific version
    Update(UpdateArgs),
    /// Show application data and cache directories and the history file
    Debug,
}

#[derive(Args)]
struct UpdateArgs {
    /// Install this release version, including older versions (e.g. 0.2.4)
    #[arg(long)]
    version: Option<String>,
    /// Check the target version without changing the installation
    #[arg(long)]
    check: bool,
}

#[derive(Serialize)]
struct DebugData {
    app_dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
    history_file: std::path::PathBuf,
}

#[derive(Args)]
struct ProvidersArgs {
    #[command(subcommand)]
    command: ProvidersCommand,
}

#[derive(Subcommand)]
enum ProvidersCommand {
    /// List supported providers and their IDs
    List,
    /// Show provider information and required setup fields
    Describe { provider_id: String },
}

#[derive(Args)]
struct AddArgs {
    /// Provider ID from `yaait providers list`
    #[arg(long)]
    provider: String,
    /// Display name for this subscription or account
    #[arg(long)]
    name: Option<String>,
    /// Optional description to distinguish this tracker
    #[arg(long)]
    description: Option<String>,
    /// Read provider setup as a JSON object from stdin with --input -
    #[arg(long)]
    input: Option<String>,
    /// Unique tracker ID, such as deepseek-personal or deepseek-work
    tracker_id: String,
}

#[derive(Args)]
struct SetupArgs {
    /// Read provider setup as a JSON object from stdin with --input -
    #[arg(long)]
    input: Option<String>,
    /// ID of the tracker to reconfigure
    tracker_id: String,
}

#[derive(Args)]
struct RemoveArgs {
    /// Skip confirmation, required when stdin is not a terminal
    #[arg(long)]
    yes: bool,
    tracker_id: String,
}

#[derive(Args)]
struct UsageArgs {
    /// Report a specific tracker; repeat to select multiple trackers
    #[arg(long = "tracker")]
    trackers: Vec<String>,
    /// Include every available metric instead of only primary budget metrics
    #[arg(long, conflicts_with = "primary")]
    details: bool,
    /// Show only primary budget metrics
    #[arg(long, conflicts_with = "details")]
    primary: bool,
    /// Bypass cached usage reports and query every selected tracker; the
    /// same as --max-age 0
    #[arg(long, conflicts_with = "max_age")]
    refresh: bool,
    /// Serve cached reports up to this old, such as 30s, 5m, or 1h, and fetch
    /// the rest; 0 always fetches [default: 5m]
    #[arg(long, value_name = "DURATION", value_parser = yaait::parse_max_age)]
    max_age: Option<chrono::Duration>,
}

#[derive(Args)]
struct CheckArgs {
    /// Check a specific tracker; repeat to select multiple trackers
    #[arg(long = "tracker")]
    trackers: Vec<String>,
    /// Smallest remaining share to pass: a percentage such as 20% (recommended),
    /// or a bare number read as a fraction, so 0.2 is 20% and 1 is 100%
    #[arg(long, value_name = "VALUE", value_parser = yaait::parse_min_remaining)]
    min_remaining: Option<f64>,
    /// Pass when at least one selected tracker passes instead of all
    #[arg(long)]
    any: bool,
    /// Let trackers whose budget is unknown pass, and with --min-remaining,
    /// trackers with no ratio to compare, such as balances
    #[arg(long)]
    allow_unknown: bool,
    /// Bypass cached usage reports and query every selected tracker; the
    /// same as --max-age 0
    #[arg(long, conflicts_with = "max_age")]
    refresh: bool,
    /// Serve cached reports up to this old, such as 30s, 5m, or 1h, and fetch
    /// the rest; 0 always fetches [default: 5m]
    #[arg(long, value_name = "DURATION", value_parser = yaait::parse_max_age)]
    max_age: Option<chrono::Duration>,
}

#[derive(Args)]
struct HistoryArgs {
    /// Show a specific tracker's history; repeat to select multiple trackers
    #[arg(long = "tracker")]
    trackers: Vec<String>,
    /// Show only this metric, such as five-hour; repeat to select multiple
    /// metrics. Named metrics are shown even when they are not primary
    #[arg(long = "metric", value_name = "METRIC_ID")]
    metrics: Vec<String>,
    /// Oldest entries to show: a duration before now, such as 30m, 24h, or
    /// 7d, or an RFC 3339 timestamp [default: 7 days before --until]
    #[arg(long, value_name = "WHEN", value_parser = yaait::parse_time_bound)]
    since: Option<TimeBound>,
    /// Newest entries to show, in the same form as --since [default: now]
    #[arg(long, value_name = "WHEN", value_parser = yaait::parse_time_bound)]
    until: Option<TimeBound>,
    /// Most observations to show, and separately the most failed fetches
    #[arg(long, value_name = "N", default_value_t = yaait::DEFAULT_HISTORY_LIMIT, value_parser = parse_limit)]
    limit: usize,
    /// Include every metric instead of only primary budget metrics
    #[arg(long)]
    details: bool,
}

fn parse_limit(raw: &str) -> Result<usize, String> {
    raw.parse::<usize>()
        .ok()
        .filter(|limit| (1..=1_000_000).contains(limit))
        .ok_or_else(|| "use a whole number from 1 to 1000000".to_owned())
}

#[tokio::main]
async fn main() -> ExitCode {
    let mut args: Vec<_> = std::env::args_os().collect();
    if args.len() == 1 {
        args.push("--help".into());
    }
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) =>
        {
            let _ = error.print();
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            let raw = error.to_string();
            let message = raw
                .split("\nUsage:")
                .next()
                .unwrap_or("invalid arguments")
                .trim();
            let message = message.strip_prefix("error: ").unwrap_or(message);
            let message = message.split_whitespace().collect::<Vec<_>>().join(" ");
            let envelope = Envelope::failure("cli", TrackerError::invalid(message));
            return emit(
                &envelope,
                requested_format(),
                false,
                human::Options::default(),
            );
        }
    };
    let format = if cli.human {
        OutputFormat::Human
    } else {
        cli.format
    };
    let pretty = cli.pretty;
    let command_name = canonical_name(&cli.command);
    let options = human::Options {
        details: matches!(&cli.command, Command::Usage(args) if args.details)
            || matches!(&cli.command, Command::History(args) if args.details),
    };
    let mut path_warnings = Vec::new();
    let result = run(cli, &mut path_warnings).await;
    let mut envelope = match result {
        Ok(envelope) => envelope,
        Err(error) => Envelope::failure(command_name, error),
    };
    // Notes about where the data directory is come first.
    path_warnings.append(&mut envelope.warnings);
    envelope.warnings = path_warnings;
    emit(&envelope, format, pretty, options)
}

async fn run(cli: Cli, path_warnings: &mut Vec<TrackerError>) -> Result<Envelope, TrackerError> {
    let human = cli.human || matches!(cli.format, OutputFormat::Human);
    if let Command::Update(args) = &cli.command {
        let (data, warnings) =
            yaait::infrastructure::update::update(args.version.as_deref(), args.check).await?;
        return Ok(Envelope::success("update", data, warnings));
    }
    let (paths, warnings) = AppPaths::discover_with_warnings()?;
    *path_warnings = warnings;
    if matches!(&cli.command, Command::Debug) {
        return Ok(Envelope::success(
            "debug",
            DebugData {
                history_file: paths.history_file(),
                app_dir: paths.data_root,
                cache_dir: paths.cache_root,
            },
            Vec::new(),
        ));
    }

    let registry = FileRegistry::new(paths);
    let mut app = App::new(registry)?;
    app.register_provider(Arc::new(GitHubCopilotProvider::default()));
    app.register_provider(Arc::new(LiteLlmProvider::default()));
    app.register_provider(Arc::new(DeepSeekProvider::default()));
    app.register_provider(Arc::new(KimiProvider::default()));
    app.register_provider(Arc::new(OpenRouterProvider::default()));
    app.register_provider(Arc::new(CodexProvider::default()));
    app.register_provider(Arc::new(ClaudeCodeProvider::default()));

    match cli.command {
        Command::Providers(args) => match args.command {
            ProvidersCommand::List => Ok(envelope("providers.list", app.providers())),
            ProvidersCommand::Describe { provider_id } => {
                let id = ProviderId::from_str(&provider_id)?;
                Ok(envelope("providers.describe", app.describe_provider(&id)?))
            }
        },
        Command::Add(args) => {
            let id = TrackerId::from_str(&args.tracker_id)?;
            let provider_id = ProviderId::from_str(&args.provider)?;
            let descriptor = app.describe_provider(&provider_id)?.data.provider;
            let input = complete_input(&descriptor, read_input(args.input)?)?;
            if human {
                eprintln!("Validating credentials...");
            }
            Ok(envelope(
                "add",
                app.add(AddRequest {
                    id,
                    provider: provider_id,
                    name: args.name,
                    description: args.description,
                    input,
                })
                .await?,
            ))
        }
        Command::List => Ok(envelope("list", app.list()?)),
        Command::Show { tracker_id } => {
            let id = TrackerId::from_str(&tracker_id)?;
            Ok(envelope("show", app.show(&id)?))
        }
        Command::Setup(args) => {
            let id = TrackerId::from_str(&args.tracker_id)?;
            let detail = app.show(&id)?.data.tracker;
            let descriptor = app
                .describe_provider(&detail.summary.provider)?
                .data
                .provider;
            let input = complete_input(&descriptor, read_input(args.input)?)?;
            if human {
                eprintln!("Validating credentials...");
            }
            Ok(envelope("setup", app.setup(&id, input).await?))
        }
        Command::Enable { tracker_id } => {
            let id = TrackerId::from_str(&tracker_id)?;
            Ok(envelope("enable", app.set_enabled(&id, true)?))
        }
        Command::Disable { tracker_id } => {
            let id = TrackerId::from_str(&tracker_id)?;
            Ok(envelope("disable", app.set_enabled(&id, false)?))
        }
        Command::Remove(args) => {
            let id = TrackerId::from_str(&args.tracker_id)?;
            if !args.yes {
                if !io::stdin().is_terminal() {
                    return Err(TrackerError::invalid(
                        "remove requires --yes when input is not a terminal",
                    ));
                }
                eprint!("Remove tracker {id}? [y/N] ");
                io::stderr().flush().ok();
                let mut answer = String::new();
                io::stdin()
                    .read_line(&mut answer)
                    .map_err(|_| TrackerError::invalid("could not read confirmation"))?;
                if !matches!(answer.trim(), "y" | "Y" | "yes" | "YES") {
                    return Ok(Envelope::success(
                        "remove",
                        RemovedData { removed: None },
                        Vec::new(),
                    ));
                }
            }
            Ok(envelope("remove", app.remove(&id)?))
        }
        Command::Usage(args) => {
            let filters = args
                .trackers
                .iter()
                .map(|value| TrackerId::from_str(value))
                .collect::<Result<Vec<_>, _>>()?;
            let result = app
                .usage(
                    &filters,
                    UsageOptions {
                        details: args.details,
                        max_age: max_age(args.refresh, args.max_age),
                    },
                )
                .await?;
            Ok(Envelope::usage(result.data, result.warnings, result.errors))
        }
        Command::Check(args) => {
            let filters = args
                .trackers
                .iter()
                .map(|value| TrackerId::from_str(value))
                .collect::<Result<Vec<_>, _>>()?;
            let result = app
                .check(
                    &filters,
                    max_age(args.refresh, args.max_age),
                    CheckCriteria {
                        mode: if args.any {
                            CheckMode::Any
                        } else {
                            CheckMode::All
                        },
                        min_remaining: args.min_remaining,
                        allow_unknown: args.allow_unknown,
                    },
                )
                .await?;
            Ok(Envelope::check(result.data, result.warnings, result.errors))
        }
        Command::History(args) => {
            let trackers = args
                .trackers
                .iter()
                .map(|value| TrackerId::from_str(value))
                .collect::<Result<Vec<_>, _>>()?;
            let result = app.history(HistoryRequest {
                trackers,
                metrics: args.metrics,
                details: args.details,
                since: args.since,
                until: args.until,
                limit: args.limit,
            })?;
            Ok(envelope("history", result))
        }
        Command::Update(_) => unreachable!("update returns before application initialization"),
        Command::Debug => unreachable!("debug returns before application initialization"),
    }
}

fn max_age(refresh: bool, max_age: Option<chrono::Duration>) -> chrono::Duration {
    if refresh {
        chrono::Duration::zero()
    } else {
        max_age.unwrap_or(yaait::DEFAULT_CACHE_TTL)
    }
}

fn envelope<T: serde::Serialize>(command: &str, result: ServiceResult<T>) -> Envelope {
    Envelope::success(command, result.data, result.warnings)
}

fn read_input(argument: Option<String>) -> Result<SetupInput, TrackerError> {
    let Some(argument) = argument else {
        return Ok(Map::new());
    };
    if argument != "-" {
        return Err(TrackerError::invalid(
            "--input accepts only '-' (JSON from stdin)",
        ));
    }
    let mut raw = String::new();
    io::stdin()
        .read_to_string(&mut raw)
        .map_err(|_| TrackerError::invalid("could not read setup JSON from stdin"))?;
    let value: Value = serde_json::from_str(&raw)
        .map_err(|_| TrackerError::invalid("setup input must be valid JSON"))?;
    value
        .as_object()
        .cloned()
        .ok_or_else(|| TrackerError::invalid("setup input must be one JSON object"))
}

fn complete_input(
    descriptor: &ProviderDescriptor,
    mut input: SetupInput,
) -> Result<SetupInput, TrackerError> {
    if !io::stdin().is_terminal() {
        return Ok(input);
    }
    if descriptor.id.as_str() == "github-copilot" && !input.contains_key("enterprise_url") {
        let selection = Select::new()
            .with_prompt("Select GitHub deployment type")
            .items(["GitHub.com", "GitHub Enterprise"])
            .default(0)
            .interact()
            .map_err(|_| TrackerError::invalid("could not read GitHub deployment type"))?;
        match GitHubHost::from_selection(selection)? {
            GitHubHost::Public => {}
            GitHubHost::Enterprise => {
                eprint!(
                    "Enter your GitHub Enterprise URL or domain (company.ghe.com or https://company.ghe.com): "
                );
                io::stderr().flush().ok();
                let mut enterprise_url = String::new();
                io::stdin()
                    .read_line(&mut enterprise_url)
                    .map_err(|_| TrackerError::invalid("could not read setup input"))?;
                input.insert(
                    "enterprise_url".into(),
                    Value::String(enterprise_url.trim().to_owned()),
                );
            }
        }
    }
    let selected_credential = if !input.contains_key("token")
        && !input.contains_key("credential_file")
    {
        match descriptor.id.as_str() {
            "codex" => {
                let selection = Select::new()
                    .with_prompt("Select Codex credential source")
                    .items(["Codex auth.json file", "Subscription access token"])
                    .default(0)
                    .interact()
                    .map_err(|_| TrackerError::invalid("could not read Codex credential source"))?;
                Some(codex_credential_field(selection)?)
            }
            "claude-code" => {
                let selection = Select::new()
                    .with_prompt("Select Claude Code credential source")
                    .items([
                        "Claude Code .credentials.json file",
                        "Subscription access token",
                    ])
                    .default(0)
                    .interact()
                    .map_err(|_| {
                        TrackerError::invalid("could not read Claude Code credential source")
                    })?;
                Some(claude_credential_field(selection)?)
            }
            _ => None,
        }
    } else {
        None
    };
    let missing_fields = descriptor
        .setup
        .fields
        .iter()
        .filter(|field| {
            (field.required || selected_credential == Some(field.key.as_str()))
                && !input.contains_key(&field.key)
        })
        .cloned()
        .collect::<Vec<_>>();
    for field in missing_fields {
        let raw = if field.kind == SetupFieldKind::Secret {
            rpassword::prompt_password(format!("{}: ", field.label))
                .map_err(|_| TrackerError::invalid("could not read setup input"))?
        } else {
            let suggested = match (descriptor.id.as_str(), field.key.as_str()) {
                ("codex", "credential_file") => CodexProvider::discover_credential_file(),
                ("claude-code", "credential_file") => {
                    ClaudeCodeProvider::discover_credential_file()
                }
                _ => None,
            };
            if let Some(path) = &suggested {
                eprint!(
                    "{} [{}] (Enter to use, or enter another subscription's path): ",
                    field.label,
                    path.display()
                );
            } else {
                eprint!("{}: ", field.label);
            }
            io::stderr().flush().ok();
            let mut value = String::new();
            io::stdin()
                .read_line(&mut value)
                .map_err(|_| TrackerError::invalid("could not read setup input"))?;
            if value.trim().is_empty()
                && let Some(path) = suggested
            {
                path.to_str()
                    .ok_or_else(|| TrackerError::invalid("credential path is not valid UTF-8"))?
                    .to_owned()
            } else {
                value.trim_end().to_owned()
            }
        };
        let value = if field.kind == SetupFieldKind::Boolean {
            Value::Bool(raw.parse::<bool>().map_err(|_| {
                TrackerError::invalid("boolean setup input must be 'true' or 'false'")
                    .detail("field", field.key.clone())
            })?)
        } else {
            Value::String(raw)
        };
        input.insert(field.key.clone(), value);
    }
    if descriptor.id.as_str() == "codex"
        && input.contains_key("token")
        && !input.contains_key("account_id")
    {
        eprint!("ChatGPT account/workspace ID (optional, press Enter to skip): ");
        io::stderr().flush().ok();
        let mut account = String::new();
        io::stdin()
            .read_line(&mut account)
            .map_err(|_| TrackerError::invalid("could not read setup input"))?;
        if !account.trim().is_empty() {
            input.insert(
                "account_id".into(),
                Value::String(account.trim().to_owned()),
            );
        }
    }
    Ok(input)
}

fn codex_credential_field(selection: usize) -> Result<&'static str, TrackerError> {
    match selection {
        0 => Ok("credential_file"),
        1 => Ok("token"),
        _ => Err(TrackerError::invalid("invalid Codex credential source")),
    }
}

fn claude_credential_field(selection: usize) -> Result<&'static str, TrackerError> {
    match selection {
        0 => Ok("credential_file"),
        1 => Ok("token"),
        _ => Err(TrackerError::invalid(
            "invalid Claude Code credential source",
        )),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum GitHubHost {
    Public,
    Enterprise,
}

impl GitHubHost {
    fn from_selection(selection: usize) -> Result<Self, TrackerError> {
        match selection {
            0 => Ok(Self::Public),
            1 => Ok(Self::Enterprise),
            _ => Err(TrackerError::invalid(
                "invalid GitHub deployment type selection",
            )),
        }
    }
}

fn canonical_name(command: &Command) -> &'static str {
    match command {
        Command::Providers(ProvidersArgs {
            command: ProvidersCommand::List,
        }) => "providers.list",
        Command::Providers(ProvidersArgs {
            command: ProvidersCommand::Describe { .. },
        }) => "providers.describe",
        Command::Add(_) => "add",
        Command::List => "list",
        Command::Show { .. } => "show",
        Command::Setup(_) => "setup",
        Command::Enable { .. } => "enable",
        Command::Disable { .. } => "disable",
        Command::Remove(_) => "remove",
        Command::Usage(_) => "usage",
        Command::Check(_) => "check",
        Command::History(_) => "history",
        Command::Update(_) => "update",
        Command::Debug => "debug",
    }
}

fn requested_format() -> OutputFormat {
    let args: Vec<String> = std::env::args().collect();
    let mut format = OutputFormat::Human;
    for (index, arg) in args.iter().enumerate() {
        if arg == "--format" {
            match args.get(index + 1).map(String::as_str) {
                Some("human") => format = OutputFormat::Human,
                Some("json") => format = OutputFormat::Json,
                _ => {}
            }
        } else if arg == "--format=human" {
            format = OutputFormat::Human;
        } else if arg == "--format=json" {
            format = OutputFormat::Json;
        } else if arg == "--human" {
            format = OutputFormat::Human;
        }
    }
    format
}

fn emit(
    envelope: &Envelope,
    format: OutputFormat,
    pretty: bool,
    options: human::Options,
) -> ExitCode {
    match format {
        OutputFormat::Json => {
            let output = if pretty {
                serde_json::to_string_pretty(envelope)
            } else {
                serde_json::to_string(envelope)
            };
            match output {
                Ok(output) => println!("{output}"),
                Err(_) => println!(
                    "{{\"schema_version\":2,\"command\":\"cli\",\"ok\":false,\"partial\":false,\"data\":null,\"warnings\":[],\"errors\":[{{\"code\":\"storage_error\",\"message\":\"could not serialize response\"}}]}}"
                ),
            }
        }
        OutputFormat::Human => {
            let rendered = human::render_with(envelope, options);
            if !rendered.stdout.is_empty() {
                println!("{}", rendered.stdout);
            }
            if !rendered.stderr.is_empty() {
                eprintln!("{}", rendered.stderr);
            }
        }
    }
    ExitCode::from(envelope.exit_code())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_source_selection_prompts_for_one_credential() {
        assert_eq!(codex_credential_field(0).unwrap(), "credential_file");
        assert_eq!(codex_credential_field(1).unwrap(), "token");
        assert!(codex_credential_field(2).is_err());
    }

    #[test]
    fn claude_source_selection_prompts_for_one_credential() {
        assert_eq!(claude_credential_field(0).unwrap(), "credential_file");
        assert_eq!(claude_credential_field(1).unwrap(), "token");
        assert!(claude_credential_field(2).is_err());
    }

    #[test]
    fn maps_interactive_github_deployment_choices() {
        assert_eq!(GitHubHost::from_selection(0).unwrap(), GitHubHost::Public);
        assert_eq!(
            GitHubHost::from_selection(1).unwrap(),
            GitHubHost::Enterprise
        );
        assert!(GitHubHost::from_selection(2).is_err());
    }
}

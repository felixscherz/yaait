# Usage

List providers, add a named tracker, and check usage:

```sh
yaait providers list
yaait add --provider github-copilot copilot-personal
yaait usage
```

Setup prompts for credentials. Add another subscription with a different
tracker ID, even if it uses the same provider:

```sh
yaait add --provider github-copilot copilot-work
```

See the [provider guides](index.md#supported-providers) for setup details.
`yaait providers describe <PROVIDER_ID>` lists the setup fields, and
`yaait <COMMAND> --help` lists command options.

## Reports

```sh
yaait usage                             # Human summary, the default
yaait usage --details                   # All metrics
yaait --format json usage --details     # Structured report with all metrics
yaait usage --tracker copilot-work      # One subscription
yaait usage --refresh                   # Fetch fresh data
yaait usage --max-age 30s               # Accept cached data up to 30 seconds old
```

The default view shows primary budgets and reset times when available. Low and
exhausted trackers are flagged next to their ID:

```text
copilot-personal:
    used: 5,647 of 10,000 requests (56.5%)
    resets_at: 2026-10-01 00:00:00Z (in 15 days, 14 hours)
copilot-work (exhausted until 2026-10-01 00:00:00Z, in 15 days, 14 hours):
    used: 300 of 300 requests (100.0%)
    resets_at: 2026-10-01 00:00:00Z (in 15 days, 14 hours)
litellm-work (low, 12% left):
    used: $35.20 of $40.00 (88.0%)
```

Unknown budgets stay unknown. See [Data freshness](#data-freshness) for how
long reports are cached and what happens when a fetch fails.

JSON output is one schema-versioned document. Human output goes to stdout;
warnings and errors go to stderr. Exit statuses are `0` for success, `1` for
failure, and `2` for partial usage results. `yaait check` also uses `3`; see
[Checking budgets](#checking-budgets).

## Data freshness

Each tracker caches its last report. By default, a report up to five minutes
old is served from the cache instead of fetching it again. `--max-age` sets
that limit for `usage` and `check`:

```sh
yaait usage --max-age 30s     # Fetch reports older than 30 seconds
yaait usage --max-age 1h      # Accept reports up to an hour old
yaait usage --max-age 0       # Always fetch, the same as --refresh
```

`--max-age` takes a whole number followed by `s`, `m`, or `h`, or `0`.
`--refresh` and `--max-age` can't be combined.

A report served from the cache doesn't load the tracker's credentials, so a
missing or broken credential only shows up once the report is fetched again.
Reports cached before `setup`, `enable`, or `disable` changed a tracker aren't
used afterwards; `setup` caches the report it fetched while checking the new
credentials. A cached report observed more than a minute in the future, for
example after the system clock was set back, isn't used either.

Every tracker report in the JSON output says how fresh it is:

```json
"observed_at": "2026-09-15T09:12:00Z",
"cached": true,
"age_seconds": 125,
"stale": false
```

- `observed_at` is when the provider was queried, also for cached reports.
- `cached` is `true` when the report was served from the cache rather than
  fetched for this response.
- `age_seconds` is the time since `observed_at` in whole seconds, rounded down.
- `stale` is `true` when the fetch failed and the report is the last one that
  succeeded, as described below.

When a fetch fails, `usage` still includes the tracker's last cached report if
it was observed in the past 24 hours, with `"stale": true` and `"cached":
true`. The fetch error is still reported in `errors` for that tracker, so the
response is partial and exits `2`. Older reports aren't used, and a failed
fetch, including one whose response yaait rejects as invalid, never replaces or
deletes the cached report. `check` never relies on a stale report: the tracker
fails with reason `error`.

The default human view flags stale reports next to the tracker ID, after any
low or exhausted status. `--details` also shows when each report was observed
and whether it was fetched, cached, or stale:

```text
copilot-personal:
    observed: 2026-09-15 09:10:00Z (cached, 2 minutes ago)
    used: 5,647 of 10,000 requests (56.5%)
    resets_at: 2026-10-01 00:00:00Z (in 15 days, 14 hours)
copilot-work (stale, observed 3 hours ago):
    observed: 2026-09-15 06:12:00Z (stale, 3 hours ago)
    used: 120 of 300 requests (40.0%)
    resets_at: 2026-10-01 00:00:00Z (in 15 days, 17 hours)
```

The default view leaves out the `observed:` lines. The fetch error is printed
on stderr.

## Assessment

Every tracker report includes an `assessment` that says whether the tracker can
take more requests. It is the same in the primary and detailed views. Trackers
that fail to report have no assessment; their error is reported instead.

```json
"assessment": {
  "status": "exhausted",
  "limiting_metric": "five-hour",
  "remaining_ratio": 0.0,
  "available_again_at": "2026-10-01T05:00:00Z",
  "low_threshold": 0.2
}
```

- `status` is `available`, `low`, `exhausted`, or `unknown`.
- `limiting_metric` is the ID of the metric that decides the status.
- `remaining_ratio` is the share of that metric's limit that is left, from 0
  to 1 and rounded to four decimal places, so trackers with different units can
  be compared. It is `null` when the
  metric has no limit, such as an account balance.
- `available_again_at` is the reset time of the metric that blocks an exhausted
  tracker. It is `null` for other statuses, and when the reset time is unknown,
  for example for an empty balance or a LiteLLM budget without a reset date.
- `low_threshold` is the ratio below which a tracker is `low`.
- `projected_exhaustion_at` is the earliest time any counted metric is
  projected to run out. Balances count together, as for `status`: they run
  out when the last positive balance does, and an empty balance next to a
  positive one doesn't count. If a positive balance has no run-out time, the
  balances have none.
- `exhausts_before_reset` is `true` when any counted quota is projected to run
  out before it resets, `false` when every counted quota is known to last until
  its reset, and `null` otherwise.

Both come from [projections](#projections). They never change `status`, and
`check` ignores them.

The rules:

- Only primary metrics count. Detail metrics, such as per-model windows, and
  metrics marked `"fallback": true`, such as Claude Code extra usage or Codex
  credits, never decide the status.
- A quota counts when its remaining amount is known, either reported or
  derived as limit minus used. Its ratio is remaining divided by limit. A quota
  with zero remaining is exhausted, even without a known limit.
- Balances count together: they are exhausted only when every balance is zero
  or less. A positive balance makes a tracker `available` with a `null` ratio.
  Balances have no limit, so a balance alone never makes a tracker `low`.
- Spend counters, quotas whose remaining amount is unknown, and quotas the
  provider marks `unlimited` do not count.
- If any counted metric is exhausted, the tracker is `exhausted`. It is
  available again when the last of those metrics resets; if any of them has no
  known reset, `available_again_at` is `null`.
- If the provider reports that the account cannot take requests, such as
  DeepSeek's `is_available: false`, the tracker is `exhausted` with a `null`
  `available_again_at`. `limiting_metric` is `null` unless a counted metric is
  exhausted too.
- Otherwise the counted quota with the lowest ratio is the limiting metric. The
  tracker is `low` when that ratio, before rounding, is below `low_threshold`
  (0.2), else `available`. A tracker with only positive balances is
  `available`.
- If no metric counts, the status is `unknown`. A metric with unknown budget
  is skipped rather than treated as available, so the status rests on the
  primary metrics whose budget is known. When none is known, the tracker is
  `unknown`.

## Checking budgets

`yaait check` answers one question with its exit status: do the selected
trackers have budget left? Scripts and hooks can use it without parsing JSON.

```sh
yaait check                                            # Every enabled tracker
yaait check --tracker claude-work --min-remaining 20%  # One tracker, 20% left
yaait check --tracker copilot-personal --tracker copilot-work --any
yaait --format json check --min-remaining 10%
```

It collects usage like `yaait usage`, including the five-minute cache, so
`--refresh` fetches fresh data and `--max-age` sets how old a cached report may
be. See [Data freshness](#data-freshness).

A tracker passes when its [assessment](#assessment) is `available` or `low`.
Other trackers fail with a reason:

| Reason | Meaning |
| --- | --- |
| `exhausted` | The tracker has no budget left. |
| `unknown` | The budget is unknown. Pass `--allow-unknown` to let these trackers pass. |
| `below_threshold` | `remaining_ratio` is below `--min-remaining`. |
| `ratio_unknown` | `--min-remaining` was given, but the tracker has no ratio to compare, such as a balance without a limit. Pass `--allow-unknown` to let these trackers pass. |
| `error` | The tracker failed to report. Its error is reported as for `usage`. |

`--min-remaining` takes a percentage, such as `20%`, or a bare number, which is
read as a fraction from 0 to 1: `0.2` is 20% and `1` is 100%. Prefer the `%`
form, which can't be mistaken for a percentage. The threshold is compared with
the assessment's `remaining_ratio`, which has four decimal places, so a finer
threshold is rounded up to that precision; this does not change which trackers
pass. `data.min_remaining` and the human output show the rounded threshold.
Without `--min-remaining`, a `low` tracker still passes.

By default every selected tracker must pass. With `--any`, one is enough.
Without `--tracker`, every enabled tracker is checked; if there is none, the
command fails with `no_trackers`, and warnings explain why, such as a tracker
whose provider this version doesn't support.

Exit statuses:

- `0`: the check passed.
- `3`: the check failed.
- `1`: an error, such as an invalid argument or a disabled tracker, or an
  outcome that depends on a tracker that failed to report.

A tracker that fails to report doesn't decide the outcome on its own. If the
trackers that did report decide it anyway, `check` exits by that outcome: with
`--any`, one passing tracker means `0`; without it, one failing tracker that
reported means `3`. Otherwise it exits `1`: without `--any` when every tracker
that reported passed, and with `--any` when none passed. `check` never exits
`2`.

Human output has one line per tracker and the overall result on stdout:

```text
pass  claude-work (available, 64% left)
fail  copilot-work (exhausted until 2026-10-01 00:00:00Z, in 15 days, 14 hours)
fail  deepseek-work (balance has no ratio for --min-remaining)
check failed: 1 of 3 trackers pass, all required
```

The JSON response uses the standard envelope with `"command": "check"`. Its
`ok` field says whether every selected tracker reported, not whether the check
passed; `data.passed` says that. `data.outcome` is `passed`, `failed`, or
`undecided`, matching exit statuses `0`, `3`, and `1`; `undecided` means
trackers that failed to report could have changed the result. Tracker errors
are in `errors`, attributed to the tracker when known. An error that isn't
attributed to a tracker leaves a check without `--any` undecided.

```json
{
  "schema_version": 2,
  "command": "check",
  "ok": true,
  "partial": false,
  "data": {
    "passed": false,
    "outcome": "failed",
    "mode": "all",
    "min_remaining": 0.2,
    "trackers": [
      {
        "id": "claude-work",
        "provider": "claude-code",
        "passed": true,
        "reason": null,
        "assessment": {
          "status": "available",
          "limiting_metric": "five-hour",
          "remaining_ratio": 0.64,
          "available_again_at": null,
          "low_threshold": 0.2
        },
        "observed_at": "2026-09-15T09:12:00Z",
        "cached": true,
        "age_seconds": 42
      },
      {
        "id": "copilot-work",
        "provider": "github-copilot",
        "passed": false,
        "reason": "exhausted",
        "assessment": {
          "status": "exhausted",
          "limiting_metric": "premium-interactions",
          "remaining_ratio": 0.0,
          "available_again_at": "2026-10-01T00:00:00Z",
          "low_threshold": 0.2
        },
        "observed_at": "2026-09-15T09:12:00Z",
        "cached": true,
        "age_seconds": 42
      }
    ]
  },
  "warnings": [],
  "errors": []
}
```

`cached` and `age_seconds` mean the same as in [usage
reports](#data-freshness). A tracker that failed to report has `"reason":
"error"` and `null` for `assessment`, `observed_at`, `cached`, and
`age_seconds`, even when `usage` would show a stale report for it.

### In scripts and hooks

Pick the first subscription with budget left:

```sh
for tracker in claude-work claude-personal; do
  if yaait check --tracker "$tracker" --min-remaining 10% >/dev/null 2>&1; then
    echo "using $tracker"
    break
  fi
done
```

Tell "no budget" apart from "could not tell":

```sh
yaait check --tracker claude-work --min-remaining 20%
case $? in
  0) echo "enough budget" ;;
  3) echo "budget low or exhausted" ;;
  *) echo "could not check budget" ;;
esac
```

A [Claude Code hook](https://docs.anthropic.com/en/docs/claude-code/hooks) can
give each session the current budget. Claude Code adds the output of a
`SessionStart` hook that exits `0` to the session's context, so `|| true` keeps
the report even when the check fails. Add this to `.claude/settings.json`:

```json
{
  "hooks": {
    "SessionStart": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "yaait check --tracker claude-work --min-remaining 10% 2>&1 || true"
          }
        ]
      }
    ]
  }
}
```

## History

Every time yaait fetches a report from a provider, it records the report in a
history database, and every time a fetch fails, it records the error code. Use
the history to see how usage changed over time:

```sh
yaait history                                    # The past 7 days, newest first
yaait history --tracker claude-work --since 24h  # One tracker, past day
yaait history --metric five-hour                 # One metric of every tracker
yaait history --details                          # Every metric, not only primary ones
yaait --format json history --since 2026-12-01T00:00:00Z --until 2026-12-08T00:00:00Z
```

What gets recorded:

- Reports fetched by `usage` and `check`, and the report `add` and `setup`
  fetch to check new credentials, with every metric, including detail metrics.
- Failed fetches, with their error code only: errors from the provider or the
  network, timeouts, and responses yaait rejects as invalid. Errors before
  yaait asks the provider, such as missing credentials or a provider this
  version doesn't support, aren't recorded. Error messages and credentials are
  never stored.
- Reports served from the cache aren't recorded again, and neither are stale
  fallback reports. A report is recorded once, when it is fetched.

Recording is a side effect. If the history can't be written, for example
because the disk is full, the command still succeeds and reports a
`history_unavailable` warning. `yaait history` itself fails with
`history_unavailable` when it can't read the database.

Options:

- `--tracker ID` selects trackers; repeat it for several. Without it, every
  configured tracker is included, enabled or not.
- `--metric ID` selects metrics; repeat it for several. Observations without
  any of them are left out. Named metrics are shown even when they aren't
  primary.
- `--since WHEN` and `--until WHEN` take a duration before now, such as `30m`,
  `24h`, or `7d`, or an RFC 3339 timestamp. `--until` defaults to now and
  `--since` to seven days before `--until`.
- `--limit N` returns at most `N` observations, 1000 by default, and at most
  `N` failures, newest first.
- `--details` includes every metric. Without it, only primary metrics are
  shown, as in `yaait usage`.

Human output has one line per observation and metric, and one per failed
fetch:

```text
2026-12-13 12:05:00Z  claude-work      fetch failed: timeout
2026-12-13 12:00:00Z  claude-work      five-hour  used 42 of 100 percent
2026-12-13 12:00:00Z  claude-personal  five-hour  used 7 of 100 percent
2026-12-13 11:55:00Z  claude-work      five-hour  used 40 of 100 percent
```

The JSON response uses the standard envelope with `"command": "history"`.
Unknown amounts are `null`, never `0`:

```json
{
  "schema_version": 2,
  "command": "history",
  "ok": true,
  "partial": false,
  "data": {
    "observations": [
      {
        "tracker_id": "claude-work",
        "provider": "claude-code",
        "tracker_generation": "2026-12-01T09:00:00Z",
        "observed_at": "2026-12-13T12:00:00Z",
        "identity": {"plan": "max"},
        "metrics": [
          {
            "id": "five-hour",
            "kind": "quota",
            "tier": "primary",
            "unit": "percent",
            "used": 42.0,
            "remaining": 58.0,
            "limit": 100.0,
            "value": null,
            "period": "5h",
            "resets_at": "2026-12-13T15:00:00Z"
          }
        ]
      }
    ],
    "failures": [
      {
        "tracker_id": "claude-work",
        "provider": "claude-code",
        "attempted_at": "2026-12-13T12:05:00Z",
        "code": "timeout"
      }
    ]
  },
  "warnings": [],
  "errors": []
}
```

`tracker_generation` identifies the tracker configuration the report was
fetched with: the time the tracker was last added, set up, enabled, or
disabled. Reports with the same generation come from the same configuration;
a different generation means the tracker was reconfigured, possibly for
another account. Compare generations for equality only. They aren't ordered
against `observed_at`: the report that `add` or `setup` fetches is observed
before the configuration is saved.

### Storage

The history is a SQLite database, `history.sqlite3`, in the data directory.
`yaait debug` prints its path as `history_file`. By default it is:

- Linux and macOS: `$XDG_DATA_HOME/yaait/history.sqlite3`, or
  `~/.local/share/yaait/history.sqlite3`
- Windows: `%APPDATA%\yaait\data\history.sqlite3`

The file is readable only by its owner. yaait doesn't prune it. Each fetch
adds roughly 200 bytes plus 150 bytes per metric, so a tracker with four
metrics fetched every five minutes around the clock grows it by about 80 MB a
year. `yaait remove` deletes the tracker's history, and `yaait add` deletes
any history left under the same tracker ID, so a new tracker never inherits an
old one's history. To start over, delete the file.

You can query the database with `sqlite3` or any SQLite client. The schema
version is in `PRAGMA user_version`; newer yaait versions only add to it, so an
older yaait can still read a newer database with `yaait history`, but stops
recording to it and warns `history_unavailable` instead. All
timestamps are RFC 3339 UTC text with microseconds, such as
`2026-12-13T12:00:00.000000Z`, so they sort as text. Compare them with
values in the same format. `observed_at` in `usage` and `history` output is
the same instant, also truncated to microseconds. Unknown values are `NULL`.

- `observations`: one row per fetched report. `id`, `tracker_id`,
  `provider_id`, `tracker_generation`, `observed_at` (when the provider was
  queried), `recorded_at`, `identity_account`, `identity_organization`,
  `identity_plan`, `accepts_requests` (`1`, `0`, or `NULL`), and `attributes`
  (JSON). A tracker has at most one observation per `observed_at`.
- `metric_samples`: one row per metric of an observation. `observation_id`,
  `metric_id`, `label`, `kind`, `tier`, `unit`, `used`, `remaining`,
  `limit_value`, `value`, `period`, `resets_at`, `fallback` (`1` or `0`), and
  `attributes` (JSON).
- `fetch_failures`: one row per failed fetch. `id`, `tracker_id`,
  `provider_id`, `attempted_at`, and `error_code`.

For example, the five-hour usage of one tracker over the past day:

```sh
sqlite3 "$(yaait --format json debug | jq -r .data.history_file)" "
  SELECT o.observed_at, s.used, s.limit_value
  FROM observations o JOIN metric_samples s ON s.observation_id = o.id
  WHERE o.tracker_id = 'claude-work' AND s.metric_id = 'five-hour'
    AND o.observed_at >= strftime('%Y-%m-%dT%H:%M:%f000Z', 'now', '-1 day')
  ORDER BY o.observed_at"
```

## Projections

yaait projects when each budget runs out from the history it records. In a
`usage` report, every quota and balance whose current amount is known has a
`projection`, except fallback metrics such as Claude Code extra usage or Codex
credits. Spend counters, gauges, and quotas the provider marks `unlimited`
have none:

```json
"projection": {
  "status": "ok",
  "sample_count": 7,
  "sampled_from": "2026-12-13T10:30:00.000000Z",
  "rate_per_hour": 9.5,
  "projected_exhaustion_at": "2026-12-13T16:12:00Z",
  "exhausts_before_reset": true,
  "window_started_at": "2026-12-13T10:00:00Z",
  "pace": 1.4
}
```

- `status` is `ok`, or `insufficient_data` when there are too few samples to
  compute a rate. Then the rate and run-out fields are `null`.
- `sample_count` is the number of samples used, the current report included,
  and `sampled_from` is the oldest of them.
- `rate_per_hour` is how fast the metric is used, in its unit per hour, such
  as percentage points or dollars. For a balance it is how fast the balance
  falls.
- `projected_exhaustion_at` is when nothing is left at that rate, counted from
  the report's `observed_at`. It is `null` when the rate is zero or the
  remaining amount is unknown. A metric that is already used up shows its
  `observed_at`.
- `exhausts_before_reset` is `true` when the metric runs out before
  `resets_at`, `false` when it lasts until then, including at a rate of zero,
  and `null` without a reset time or a rate. Balances never reset, so theirs
  is always `null`.
- `window_started_at` is when the current window began: `resets_at` minus the
  length the metric's `period` states, such as `5h`, `18000s`, `7d`, or
  `month`. A `month` is the calendar month before `resets_at`.
- `pace` compares the share of the limit used with the share of the window
  that has passed. `1.0` uses exactly the budget by the reset; `1.4` uses it
  40% faster and runs out early; `0.6` leaves some unused. It needs a limit, a
  reset time, and a window length, and is `null` otherwise, and also until 5%
  of the window has passed, so a window that just reset doesn't show a huge
  pace. Pace needs no history, so it is shown with `insufficient_data` too.

How the rate is computed:

- Only samples of the same tracker, with the same `tracker_generation`, count,
  so a reconfigured tracker starts over. Each tracker is projected from its
  own history, even when several share a provider.
- Only samples of the current window count: the same `resets_at`, give or take
  five minutes, and no reset in between. Usage that falls marks a reset, and a
  balance that rises marks a top-up; samples before it are ignored. A change
  smaller than 0.5% of the limit, or for a balance or a quota without a limit
  0.5% of the earlier amount, is noise and doesn't mark either.
- Only samples from the past 24 hours count, so a monthly budget reflects
  recent use rather than the month's average.
- The rate is the change from the oldest to the newest sample, divided by the
  time between them. It needs at least two samples at least 15 minutes apart.
- A sample with an unknown amount ends the window; it is never read as zero.
- The report itself, fetched or cached, is the newest sample.

The projection is linear: it assumes the recent rate continues. A burst of use
makes it pessimistic, and a quiet stretch makes it optimistic. Samples are
only recorded when yaait fetches a report, so projections need `usage` or
`check` to run regularly, for example every few minutes from a hook or a
timer. Reports served from the cache add no samples.

When the history can't be read, no metric has a `projection` and `usage`
warns `history_unavailable`.

The default human view adds a line to primary metrics whose projection is
`ok`:

```text
claude-work:
    Five-hour window:
        used: 70 of 100 percent (70.0%)
        resets_at: 2026-12-13 15:00:00Z (in 3 hours)
        pace: 1.4x — runs out in ~2 hours, before reset
    Weekly window:
        used: 20 of 100 percent (20.0%)
        resets_at: 2026-12-16 12:00:00Z (in 3 days)
        pace: 0.6x — lasts until reset
deepseek:
    Balance: $12.50
        runs out in ~9 days at current rate
```

A metric that is already used up reads `exhausted` instead of a run-out
time. `--details` also shows projections without enough data, such as
`projection: insufficient data (1 sample)`.

## Automated setup

Pass a JSON object through stdin to add a tracker without interactive prompts:

```sh
printf '%s' '{"token":"…"}' | yaait add \
  --provider github-copilot --input - copilot-work
```

See each provider guide for its input fields. The `providers describe` command
also lists them. Run `yaait debug` to see the data and cache paths and the
[history](#history) file.

## Data location

Tracker settings, credentials, and the usage history live in the data
directory:

- Linux and macOS: `$XDG_DATA_HOME/yaait`, or `~/.local/share/yaait` when
  `XDG_DATA_HOME` is unset or not an absolute path
- Windows: `%APPDATA%\yaait\data`

Earlier versions kept macOS data in `~/Library/Application Support/yaait`.
The first command that finds data only there moves the whole directory to the
new location and reports a `data_migrated` warning. Any command does this,
including `debug` and `list`. If the move isn't possible, yaait keeps using the
former directory and reports `data_migration_failed`:

- When another yaait command is changing data, yaait waits up to two seconds,
  and a later command tries again (`details.retries` is `true`).
- When the move can never succeed, the warning says to move the directory by
  hand (`details.retries` is `false`). This happens when the directories are
  on different volumes, when the new directory is a symbolic link, or when it
  lies inside the former one.

If both directories hold data, yaait uses the new one and reports
`legacy_data_ignored` on every command until you move or remove the former
directory. A former directory that holds nothing but yaait's lock file is
ignored without a warning. The cache stays in `~/Library/Caches/yaait`; it holds nothing that
can't be fetched again.

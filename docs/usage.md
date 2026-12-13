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

Each tracker caches reports for five minutes. `observed_at` records the actual
fetch time, including for cached results. Unknown budgets stay unknown.

JSON output is one schema-versioned document. Human output goes to stdout;
warnings and errors go to stderr. Exit statuses are `0` for success, `1` for
failure, and `2` for partial usage results. `yaait check` also uses `3`; see
[Checking budgets](#checking-budgets).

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
`--refresh` fetches fresh data.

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
        "observed_at": "2026-09-15T09:12:00Z"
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
        "observed_at": "2026-09-15T09:12:00Z"
      }
    ]
  },
  "warnings": [],
  "errors": []
}
```

A tracker that failed to report has `"reason": "error"` and `null` for
`assessment` and `observed_at`.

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

## Automated setup

Pass a JSON object through stdin to add a tracker without interactive prompts:

```sh
printf '%s' '{"token":"…"}' | yaait add \
  --provider github-copilot --input - copilot-work
```

See each provider guide for its input fields. The `providers describe` command
also lists them. Tracker settings and credentials live in platform data
directories. Run `yaait debug` to see the data and cache paths.

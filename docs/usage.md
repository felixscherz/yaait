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
failure, and `2` for partial usage results.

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

## Automated setup

Pass a JSON object through stdin to add a tracker without interactive prompts:

```sh
printf '%s' '{"token":"…"}' | yaait add \
  --provider github-copilot --input - copilot-work
```

See each provider guide for its input fields. The `providers describe` command
also lists them. Tracker settings and credentials live in platform data
directories. Run `yaait debug` to see the data and cache paths.

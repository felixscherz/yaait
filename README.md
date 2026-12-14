# yaait

Yet another AI tracker. `yaait` is a CLI that reports AI usage and remaining
budgets for people and agents. Add multiple named trackers for the same provider
to keep personal and work subscriptions separate.

## Get started

Install `yaait` using the [installation guide](https://felixscherz.github.io/yaait/install/), then add a tracker:

```sh
yaait providers list
yaait add --provider github-copilot copilot-personal
yaait usage
```

The setup prompt asks for the provider's credentials. Give each subscription a
different tracker ID. See the [usage guide](https://felixscherz.github.io/yaait/usage/)
for detailed reports, JSON output, and automated setup.

Percentage quotas in the human report use the singular unit, such as
`used: 3 of 100 percent (3.0%)`.

LiteLLM's explicit `budget_exceeded` responses are reported as zero remaining
budget, even when the proxy blocks usage endpoints. This applies to setup too,
so a key whose budget is already spent can still be added. Amounts are included
when available; reset times and detailed counters remain unknown.

When LiteLLM provides no recognized key or user budget, `yaait usage` shows
spend since the start of the calendar month, falling back to reported spend for
the configured reporting window if the monthly total is unavailable. Token and
request counts remain available with `--details`; remaining budget stays unknown.

Each tracker carries an assessment: `available`, `low` (under 20% left),
`exhausted`, or `unknown`, with the metric that limits it and, for exhausted
trackers, when budget returns. The human report flags low and exhausted
trackers next to their ID, and JSON reports include it under `assessment`.
See the [usage guide](https://felixscherz.github.io/yaait/usage/#assessment)
for the rules.

`yaait check` turns assessments into an exit status for scripts and hooks: `0`
when the selected trackers have budget left, `3` when they don't, and `1` on
errors, including a failed fetch that could change the result. Add
`--min-remaining 20%` to require headroom and `--any` to accept any one
tracker:

```sh
yaait check --tracker claude-work --min-remaining 20%
```

See [Checking budgets](https://felixscherz.github.io/yaait/usage/#checking-budgets).

Reports are cached for five minutes. Pass `--max-age 30s` to `usage` or
`check` to choose how old a cached report may be, or `--refresh` to always
fetch. JSON reports say whether each report came from cache (`cached`) and how
old it is (`age_seconds`). When a fetch fails, `usage` still shows the
tracker's last report from the past 24 hours, marked `stale`, next to the
error; `check` never relies on stale reports. See
[Data freshness](https://felixscherz.github.io/yaait/usage/#data-freshness).

Every fetched report and every failed fetch is recorded in a SQLite database
in the data directory (`$XDG_DATA_HOME/yaait` on Linux and macOS), so usage
can be compared over time. On macOS, data from earlier versions moves there
from `~/Library/Application Support/yaait` on the first run; see
[Data location](https://felixscherz.github.io/yaait/usage/#data-location). `yaait history`
shows it, newest first, and `yaait remove` deletes a tracker's history:

```sh
yaait history --tracker claude-work --since 24h
```

See [History](https://felixscherz.github.io/yaait/usage/#history) for the
options and the database schema.

From that history, `usage` projects how fast each budget is used and when it
runs out: JSON metrics carry a `projection` with `rate_per_hour`,
`projected_exhaustion_at`, `exhausts_before_reset`, and `pace` (usage compared
with time elapsed in the window), and the human report adds a line such as
`pace: 1.4x — runs out in ~2 hours, before reset`. Projections are linear,
use the past 24 hours of the current window, and need `usage` to run
regularly to collect samples. See
[Projections](https://felixscherz.github.io/yaait/usage/#projections).

## Supported providers

| Provider | Reports | Setup guide |
| --- | --- | --- |
| Claude Code | Subscription windows, reset times, and extra usage budget | [Claude Code](docs/providers/claude-code.md) |
| Codex | 5-hour and weekly limits, reset times, and credits | [Codex](docs/providers/codex.md) |
| DeepSeek | API account balances in USD and CNY | [DeepSeek](docs/providers/deepseek.md) |
| GitHub Copilot | Request quota and reset time | [GitHub Copilot](docs/providers/github-copilot.md) |
| Kimi (Moonshot AI) | API account balance, vouchers, and cash in USD or CNY | [Kimi](docs/providers/kimi.md) |
| LiteLLM | Spend, tokens, requests, and key or user budget | [LiteLLM](docs/providers/litellm.md) |
| OpenRouter | API key spend and remaining key budget in USD | [OpenRouter](docs/providers/openrouter.md) |

Browse the [documentation](https://felixscherz.github.io/yaait/) for installation,
usage, and updates.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for development checks and commit
requirements.

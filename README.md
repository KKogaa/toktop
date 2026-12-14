# toktop

`top` for your coding-agent tokens. One terminal dashboard and CLI for Claude Code,
Antigravity (agy) and OpenCode usage: tokens per model and time window, estimated cost, cache
efficiency, fleet-route headroom and routing.

Personal tool, Linux only. toktop reads local data and makes no network calls itself. For
quota % left and available model lists, it runs vendor CLIs (`claude`, `agy`, `zai-usage`,
`opencode`) under bounded timeouts and caching, which an `--offline` flag turns off; see
[ADR 0004](docs/adr/0004-quota-through-vendor-clis.md).

## Run it
```bash
cargo run                       # live dashboard (press ? for keys)
cargo run -- --interval 5       # live dashboard refreshing every 5 seconds
cargo run -- summary            # text report: totals for 5h, 24h, 7d, 30d and all time
cargo run -- summary --window 5h  # one window only (5h, 24h, 7d, 30d, all)
cargo run -- summary --json     # JSON for scripts
cargo run -- projects --window 7d --json   # tokens and est. cost per project (window defaults to all)
cargo run -- sessions --project <name> --json   # that project's sessions; unknown name: error, exit 1
cargo run -- route --json       # chosen model and fallback chain per role as JSON
cargo run -- ao [--json] [--project <id>] [--include-terminated] [--window 7d]  # Agent Orchestrator sessions (agent, plan, model/effort, feature, tokens, cost)
cargo run -- quota              # Claude Code, agy (per model group) and OpenCode 5h and weekly quota left, reset times
cargo run -- quota --json       # same as JSON; add --offline to never start quota CLIs
cargo run -- models             # available models per subscription with fleet roles, pools and 7d usage
cargo run -- models --json      # same as JSON (--all for all OpenCode providers, --refresh, --window, --offline)
cargo install --path . --locked # install the binary
```
All commands are in the [AGENTS.md](AGENTS.md#commands) table.

### Dashboard keys
The dashboard opens on the quota cockpit: one gauge per harness/group and quota window (% left, resets in, ok/warn/exhausted), a cost/cache strip for the selected window and the route pick per role. `--offline` shows cached quota only.

Press `?` inside the dashboard to show the same list as an overlay (`Esc` or `?` closes it).

| Key | Action |
|---|---|
| `1`-`5` | Show 5h, 24h, 7d, 30d or all-time usage |
| `[` `]` / `Left` `Right` | Previous / next time window |
| `p` | Toggle usage per project view (repo rows; ao worktrees roll up into their repo) |
| `w` | In projects: show worktrees as separate rows / roll them up again |
| `j`/`k` / `Up` `Down` | Move selection up / down in home, projects, sessions, headroom or route |
| `Enter` | Home: open the selected harness's models (input, output, cost, cache %). Projects: sessions or session details. Route: a role's full fallback chain with skip reasons |
| `h` | Toggle fleet-route headroom view: real quota left (5h and weekly gauges) next to each model's ok/exhausted state, `≠ mismatch` where they disagree |
| `m` | Toggle selected model exhausted / ok in headroom (via `fleet-route mark`) |
| `r` | Toggle fleet-route preview view |
| `a` | Toggle Agent Orchestrator (`ao`) sessions view (`Enter` opens full session details) |
| `?` | Show or hide the in-app key list |
| `q` / `Esc` | Quit (`Esc` backs out of models, sessions or help first, then quits) |

### `summary --json`
stdout holds exactly one JSON document; errors go to stderr with a non-zero exit. Token totals
are objects `{input, output, cache_read, cache_write}`.
- `schema_version`: bumped on breaking changes to this shape (currently `1`).
- `window`: the window `harnesses` covers: the `--window` value, else `all`.
- `windows[]`: `{window, totals, usage}` across all harnesses; every window, or only `--window`.
  `usage[]` holds per-model totals inside that window, same shape as `harnesses[].usage`.
- `harnesses[]`: one entry per harness (`claude-code`, `agy`, `opencode`), always present:
  - `status`: `found`, `not_found` or `unsupported_schema` (with a `hint`).
  - `paths`: data locations read.
  - `totals`: the harness total for `window` (zero when not found).
  - `usage[]`: per-model totals for `window`: `{model, input, output, cache_read, cache_write}`.
  - `warnings`: count of malformed lines and unreadable inputs (never printed to stdout).

### Prices: `pricing.toml`
Add or override prices in `~/.config/toktop/pricing.toml` (`$XDG_CONFIG_HOME/toktop/pricing.toml`
when set). Each `[[price]]` takes a `model` glob and all four rates in USD per million tokens:
```toml
[[price]]
model = "gemini-4-neon-*"   # prices gemini-4-neon-preview, gemini-4-neon-high, ...
input = 1.25
output = 10.0
cache_read = 0.125
cache_write = 1.5
```
- `*` matches any run of characters, `?` one character. Like the built-in table, a pattern also
  covers ids that add a non-version `-suffix` (`claude-opus-5-5` covers `claude-opus-5-5-high`,
  not `claude-opus-5-6`), and an `anthropic/` prefix is ignored.
- A matching entry always beats the built-in price. Among entries, the one with the most
  literal (non-wildcard) characters wins, then a pattern without `*`, then the one with more `?`,
  then the later entry.
- A missing file is fine. A broken one (bad syntax, unknown key, missing or negative rate) is
  reported as `path:line: error` (on stderr for `summary`, at the bottom of the dashboard) and
  toktop falls back to built-in prices.

### Route timing
Optional fleet-route timeout and TUI refresh settings live in `~/.config/toktop/config.toml`
(`$XDG_CONFIG_HOME/toktop/config.toml` when set):
```toml
[route]
timeout_seconds = 15
refresh_interval_seconds = 30
```
Omitted values use the bundled defaults; both values must be positive.

### Cache and scan settings
The same file sets how often the dashboard saves its usage cache (it also saves on quit) and how
far back `opencode.db` is searched for z.ai rate-limit errors:
```toml
[cache]
save_interval_seconds = 60

[opencode]
limit_lookback_days = 8
```
Both values must be positive.

## Quota left

`toktop quota` prints Claude Code's 5h and weekly % used, % left, reset time (local) and the
as-of time. It reads `cachedUsageUtilization` from `~/.claude.json` and, when that is older
than 5 minutes (`--quota-interval <secs>`), first runs `claude -p "/usage"` (10 s timeout, stdin
closed) to refresh it; `toktop quota` waits for that, up to 10 s. The dashboard does the same on a background thread. The last good
snapshot is kept in `$XDG_CACHE_HOME/toktop/quota.json`, shared by every toktop instance, and
is marked stale, with the error, when a fetch fails or it is older than 3 intervals.
agy has no local copy: `agy -p "/quota" --output-format json` is run the same way and each model
group (Gemini, Claude and GPT) is listed with both windows; a disabled bucket reads `disabled`, one
without a reset time reads `no reset time`, and with `--offline` agy shows as unknown until a
fetch has been cached.
OpenCode runs `zai-usage --json` the same way for z.ai's 5h and weekly % used and reset times,
falling back to the offline z.ai 429 "exhausted until" rows of the last 8 days in `opencode.db` when `zai-usage` is
unavailable or fails (or when a fresher 429 beats an older snapshot).
Vendor CLIs never get to open a browser: they run without a display, with a no-op `BROWSER`, and a
signed-out CLI shows as needing a login. Only one instance fetches a given harness at a time.
`--offline` never starts any process. See [ADR 0004](docs/adr/0004-quota-through-vendor-clis.md).
Copilot premium requests are fetched from GitHub with `COPILOT_GITHUB_TOKEN`, `GH_TOKEN`,
`GITHUB_TOKEN`, or `gh auth token`. Optionally set `[copilot].github_user` in
`~/.config/toktop/config.toml` to select the account; `gh_program` and `curl_program` can
override the bundled executable names. The API endpoint remains fixed to GitHub.

## tmux status line

`toktop status` prints one plain line, for example `claude 58% · agy 9% ! · $4.20`: the tightest
window's % left per harness (per model group when a harness reports several, as `agy/Gemini 9%`),
`!` from 80% used and `!!` when exhausted, `~` before a stale number, and the estimated cost of
the last 24 h. Unknown quota is left out, or `quota: n/a` when none is known. It only reads
the quota cache (and `~/.claude.json`) plus local logs, never starts `claude`, `agy` or `zai-usage`, never
prints escape codes and always exits 0, so run `toktop quota` (or keep the dashboard open) to keep
the cache fresh. In `~/.tmux.conf`:

```
set -g status-interval 30
set -g status-right '#(toktop status)'
```

## Use as a library

Other Rust crates can read the same quota and cost data through `toktop::api`, with no
clap, ratatui or crossterm (the `cli` and `tui` features are on by default; turn them off):

```toml
[dependencies]
toktop = { git = "https://github.com/KKogaa/toktop", default-features = false }
```

```rust
use toktop::api::{self, QuotaConfig, Roots, Window};

let roots = Roots::from_env()?;
let now = api::now_ms();
// Never spawns; call api::quota_refresh off the UI thread to fetch what is due.
let snapshots = api::quota_cached(&roots, QuotaConfig::default(), now);
for (snap, w) in snapshots.iter().flat_map(|s| s.windows.iter().map(move |w| (s, w))) {
    let pace = w.pace_at(now);
    println!("{:?}/{} {}: {:?}% used, resets {:?}, pace {:?}, stale {}",
        snap.harness, snap.group, w.window.label(), w.used_pct, w.resets_at_ms, pace.pace, snap.stale);
}
let (cost, _pricing_warning) = api::cost(&roots, Some(Window::D7), &[], now);
println!("{} cost rows", cost.entries.len());
```

`quota_report` and `cost` return the same documents as `toktop quota --json` and
`toktop cost --json`; the types follow `JSON_SCHEMA_VERSION`. The API is data only: no
ratatui widgets, so a dependent can use any ratatui version.

## Status
Early: `summary` counts Claude Code, agy and OpenCode tokens per harness and model, and totals
them per time window (5h, 24h, 7d, 30d, all). The text report adds an estimated USD cost from
built-in list prices (`src/pricing/`), overridden by [`pricing.toml`](#prices-pricingtoml); models with no known price show `n/a` and are left out
of the totals (marked `*`). It also shows the cache hit ratio (`cache %` = cache-r / (input +
cache-r)) and the estimated USD `saved` by cache reads (cache-r x (input price - cache-read
price)) per model, per harness total and per window; a cache field a harness never reports
(agy has no cache-write) shows `n/a`, not `0`. Features land story by story from
the [toktop project board](https://github.com/users/KKogaa/projects).

## Docs
- [Product brief](docs/product/toktop/brief.md) and [backlog](docs/product/toktop/backlog.json)
- [Architecture decisions](docs/adr/)

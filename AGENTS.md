# AGENTS.md — toktop

## Project
toktop is a personal, Linux-only Rust TUI + CLI that shows token usage, estimated cost, cache
efficiency and fleet-route headroom across Claude Code, Antigravity (agy) and OpenCode.
Read the [brief](docs/product/toktop/brief.md) and the [ADRs](docs/adr/) before starting a story.
Backlog: GitHub Project **toktop** (owner `KKogaa`), issues in `KKogaa/toktop`.

## Commands
| Task | Command |
|---|---|
| Install toolchain | `rustup show` (reads `rust-toolchain.toml`, 1.81.0) |
| Dev (dashboard) | `cargo run` / `cargo run -- --interval 5` |
| Dev (report) | `cargo run -- quota [--json] [--offline]` / `cargo run -- models [--json] [--all] [--refresh] [--window 7d] [--offline]` / `cargo run -- summary` / `cargo run -- summary --json` / `cargo run -- summary --window 5h` / `cargo run -- projects --json` / `cargo run -- sessions --project <name> --json` / `cargo run -- cost [--json] [--window 30d] [--cwd <abs-path>]` / `cargo run -- route --json` / `cargo run -- ao [--json] [--project <id>] [--include-terminated] [--window 7d]` / `cargo run -- status` |
| Format | `cargo fmt --all` (CI: `cargo fmt --all --check`) |
| Lint | `cargo clippy --all-targets --locked -- -D warnings` |
| Test | `cargo test --locked` |
| Build | `cargo build --release --locked` |
| Library only | `cargo build --lib --no-default-features --locked` / `cargo test --no-default-features --test library_api --locked` |
| Install locally | `cargo install --path . --locked` (binary in `~/.cargo/bin/toktop`) |

There is no deploy: it's a local binary. CI (`.github/workflows/ci.yml`, job `ci`) runs fmt,
clippy, test, the no-default-features library build and test (plus a `cargo tree` check that
clap/ratatui/crossterm stay out) and release build on every PR and on pushes to `main`.

## Use as a library
`src/api.rs` (`toktop::api`) is the stable, data-only surface for other crates (workmux):
`quota_cached` (never spawns), `quota_refresh` (may spawn under ADR 0004 rules), `quota_report`
and `cost` (the `quota --json` / `cost --json` documents). Features: `default = ["cli"]`,
`cli = ["tui", clap]`, `tui = [ratatui, crossterm]`; the binary needs `cli`. Code outside
`cli.rs`/`tui/` must not use clap, ratatui or crossterm, and `api` must not expose them. The CLI
calls `api` for `quota`, `status` and `cost`. Dependent crates:
`toktop = { git = "https://github.com/KKogaa/toktop", default-features = false }`; see the README
for an example.

## Project structure
- `src/main.rs` — thin binary: parse args, call `cli::run`.
- `src/lib.rs` — library root; shared by the binary and `tests/`.
- `src/api.rs` — stable library API (see "Use as a library"); `tests/library_api.rs` covers it with `--no-default-features`.
- `src/cli.rs` — clap commands and text/JSON report output.
- `src/cost.rs` — `toktop cost` per-cwd usage/cost report (canonicalized cwd, subfolder prefix filter, harness/model/subagent grouping, JSON and human table).
- `src/tui/` — ratatui dashboard, one file per view (`home.rs` quota cockpit = default view, fed by `App.quota` from the `Refresher`; `overview.rs` shared token/empty-state helpers, `projects.rs`, `sessions.rs` (newest first across a repo's worktrees, details line for the selected row), `headroom.rs` (quota gauges from `App::quota` next to fleet-route state, mismatch flags, output-token meter only where fleet-models.json sets a limit), `route.rs` role list with `+N more`, Enter opens the full chain with skip reasons, `ao.rs` Agent Orchestrator sessions list with Enter drill-down into full session details)
  plus `chrome.rs` (shared header with window tabs, footer key strip that drops low-rank keys first), `theme.rs` (semantic `Tone` styles, no colour literals in views, `NO_COLOR` aware), `widgets.rs` (pure `gauge_line`), `exhausted.rs` (home 0%-left suggestion: `m` stages `fleet-route mark <key> exhausted`, `y`/Enter confirms through `MarkRunner`), `help.rs` (overlay built from `KEYMAP`) and `refresh.rs` (background per-harness refresh collector and stale-marker merge; `LiveCache` keeps the usage cache in memory and saves it at most every `cache.save_interval_seconds` and on exit); `mod.rs`
  holds the `KEYMAP` table (`1`-`5`/`[`/`]` window in any view, `p` projects, `w` worktrees apart/rolled up (projects), `j`/`k`/`Up`/`Down` select, `Enter` drill into models/sessions/details, `h` headroom, `r` route preview, `a` ao sessions, `?` help overlay (Esc/`?` closes), `q`/Esc
  back or quit), the minimum-size check and the loop, which collects on a background thread (start, window
  key, every `--interval` seconds, default 2 s); `models.rs` is the per-harness model table (input, output, cost, cache %) opened with Enter on a home row, Esc returns.
- `src/ao/` — Agent Orchestrator (`ao`) sessions joined with local usage, agy model-switch logs (`acp-server-*.log`, ignoring startup defaults), and `fleet-models.json` pools/roles (`client.rs` strict `ao` CLI runner/parser that never reads `.config.env`, `agy_log.rs`, `store.rs` cache at `$XDG_CACHE_HOME/toktop/ao.json`, `refresh.rs` background refresher for the TUI, `mod.rs` join + table formatter).
- `src/status.rs` — `toktop status` one-line tmux summary (pure formatter over cached `QuotaSnapshot`s; never spawns, no escape codes).
- `src/fleet/` — read-only fleet-route readers: `models.rs` (fleet-models.json, pools, globs, roles),
  `state.rs` (fleet-route.json marks), `limits.rs` (`Meter`: output tokens vs the harness's
  per-window `limits`, warning at `threshold`, default 0.8), `route.rs` (`RoutePreview`: resolves each
  role via `fleet-route pick <role> --json --no-sync` using `$TOKTOP_FLEET_ROUTE`, `PATH`, or
  `~/.aiglobal/bin/fleet-route`, falling back to the local offline estimate labelled
  `estimate (fleet-route unavailable)` when unavailable), `route_config.rs` (typed route timeout
  and TUI refresh settings from `config.toml`); `Headroom::load` gives each allowed model's
  exhausted/ok state and its harness's limits. Paths from `FleetPaths`
  (`$TOKTOP_FLEET_MODELS`, `$XDG_STATE_HOME`).
- `src/sources/` — one module per harness (`claude.rs`, `agy.rs`, `opencode.rs`, `copilot.rs`:
  read-only SQLite reader for `~/.copilot/session-store.db` `assistant_usage_events`) that turns
  local logs into usage events. `mod.rs` holds `Harness`, `Roots`, detection and `collect` (reads
  every source once; `CollectedSource::status_for_window` filters the collected events per window).
- `src/settings.rs` — `[cache]` and `[opencode]` settings from `config.toml` over `config/cache-defaults.toml`.
- `src/usage.rs` — `UsageEvent` type, per-model total aggregation, per-project and per-session
  (`usage_by_session_*`, reusable by the TUI) aggregation, `Window` (5h/24h/7d/30d/all),
  `ProjectGrouping`/`project_group`/`worktree_repo` (repo rollup of ao worktrees, TUI-only; `projects --json` stays per path, reused by session grouping),
  window filtering and a small RFC3339 timestamp parser (no date crate, keeps MSRV 1.81).
- `src/quota/` — quota left (ADR 0004). `QuotaSnapshot` is the shared contract; a provider implements
  `QuotaProvider` (`claude.rs`, `agy.rs`, `opencode.rs`: spawns `zai-usage --json` for real 5h and
  weekly % and reset times, falling back to the z.ai 429 "exhausted until" rows of the last 8 days of `opencode.db`,
  read-only and offline, reset text in UTC+8; `copilot.rs`: fetches `/copilot_internal/user` via
  `curl -K -` using `COPILOT_GITHUB_TOKEN`/`GH_TOKEN`/`GITHUB_TOKEN` or `gh auth token [-u <user>]`
  from `config.toml` `copilot.github_user`). `QuotaEngine` fetches what is due,
  keeps the last good snapshot and last attempt in `quota.json` (`store.rs`) and marks stale;
  `Refresher` runs it on a background thread; `runner.rs` is the injectable `CommandRunner`
  (null stdin, no display or browser, own process group killed on timeout). Fetches take a per-harness lock so only one instance runs them. Tests use a fake runner or a fake `claude`/`agy` on PATH, never the real one; they start the binary only through `tests/common/toktop_bin.rs`.
- `src/models/` — available models per coding subscription (`toktop models`, ADR 0004). `parse.rs`
  parses `agy models` (`<id>\t<display name>`) and `opencode models [provider]` (`provider/model`),
  `store.rs` caches lists under `$XDG_CACHE_HOME/toktop/models.json` (24h TTL, `--refresh`,
  `--offline` fallback), `report.rs` renders the text table, and `mod.rs` merges CLI lists with
  `fleet-models.json` (roles, allowed, pools) and recent local usage (`claude-code` and `copilot`
  use only fleet config + local usage; no invented catalogue).
- `src/pricing/` — built-in price table (`builtin.rs`, one source per entry), user overrides
  from `pricing.toml` (`overrides.rs`, `$XDG_CONFIG_HOME` aware), glob lookup (`Prices`) and cost estimate.
- `src/cache.rs` — cache hit ratio, USD saved by cache reads, and which cache fields each harness reports.
- `tests/` — integration tests; fixtures in `tests/fixtures/<harness>/`. Golden TUI frames: `tests/tui_golden.rs`, files in `tests/golden/` (80x24, 60x24, minimum); regenerate with `UPDATE_GOLDEN=1 cargo test --test tui_golden` and review the diff.
- `docs/adr/` — decisions; `docs/product/toktop/` — brief and backlog.

## Conventions
- Branches: `feat/<issue>-<slug>`, `fix/<issue>-<slug>`, `chore/<slug>`.
- Conventional Commits (`feat: ...`, `fix(opencode): ...`). One story per PR, `Closes #N` in the
  body. Squash merge into `main`; never push to `main` directly.
- New behaviour needs tests. Parsers get fixture-based tests, including a malformed line.
- Paths are always resolved from `Roots` (a home dir), never hard-coded `$HOME`, so tests can use
  a temp dir.
- **Never commit real transcripts or DB rows**: they contain prompts and paths. Write small
  synthetic fixtures shaped like the samples in ADR 0002.
- Read-only toward harness data. Never write `fleet-route.json`; shell out to
  `fleet-route mark` (ADR 0003). toktop makes no network calls itself; the only exception is
  spawning `claude -p "/usage"`, `agy -p "/quota" --output-format json`, `zai-usage --json` for
  quota, `agy models` / `opencode models` for model lists, and `ao` (`session ls/get/history`,
  `project get`) for `toktop ao`, under the rules in ADR 0004 (10 s timeout, stdin closed,
  `--offline` turns it off). Tests never spawn the real CLIs.
- Keep MSRV 1.81: if `cargo build` reports a crate needs a newer rustc, pin an older version
  (`cargo update <crate> --precise <ver>`) rather than bumping the toolchain.

## Architecture
- Each source yields `UsageEvent { harness, model, project, session, timestamp, input, output,
  cache_read, cache_write }`; everything else (windows 5h/24h/7d/30d/all, cost, cache ratio,
  headroom, drill-down) aggregates those events.
- Claude Code dedup key: `message.id` + `requestId` (first seen wins). OpenCode: SQLite opened
  read-only. agy: `PLANNER_RESPONSE` entries; project via workspace-path heuristic, else
  `unattributed`.
- `--json` output carries `schema_version` (`JSON_SCHEMA_VERSION` in `lib.rs`); bump it on
  breaking changes.
- Key ADRs: [0001 stack](docs/adr/0001-rust-single-binary.md),
  [0002 data sources](docs/adr/0002-local-read-only-sources.md),
  [0003 pricing & fleet-route](docs/adr/0003-offline-pricing-and-fleet-route.md),
  [0004 quota via vendor CLIs](docs/adr/0004-quota-through-vendor-clis.md).

## Definition of done
Acceptance criteria met, tests added, `cargo fmt`, `clippy -D warnings` and `cargo test` pass
locally and in CI, README/AGENTS.md updated if commands or structure changed.

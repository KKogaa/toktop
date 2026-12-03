# toktop: product brief

## Problem
Kogaa runs a personal fleet of coding agents (Claude Code, Antigravity/agy, OpenCode) routed by `dotagents`/`fleet-route`. To see usage and headroom today, he checks Claude's `/usage`, runs `fleet-route usage`, and reads raw transcripts by hand. Nothing shows tokens, quota headroom, cost and cache efficiency across all harnesses in one place. So routing decisions (mark a model exhausted, pick a model per role) are made half-blind.

## Users
One user: Kogaa, on Linux, running the dotagents fleet. Not a public product.

## Chosen direction: B, Fleet Command Center
A Rust TUI that refreshes live, plus a scriptable CLI (`toktop`, `toktop summary`, `--json`). It reads local harness logs offline and understands fleet-route's model catalog and exhausted state.
Why this direction: it's the only option that replaces both `/usage` and `fleet-route usage`. Being fleet-aware (headroom, route preview, exhausted toggle) is what generic token counters (ccusage and similar) lack.

Decided constraints:
- Rust, rustc 1.81.0. MSRV-safe crates: ratatui 0.29, clap 4.5, rusqlite 0.32.
- Linux only. Offline: toktop makes no network calls itself, including for pricing. Amended in
  v2 by [ADR 0004](../../adr/0004-quota-through-vendor-clis.md): for quota only, it may spawn
  `claude` and `agy`, which make their own calls.
- fleet-route stays the single writer of its state. toktop shells out to `fleet-route mark`.

## Data sources
- **Claude Code**: `~/.claude/projects/**/*.jsonl`, deduplicated by `message.id:requestId`.
- **Antigravity (agy)**: `~/.gemini/antigravity-{acp,cli}/brain/*/.system_generated/logs/transcript.jsonl`, entries with `type=="PLANNER_RESPONSE"` (`created_at`, `model`, `input_tokens`, `output_tokens`, `cache_read_tokens`).
- **OpenCode**: `~/.local/share/opencode/`, SQLite `opencode.db` or legacy `storage/message/` JSON.
- **fleet-route**: `/mnt/Laplace/projects/personal/dotagents/fleet-models.json` (catalog, limits, calibration) and `~/.local/state/dotagents/fleet-route.json` (exhausted state). The routing logic is mirrored from `dotagents/bin/fleet-route`.
- **Pricing**: built-in defaults, overridden by `~/.config/toktop/pricing.toml`. Glob matching handles aliases such as `gemini-4-neon-*`, `claude-opus-5-5-*` and `zai-coding-plan/glm-*`. Models with no price show `n/a`.

> **Tech-lead verifies during setup**: the exact OpenCode schema (SQLite tables vs legacy JSON, and the token fields in each) and the Claude Code JSONL fields (usage block, the `message.id`/`requestId` dedup key, cache token fields). The fixtures they capture become the test data for the ingest stories.

## Outcomes (v1)
1. Kogaa stops using `/usage` and `fleet-route usage` for 2 straight weeks.
2. All 3 harnesses are reported, in under 1s on a warm cache, within 2% of a manual spot-check per harness.
3. `toktop summary --json` has a stable schema and is used by at least one script or agent.

## Scope (v1 epics)
1. All my token usage across harnesses in one report (ingest, windows 5h/24h/7d/30d/all-time, `summary --json`)
2. Watch usage live in a terminal dashboard
3. Know each model's headroom before fleet-route stops using it (limit bars, exhausted state, calibration comparison, 1-key toggle)
4. See what my usage would cost and how well caching works
5. Find which project and session burned the tokens (agy uses a workspace-path heuristic, falling back to `unattributed`)
6. See which model fleet-route would pick for each role (plan/implement/review/scout)

## Out of scope (kept for later)
- Live ao subagent tree
- Burn-rate sparklines and ETA/limit alerts
- Fetching prices over the network
- macOS and Windows
- Publishing to crates.io

## Assumptions and how they're tested
| Assumption | Test |
|---|---|
| Harness logs hold enough token data for accurate totals | Tech-lead fixture spike: per-harness totals vs a manual count of one day (within 2%) |
| agy workspace paths map to projects well enough | Measure the share of tokens that end up `unattributed` on real data; aim for under 20% |
| fleet-route's routing logic can be mirrored without drift | Golden test: toktop's route preview matches `fleet-route` output for each role across the same state |
| Under 1s is reachable with a full history | Benchmark the cold scan vs incremental cache on ~/.claude at its current size |

## Open questions
- Exact OpenCode storage schema in use on this machine (tech-lead)
- Does fleet-route expose its route decision as a command (`fleet-route route <role> --json`) toktop can call instead of mirroring the logic? (Kogaa / dotagents)
- Default refresh interval for the TUI (Kogaa; proposed 2s)

## Sources
Earlier discovery (Stages 1–3: users, market and technical explorer briefs), plus the files listed above in `dotagents`.

---

## Redesign (v2): quota cockpit

Discovery and decisions on 2026-12-02 (users, market and technical explorer briefs).

### Problem
Kogaa's verdict on the v1 dashboard: "this rust tui is horrible" and "it doesn't show me how much usage I have left and the percentage". Audit at 80x24:
- The home screen is a table of raw token counts with no cost, cache % or % left, and about half of it is empty.
- Headroom shows "no limit" on every row, because `fleet-models.json` limits are null, and its columns are cut off.
- Projects show absolute paths cut at the right, so worktree rows look identical.
- Route columns are cut off.

Kogaa confirmed that all four problems apply (looks, missing information, navigation) and in every view.

### What we learned
- Claude Code: `claude -p "/usage"` costs 0 turns and $0, takes about 2.3 s, and refreshes `~/.claude.json` `cachedUsageUtilization`, which holds structured 5h and weekly percent and `resets_at`. The format is undocumented.
- agy: `agy -p "/quota" --output-format json` costs 0 turns and takes about 2.9 s. It returns `command.data.groups[].buckets[]` with `window` (5h/weekly), `remaining_fraction`, `reset_time` and `disabled`. agy keeps no local copy.
- OpenCode has no quota command. Its DB stores z.ai 429 errors whose body holds the reset time, which gives an offline "exhausted until".
- Tools people like (tokscale, ccstatus) lead with one line per window: bar, % left, resets in. Token tables as the first screen and guessed limits are the common complaints. No tool combines quota left, fleet routing and three harnesses.
- ratatui 0.29 already has Gauge, LineGauge, Sparkline, Chart and Tabs, so no upgrade is needed.

### Chosen direction: A, quota cockpit, plus a later `toktop status` one-liner
The home screen shows a gauge row per harness/group and window (% left, resets in, ok/warn/exhausted), a cost/cache/tokens strip for the selected window, and the route pick. Every other view is redone on one shared look with a 60-column floor. We chose it because it answers both complaints on the first screen and keeps toktop's fleet-aware edge. We rejected a btop-style grid (biggest effort, and risks the density Kogaa dislikes) and fix-in-place on its own (it doesn't show what's left).

Decisions (Kogaa, 2026-12-02):
- Quota data: toktop runs `claude -p /usage` (then reads `~/.claude.json`) and `agy -p /quota` in the background every 5 min, with a 10 s timeout and no stdin. It keeps the last good result with an as-of time and stale marker, and `--offline` turns this off. OpenCode gets "exhausted until" offline from its rate-limit errors. Recorded as [ADR 0004](../../adr/0004-quota-through-vendor-clis.md), which amends the "no network" rule: toktop itself still makes no network calls.
- Both 5h and weekly windows are shown for every harness/group.
- At 0% left toktop shows the state and suggests `fleet-route mark` with one key. It never marks automatically.
- Supports a 60-column tmux split.
- Projects combine ao worktrees into their repo by default.

### Outcomes
1. From the home screen at 80x24, Kogaa reads % left and the reset time for every Claude Code and agy window in under 2 s, and stops opening `/usage` and agy `/quota` for 2 straight weeks.
2. Every quota % matches the vendor's own `/usage` or `/quota` from the same fetch, and is never shown without its as-of time.
3. Every view passes the tui-design clutter audit and renders with no cut-off headers or states at 80x24 and in a 60-column split, guarded by golden-frame tests in CI.

### Scope (epics)
- **quota-left**: See how much quota I have left in every harness (ADR 0004, Claude/agy/OpenCode quota, cockpit home, 0% mark suggestion, `toktop status`).
- **dashboard-redesign**: A dashboard that reads well in every view (shared look and 60-column floor, projects, sessions, headroom, route, per-model view).

### Out of scope (kept for later)
- Burn-rate projection ("limit at ~HH:MM") and sparklines
- OpenCode % left (no source), agy `/credits`
- Marking fleet-route exhausted automatically
- Mouse support and the ratatui 0.30 upgrade
- Rolling worktrees up in `toktop projects --json` (TUI only for now)

### Assumptions and how they're tested
| Assumption | Test |
|---|---|
| The vendor quota formats stay parseable | Fixture tests per format, tolerant parsing, an "unknown" state instead of fake numbers |
| Spawning claude/agy never stalls the dashboard | Background thread, 10 s timeout with kill, closed stdin. Golden test of the stale/error row |
| Polling every 5 min is harmless to vendor rate limits | A cached snapshot shared across instances means at most one fetch per 5 min. Watch for errors in the first week |
| The redesign fixes "horrible" | Kogaa reviews the golden frames at 80x24 and 60 columns in each PR |

### Open questions
- Which `fleet-route mark` key matches each agy quota group (developer verifies in `exhausted-suggest`)
- The time zone of z.ai's reset text in OpenCode errors (developer verifies)
- Whether `toktop projects --json` should also roll up worktrees (Kogaa)

### Sources
tokscale (github.com/junhoyeo/tokscale), ccstatus (docs.rs/crate/ccstatus), Claude-Code-Usage-Monitor (github.com/Maciek-roboblog/Claude-Code-Usage-Monitor), ccusage (github.com/ryoppippi/ccusage), ratatui 0.29 widgets (docs.rs/ratatui/0.29.0), the tui-design skill (exemplar apps, visual patterns, clutter audit). Technical checks were run on this machine on 2026-12-02.

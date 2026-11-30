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
- Linux only. Fully offline: no network, including for pricing.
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

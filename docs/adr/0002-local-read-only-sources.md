# 0002. Read harness data locally, offline and read-only

- Status: accepted. Partly superseded by [ADR 0004](0004-quota-through-vendor-clis.md): the
  "no network calls" line below now means toktop makes none itself, but it may spawn `claude`,
  `agy`, `zai-usage`, `opencode`, `gh`/`curl` (Copilot quota), and `ao` (`session ls/get/history`,
  `project get`) for quota, model-list discovery, and `toktop ao`. The read-only rules stand.
- Date: 2026-11-30
- Brief: [docs/product/toktop/brief.md](../product/toktop/brief.md)

## Context
Usage lives in each harness's local storage. Schemas were checked on this machine on
2026-11-30:

| Harness | Location | Usage fields | Notes |
|---|---|---|---|
| Claude Code | `~/.claude/projects/<slug>/*.jsonl` (≈350 MB, 52 projects) | `message.usage.{input_tokens, output_tokens, cache_creation_input_tokens, cache_read_input_tokens}`, `message.model`, `timestamp`, `cwd`, `sessionId` | One API response is written as several lines (one per content block) with the **same** `message.id` + `requestId` and identical `usage`; count the first and skip the rest. Skip `model == "<synthetic>"`. |
| Antigravity | `~/.gemini/antigravity-{acp,cli}/brain/<conv>/.system_generated/logs/transcript.jsonl` | `type == "PLANNER_RESPONSE"`: `created_at`, `model`, `input_tokens`, `output_tokens`, `cache_read_tokens` | No cache-write and no cwd field; project comes from a workspace-path heuristic. |
| OpenCode | `~/.local/share/opencode/opencode.db` (SQLite, WAL, ≈1 GB) | table `message`, JSON column `data` where `role == "assistant"`: `tokens.{input, output, reasoning, cache.read, cache.write}`, `cost`, `modelID`, `providerID`, `path.cwd`, `time.created` (ms) | `session` also has rolled-up `tokens_*` columns. `session_message` (v2) is empty here; legacy `storage/message/` JSON is gone (only `session_diff`). In-flight messages have zero tokens. |
| GitHub Copilot | `~/.copilot/session-store.db` (SQLite) | table `assistant_usage_events` joined with `sessions`: `model`, `input_tokens`, `output_tokens`, `cache_read_tokens`, `cache_write_tokens`, `created_at`, `session_id`, `sessions.cwd`/`repository` | `input_tokens` includes `cache_read_tokens + cache_write_tokens` (subtracted to obtain uncached input); `output_tokens` already includes `reasoning_tokens`. Opened strictly read-only. |

## Options
1. Parse files/DB directly, read-only, no network.
2. Shell out to each tool (`ccusage`, `opencode stats`) — extra installs, no agy support.

## Decision
Option 1. Open SQLite with `rusqlite` in read-only mode (`SQLITE_OPEN_READ_ONLY`, busy timeout)
so a running OpenCode is never blocked. Never write to any harness directory. No network calls;
pricing is a local table (ADR 0003).

## Consequences
- Parsers must tolerate malformed lines and unknown fields (serde `default`, no `deny_unknown_fields`).
- Tests use small hand-made fixtures under `tests/fixtures/` shaped like the samples above; never
  commit real transcripts (they contain prompts and paths).
- Big inputs make the incremental cache (story `fast-rescan`) necessary for the <1s goal.

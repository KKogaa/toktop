# 0004. Fetch quota by running the vendor CLIs

- **Status:** accepted. Partly supersedes [ADR 0002](0002-local-read-only-sources.md) (its "no network calls" line, for quota and model-list discovery only)
- **Date:** 2026-12-02 (amended 2026-12-07 for `zai-usage`, `agy models`, and `opencode models`; amended 2026-12-13 for GitHub Copilot quota via `gh auth token` + `curl -K -`)
- **Deciders:** Kogaa
- **Brief:** [docs/product/toktop/brief.md](../product/toktop/brief.md), section "Redesign (v2): quota cockpit"
- **Stories:** #57 (epic), #60 Claude Code quota, #61 agy quota, #62 OpenCode "exhausted until", #86 OpenCode real quota via `zai-usage`, #88 available models per subscription (`toktop models`), #89 Agent Orchestrator (`ao`) sessions, GitHub Copilot quota (`feat/copilot-usage`)

## Context
The v2 redesign puts "% left and resets in" for every harness and window on the home screen.
That number isn't in the transcripts ADR 0002 reads. Only the vendors know it.

ADR 0002 says toktop makes "no network calls", and ADR 0003 says prices are never fetched. Both
were written before quota was in scope. Technical discovery on this machine (2026-12-02) found:

| Harness | Command | Cost | Time | Where the result is |
|---|---|---|---|---|
| Claude Code | `claude -p "/usage"` | 0 turns, $0 | ~2.3 s | Rewrites `~/.claude.json`; key `cachedUsageUtilization` holds the 5h and weekly percent and `resets_at`, plus `fetchedAtMs`. Undocumented format. |
| Antigravity | `agy -p "/quota" --output-format json` | 0 turns | ~2.9 s | stdout: `command.data.groups[].buckets[]` with `window` (5h/weekly), `remaining_fraction`, `reset_time`, `disabled`. No local copy. |
| OpenCode | `zai-usage --json` | 0 turns | ~1 s | stdout: `quota.limits[]` (`TOKENS_LIMIT` with unit 3/number 5 for 5h, unit 6/number 1 for weekly; `percentage` used and `nextResetTime` in epoch ms). Reads `$ZAI_API_KEY` or OpenCode's `auth.json` itself; toktop never reads, logs or passes the key. Falls back to offline z.ai 429 rows in `opencode.db` (#62), whose reset text (`... will reset at 2026-12-01 15:00:39`) is UTC+8. |
| GitHub Copilot | `gh auth token [-u <user>]` + `curl -K - https://api.github.com/copilot_internal/user` | 0 turns | <1 s | stdout: `copilot_plan`, `quota_reset_date`, `quota_snapshots.premium_interactions` (`entitlement`, `remaining`, `percent_remaining`, `unlimited`, `overage_permitted`). Token comes from `COPILOT_GITHUB_TOKEN`, `GH_TOKEN`/`GITHUB_TOKEN`, or `gh auth token [-u <user>]` (from `config.toml` `copilot.github_user`), piped via `curl -K -` stdin and closed immediately; never in argv, env, disk, errors, or cache. |

Both commands talk to the vendor with the user's own login. toktop would only start them.

## Options
1. **toktop spawns the vendor CLIs** in the background on a timer and keeps the last good
   result. Pros: one binary, nothing else to install or schedule; fresh numbers for both
   Claude Code and agy; toktop never handles credentials or vendor APIs. Cons: toktop now starts
   other programs that use the network; `claude` rewrites `~/.claude.json` as a side effect;
   relies on undocumented output.
2. **An external refresher** (a systemd user timer or cron script) runs the same commands and
   writes a snapshot that toktop only reads. Pros: toktop stays strictly offline. Cons: a second
   thing to install and keep running; the dashboard shows stale or missing data when it isn't
   set up; the same side effects still happen, just outside toktop.
3. **Read `~/.claude.json` only**, with no spawning. Pros: no new behavior at all. Cons: the
   value is only as fresh as the last interactive `/usage` the user ran, so it's often hours
   old; agy keeps no local copy, so agy gets no quota; doesn't meet outcome 2 of the brief.

## Decision
Option 1. toktop **makes no network calls itself**. For quota and model-list discovery only, it may
spawn exactly these commands, which make their own calls:

Quota:
- `claude -p "/usage"`, then re-read `cachedUsageUtilization` from `~/.claude.json`
- `agy -p "/quota" --output-format json`, then parse its stdout
- `zai-usage --json`, then parse its stdout (falling back to the offline 429 rows in `opencode.db`
  when `zai-usage` is unavailable or fails, or when a fresher 429 beats an older snapshot)
- `gh auth token [-u <user>]` (when `COPILOT_GITHUB_TOKEN`, `GH_TOKEN`, and `GITHUB_TOKEN` are unset)
  and `curl -sS --max-time 10 -w "\n%{http_code}" -K - https://api.github.com/copilot_internal/user`
  for GitHub Copilot monthly premium-request quota; auth headers are piped on stdin and stdin is
  closed immediately so tokens never appear in argv, child environment, disk, errors, or cache.
- `ao session ls --json [--include-terminated]`, `ao session get <id> --json`,
  `ao session history <id>`, and `ao project get <id> --json` for `toktop ao` and the TUI `ao`
  sessions view (#89), cached under `$XDG_CACHE_HOME/toktop/ao.json` and disabled by `--offline`.
  `ao project get --json` includes `.config.env` with plaintext secrets (such as `GH_TOKEN`);
  toktop deserializes only non-secret `agentConfig` fields into a strict struct and never reads,
  stores, caches, logs, or prints `.config.env` or raw stdout on error.

Available models (`toktop models`, #88):
- `agy models`, then parse `<id>\t<display name>` lines from stdout
- `opencode models zai-coding-plan` (or `opencode models` with `--all`), then parse `provider/model` lines from stdout

Harnesses without a list command (Claude Code, GitHub Copilot) are never guessed; `toktop models`
lists only models configured in `fleet-models.json` and models seen in local usage.

Rules every quota and model-list provider follows:

1. **Background only (dashboard).** In the dashboard, spawning runs on a background thread; rendering and
   input never wait on it. `toktop quota` and `toktop models` are the only commands that may fetch
   in the foreground: each reads its cached snapshot first and waits for a fetch only when that
   cache isn't fresh (or `--refresh` is passed to `toktop models`), bounded by the timeout. Every
   other command (for example `toktop status`, #65) only reads the cache and never spawns.
2. **Bounded intervals.** Quota refreshes every 5 minutes by default (plus once at startup when
   there's no fresh snapshot). Model lists refresh at most once every 24 hours (unless `--refresh`
   is passed). The interval is a setting, not a hard-coded constant.
3. **10 s timeout, then kill.** A command still running after 10 s is killed and reaped, and
   the fetch counts as failed. Each command runs in its own process group and the whole group is
   killed, so nothing it started survives. If toktop itself dies first, the kernel kills the
   command (`PR_SET_PDEATHSIG`). Processes the command itself started are not covered then: this
   includes Ctrl-C and terminal hangup (`tmux kill-server`), which no longer reach the command's own
   process group.
4. **stdin closed.** Interactive commands get a null stdin, so a login or confirmation prompt can't
   hang them; `curl -K -` receives its fixed header config on a piped stdin that is written and
   closed immediately so it cannot hang either. stdout and stderr are captured, never passed to the
   terminal.
   **No browser.** A vendor CLI that believes it is signed out tries to open one, so commands run
   without `DISPLAY`/`WAYLAND_DISPLAY`, with `BROWSER=true` and `XDG_CURRENT_DESKTOP=X-Generic` (so
   `xdg-open` honours `BROWSER`). A command that prints a sign-in link is reported as needing a
   login.
5. **Last good result kept, with its as-of time.** A failed fetch (binary missing, timeout,
   non-zero exit, login needed, unparseable output) keeps the previous snapshot, marks it
   stale and shows the error. A snapshot older than 3× the interval is stale even without an
   error. A quota % is never shown without its as-of time, and a failure is never shown as 0%
   or 100%: unknown stays unknown.
6. **`--offline` disables CLI spawning.** With it, toktop and every subcommand start none of
   `claude`, `agy`, `zai-usage`, `opencode`, `gh`, `curl`, or `ao`. Claude Code quota is read from
   `~/.claude.json` only, agy and Copilot quotas show as unknown unless cached, OpenCode uses its
   cached `zai-usage` snapshot or falls back to its offline DB source (#62), and `toktop models`
   uses its last cached model lists plus `fleet-models.json` and local usage.
   Everything else is unaffected: local logs are still read, and `fleet-route mark`
   (ADR 0003, #64) still runs, because it is not a quota, model-list, or `ao` session fetch.
7. **One fetch attempt per interval across instances.** Quota snapshots live in
   `$XDG_CACHE_HOME/toktop/quota.json` (fallback `~/.cache/toktop/quota.json`), model lists live
   in `$XDG_CACHE_HOME/toktop/models.json` (fallback `~/.cache/toktop/models.json`), and `ao`
   session snapshots live in `$XDG_CACHE_HOME/toktop/ao.json` (fallback `~/.cache/toktop/ao.json`);
   all record the last good result and the time of the last attempt. Before spawning, toktop re-reads
   its cache and skips the fetch while the last attempt, successful or not, is younger than the
   interval (unless `--refresh` is passed to `toktop models` or `--include-terminated` upgrades a
   non-terminated `ao` cache). So several toktop windows don't multiply calls, and a missing binary
   or an expired login isn't retried, with a 10 s wait, on every start. Quota fetches also take a
   non-blocking per-harness lock (`quota.<harness>.lock`, next to `quota.json`), so only one runs
   at a time; other instances serve the cache.
8. **Read only what's needed.** Parse only the required keys; never read, store or print account,
   OAuth, API key or token fields from `~/.claude.json`, the agy output, `zai-usage`, OpenCode's
   `auth.json`, GitHub Copilot `/copilot_internal/user` or `gh auth token`, or `ao project get --json` (`.config.env`).

## Consequences
- **Harness-side write.** Running `claude` rewrites `~/.claude.json` (it updates
  `cachedUsageUtilization` and may touch other keys). toktop causes that write but doesn't
  perform it. toktop itself still never writes harness files or `fleet-route.json`
  (ADR 0002, ADR 0003); it writes only under its own cache directory. If a vendor CLI records
  the quota call as a session, that session has no token usage, so totals don't change.
- **ADR 0002 is partly superseded**: its "no network calls" line now reads "toktop makes no
  network calls itself; ADR 0004 lets it spawn `claude`, `agy`, `zai-usage`, `opencode`, `gh`,
  `curl`, and `ao` for quota, model-list discovery, and `toktop ao`". Its read-only rules stand.
  ADR 0003 is unchanged: prices are never fetched.
- **Fragile formats.** Both outputs are undocumented. Parsers are tolerant (unknown keys
  ignored, missing fields shown as unknown) and covered by synthetic fixture tests, including
  a malformed one.
- **Tests never spawn the real CLIs.** The command runner is injectable, and tests use fake
  executables or fixtures in a temp dir, so CI needs neither binary nor a login.
- **Vendor rate limits.** At most one fetch per harness per interval. Watch for errors in the
  first week. If the vendors object, raise the interval or switch to option 2 without changing
  the snapshot format.
- **OpenCode** uses `zai-usage --json` for real percentages and reset times (#86) and keeps the
  offline 429 DB source (#62) as its fallback and fresher-429 override.
- Revisit if a vendor ships a documented quota API or a local file that agy keeps up to date.

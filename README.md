# toktop

`top` for your coding-agent tokens. One terminal dashboard and CLI for Claude Code,
Antigravity (agy) and OpenCode usage: tokens per model and time window, estimated cost, cache
efficiency, fleet-route headroom and routing.

Personal tool, Linux only, fully offline.

## Run it
```bash
cargo run                       # live dashboard (1-5 window, h headroom, q to quit)
cargo run -- summary            # text report: totals for 5h, 24h, 7d, 30d and all time
cargo run -- summary --window 5h  # one window only (5h, 24h, 7d, 30d, all)
cargo run -- summary --json     # JSON for scripts
cargo install --path . --locked # install the binary
```
All commands are in the [AGENTS.md](AGENTS.md#commands) table.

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

## Status
Early: `summary` counts Claude Code, agy and OpenCode tokens per harness and model, and totals
them per time window (5h, 24h, 7d, 30d, all). The text report adds an estimated USD cost from
built-in list prices (`src/pricing/`); models with no known price show `n/a` and are left out
of the totals (marked `*`). It also shows the cache hit ratio (`cache %` = cache-r / (input +
cache-r)) and the estimated USD `saved` by cache reads (cache-r x (input price - cache-read
price)) per model, per harness total and per window; a cache field a harness never reports
(agy has no cache-write) shows `n/a`, not `0`. Features land story by story from
the [toktop project board](https://github.com/users/KKogaa/projects).

## Docs
- [Product brief](docs/product/toktop/brief.md) and [backlog](docs/product/toktop/backlog.json)
- [Architecture decisions](docs/adr/)

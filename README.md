# toktop

`top` for your coding-agent tokens. One terminal dashboard and CLI for Claude Code,
Antigravity (agy) and OpenCode usage: tokens per model and time window, estimated cost, cache
efficiency, fleet-route headroom and routing.

Personal tool, Linux only, fully offline.

## Run it
```bash
cargo run                       # live dashboard (q to quit)
cargo run -- summary            # text report: totals for 5h, 24h, 7d, 30d and all time
cargo run -- summary --window 5h  # one window only (5h, 24h, 7d, 30d, all)
cargo run -- summary --json     # JSON for scripts
cargo install --path . --locked # install the binary
```
All commands are in the [AGENTS.md](AGENTS.md#commands) table.

## Status
Early: `summary` counts Claude Code, agy and OpenCode tokens per harness and model, and totals
them per time window (5h, 24h, 7d, 30d, all). The text report adds an estimated USD cost from
built-in list prices (`src/pricing/`); models with no known price show `n/a` and are left out
of the totals. Features land story by story from
the [toktop project board](https://github.com/users/KKogaa/projects).

## Docs
- [Product brief](docs/product/toktop/brief.md) and [backlog](docs/product/toktop/backlog.json)
- [Architecture decisions](docs/adr/)

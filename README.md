# toktop

`top` for your coding-agent tokens. One terminal dashboard and CLI for Claude Code,
Antigravity (agy) and OpenCode usage: tokens per model and time window, estimated cost, cache
efficiency, fleet-route headroom and routing.

Personal tool, Linux only, fully offline.

## Run it
```bash
cargo run                       # live dashboard (q to quit)
cargo run -- summary            # text report
cargo run -- summary --json     # JSON for scripts
cargo install --path . --locked # install the binary
```
All commands are in the [AGENTS.md](AGENTS.md#commands) table.

## Status
Walking skeleton: detects which harnesses have local data. Features land story by story from
the [toktop project board](https://github.com/users/KKogaa/projects).

## Docs
- [Product brief](docs/product/toktop/brief.md) and [backlog](docs/product/toktop/backlog.json)
- [Architecture decisions](docs/adr/)

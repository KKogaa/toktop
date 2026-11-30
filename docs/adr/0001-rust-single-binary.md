# 0001. Rust single binary with ratatui and clap

- Status: accepted
- Date: 2026-11-30
- Brief: [docs/product/toktop/brief.md](../product/toktop/brief.md)

## Context
toktop is a personal, Linux-only TUI + CLI that must report in under 1s and build on the
installed toolchain (rustc 1.81.0). The user asked for Rust.

## Options
1. **Rust, ratatui 0.29 + crossterm 0.28 + clap 4.5, one crate** — fast, single static-ish binary.
2. Rust with a workspace of crates (core/cli/tui) — cleaner seams, more ceremony for one user.
3. Node/TS like `fleet-route` — easy reuse, slower start, not what the user asked for.

## Decision
Option 1. One crate, library + thin binary (`src/lib.rs`, `src/main.rs`) so integration tests
call the same code. Toolchain pinned with `rust-toolchain.toml` (1.81.0) and
`rust-version = "1.81"`. ratatui 0.30+ needs rustc 1.88, so stay on 0.29 until the toolchain is
upgraded (a new ADR).

## Consequences
- `cargo build --release` gives one binary to drop in `~/.local/bin`.
- Dependencies must keep MSRV ≤ 1.81; pin with `=` when a newer patch raises it.
- Split into a workspace later only if compile times or module coupling demand it.

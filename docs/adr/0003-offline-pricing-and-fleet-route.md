# 0003. Offline pricing table, fleet-route as the only writer of its state

- Status: accepted; the pricing decision is partly superseded by [ADR 0005](0005-api-equivalent-pricing.md)
- Date: 2026-11-30
- Brief: [docs/product/toktop/brief.md](../product/toktop/brief.md)

## Context
Cost estimates need per-model prices, and many model ids are plan aliases
(`gemini-4-neon-*`, `claude-opus-5-5-*`, `zai-coding-plan/glm-*`) that public price feeds don't
know. toktop also shows and toggles fleet-route's exhausted marks.

## Decision
- Prices: built-in table compiled into the binary, overridden by
  `~/.config/toktop/pricing.toml` with glob patterns (most specific match wins). Unknown models
  show `n/a`, never `$0`. API-equivalent prices for subscription and local/free model IDs are
  defined in ADR 0005. No network fetch.
- fleet-route: read `fleet-models.json` (path from `$TOKTOP_FLEET_MODELS`, default
  `~/.aiglobal/fleet-models.json`) and `~/.local/state/dotagents/fleet-route.json`
  (`$XDG_STATE_HOME` aware). Changes go through `fleet-route mark <harness> exhausted|ok`; toktop
  never writes those files.
- Route preview mirrors `dotagents/bin/fleet-route` logic, guarded by golden tests against its
  `pick --json` output.

## Consequences
- Prices need a manual refresh in the built-in table or pricing.toml.
- If fleet-route's state format changes, toktop's reader must follow; the golden tests catch drift.

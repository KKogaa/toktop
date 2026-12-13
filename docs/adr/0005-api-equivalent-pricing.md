# 0005. API-equivalent pricing for subscription models

- Status: accepted
- Date: 2026-12-13
- Brief: [docs/product/toktop/brief.md](../product/toktop/brief.md)
- Supersedes: the pricing-alias decision in [ADR 0003](0003-offline-pricing-and-fleet-route.md)

## Context
Usage logs include model IDs supplied through coding subscriptions, provider aliases, and
free/local routes. Leaving every ID without a direct API price as `n/a` makes cost reports
incomplete even when a public API-equivalent list price is available.

## Decision
- Keep prices local and offline: use the compiled built-in table, then `pricing.toml` overrides
  with the existing most-specific-match rule. Do not fetch prices over the network.
- Price subscription and provider-alias model IDs at their public API-equivalent list rates.
  These are estimates, not the user's subscription charge; label them as API-equivalent estimates.
- Treat explicit free/local model patterns as `$0`. Unknown IDs without a configured price remain
  `n/a` and are excluded from totals.
- Record each built-in source, its check date, and any third-party or promotional qualification
  beside the relevant price group. Refresh time-sensitive rates manually.
- Normalize dotted Claude model versions and ignore known provider prefixes for lookup only; retain
  the original model ID in reports.

## Consequences
- Cost reports cover the known model IDs in local usage without changing how usage is collected.
- Public list prices and promotional schedules can change; built-in rates may need manual updates.
- Estimates do not represent subscription billing, vendor discounts, or every context/tier variant.

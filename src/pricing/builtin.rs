//! Built-in price table compiled into the binary (ADR 0003).
//!
//! Prices are USD per million tokens. Only list prices with a public source are included;
//! plan aliases with no per-token price (`gemini-4-neon-*`, `gemini-4-hydrogen-*`,
//! `zai-coding-plan/glm-*`) are left out on purpose so they show `n/a`.
//!
//! Source for every entry: Anthropic API pricing, "Model pricing" table,
//! <https://platform.claude.com/docs/en/about-claude/pricing> (checked 2026-11-30).
//! `cache_write` is the 5-minute cache write rate: usage logs report one cache-write count
//! without its duration, so 1-hour writes (2x input) are under-estimated.

use super::{Price, PriceEntry};

const fn price(input: f64, cache_write: f64, cache_read: f64, output: f64) -> Price {
    Price {
        input,
        output,
        cache_read,
        cache_write,
    }
}

const fn entry(model: &'static str, price: Price) -> PriceEntry {
    PriceEntry { model, price }
}

pub const BUILTIN_PRICES: &[PriceEntry] = &[
    entry("claude-fable-5-2", price(8.0, 10.0, 0.20, 40.0)),
    entry("claude-mythos-5-2", price(8.0, 10.0, 0.20, 40.0)),
    entry("claude-fable-5-1", price(10.0, 12.50, 0.25, 50.0)),
    entry("claude-mythos-5-1", price(10.0, 12.50, 0.25, 50.0)),
    entry("claude-fable-5", price(10.0, 12.50, 1.0, 50.0)),
    entry("claude-mythos-5", price(10.0, 12.50, 1.0, 50.0)),
    entry("claude-opus-5-5", price(4.0, 5.0, 0.20, 20.0)),
    entry("claude-opus-5", price(5.0, 6.25, 0.50, 25.0)),
    entry("claude-opus-4-8", price(5.0, 6.25, 0.50, 25.0)),
    entry("claude-opus-4-7", price(5.0, 6.25, 0.50, 25.0)),
    entry("claude-opus-4-6", price(5.0, 6.25, 0.50, 25.0)),
    entry("claude-opus-4-5", price(5.0, 6.25, 0.50, 25.0)),
    entry("claude-opus-4-1", price(15.0, 18.75, 1.50, 75.0)),
    entry("claude-opus-4", price(15.0, 18.75, 1.50, 75.0)),
    entry("claude-sonnet-5-5", price(2.0, 2.50, 0.10, 10.0)),
    entry("claude-sonnet-5", price(2.0, 2.50, 0.20, 10.0)),
    entry("claude-sonnet-4-6", price(3.0, 3.75, 0.30, 15.0)),
    entry("claude-sonnet-4-5", price(3.0, 3.75, 0.30, 15.0)),
    entry("claude-sonnet-4", price(3.0, 3.75, 0.30, 15.0)),
    // Prompts up to 100K tokens; longer prompts cost 5x, so this is a lower bound.
    entry("claude-haiku-5-5", price(0.10, 0.125, 0.01, 0.50)),
    entry("claude-haiku-4-5", price(1.0, 1.25, 0.10, 5.0)),
];

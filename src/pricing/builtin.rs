//! Built-in API-equivalent price estimates compiled into the binary (ADR 0005).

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
    // Anthropic API pricing, "Model pricing" table,
    // https://platform.claude.com/docs/en/about-claude/pricing (checked 2026-11-30).
    // cache_write is the 5-minute rate; usage logs omit cache duration, underestimating
    // 1-hour writes (2x input).
    // Prompts up to 100K tokens; longer prompts cost 5x, so this is a lower bound.
    entry("claude-haiku-5-5", price(0.10, 0.125, 0.01, 0.50)),
    entry("claude-haiku-4-5", price(1.0, 1.25, 0.10, 5.0)),
    // Google Gemini API standard prices, https://ai.google.dev/gemini-api/docs/pricing
    // (checked 2026-12-13). Cache writes use input rates; Gemini 4 changes to 1.25x input
    // on 2027-01-12.
    entry("gemini-4-carbon", price(4.0, 4.0, 0.20, 20.0)),
    entry("gemini-4-argon", price(4.0, 4.0, 0.20, 20.0)),
    // Third-party API-equivalent rates: https://vdf.ai/blog/gemini-4-neon/ and
    // https://convly.ai/model/gemini-4-hydrogen/ (checked 2026-12-13).
    entry("gemini-4-neon", price(3.0, 3.0, 0.15, 15.0)),
    entry("gemini-4-hydrogen", price(1.5, 1.5, 0.075, 7.5)),
    entry("gemini-pro-orchestrator-neon", price(3.0, 3.0, 0.15, 15.0)),
    entry("gemini-flash-worker-agy", price(1.5, 1.5, 0.075, 7.5)),
    // Introductory rates through 2026-12-31; https://ai.google.dev/gemini-api/docs/pricing
    // (checked 2026-12-13). Standard rates become $1.50/$7.50 on 2027-01-01.
    entry("gemini-3.8-flash", price(0.75, 0.75, 0.075, 3.75)),
    entry("gemini-3.5-flash-lite", price(0.30, 0.30, 0.03, 2.50)),
    // Z.ai API prices, https://docs.z.ai/guides/overview/pricing (checked 2026-12-13);
    // GLM-5.4 is third-party reported: https://llmgateway.io/models/glm-5.4.
    entry("glm-5.1", price(1.40, 1.40, 0.26, 4.40)),
    entry("glm-5.2", price(1.40, 1.40, 0.26, 4.40)),
    entry("glm-5.3", price(1.40, 1.40, 0.26, 4.40)),
    entry("glm-5.4", price(1.40, 1.40, 0.26, 4.40)),
    entry("glm-5.3-flash", price(0.15, 0.15, 0.03, 0.50)),
    entry("glm-5-turbo", price(1.20, 1.20, 0.24, 4.00)),
    // OpenAI standard tier for prompts under 272K tokens, with cache writes at input price.
    // https://developers.openai.com/api/docs/pricing (checked 2026-12-13).
    entry("gpt-6-luna", price(0.10, 0.10, 0.01, 0.50)),
    entry("gpt-6.1-terra", price(1.0, 1.0, 0.10, 5.0)),
    entry("gpt-6.2-sol", price(2.0, 2.0, 0.20, 10.0)),
    entry("gpt-6.3-astra", price(8.0, 8.0, 0.80, 40.0)),
    entry("gpt-5.6-luna", price(0.20, 0.20, 0.02, 1.20)),
    entry("gpt-5.6-terra", price(2.0, 2.0, 0.20, 12.0)),
    entry("gpt-5.6-sol", price(5.0, 5.0, 0.50, 30.0)),
    entry("gpt-5.3-codex", price(1.75, 1.75, 0.175, 14.0)),
    // Third-party Microsoft MAI Code 2 promotional rates through 2027-05-17, then about 2x.
    // https://llmlearner.com/models/mai-code-2/pricing (checked 2026-12-13).
    entry("mai-code-2", price(0.50, 0.50, 0.025, 2.50)),
    entry("mai-code-2-flash", price(0.05, 0.05, 0.005, 0.25)),
    // Free OpenCode model names follow https://opencode.ai/docs/models/; Gemma4 and Bonsai
    // are free/local route IDs. Checked 2026-12-13; these are $0, not unknown.
    entry("opencode/*-free", price(0.0, 0.0, 0.0, 0.0)),
    entry("openai/gemma4:*", price(0.0, 0.0, 0.0, 0.0)),
    entry("bonsai/*", price(0.0, 0.0, 0.0, 0.0)),
];

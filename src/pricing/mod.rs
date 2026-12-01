//! Estimated USD cost from per-model token prices (ADR 0003).
//!
//! Prices come from the built-in table in [`builtin`]. A model with no matching price has no
//! cost (`None`), never `$0`, so callers can show `n/a` and leave it out of totals.

mod builtin;

use std::collections::BTreeSet;

use crate::usage::UsageTotals;

pub use builtin::BUILTIN_PRICES;

const TOKENS_PER_PRICE_UNIT: f64 = 1_000_000.0;

/// USD per million tokens for each token kind.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

impl Price {
    /// Cost of `totals`, each token kind at its own rate.
    pub fn cost_usd(&self, totals: &UsageTotals) -> f64 {
        (totals.input as f64 * self.input
            + totals.output as f64 * self.output
            + totals.cache_read as f64 * self.cache_read
            + totals.cache_write as f64 * self.cache_write)
            / TOKENS_PER_PRICE_UNIT
    }
}

/// A price for a model id and the ids derived from it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PriceEntry {
    pub model: &'static str,
    pub price: Price,
}

/// Built-in price for `model`, or `None` when it has no known price.
pub fn builtin_price(model: &str) -> Option<Price> {
    lookup(BUILTIN_PRICES, model)
}

/// Most specific entry in `table` covering `model`.
///
/// An entry covers its own id and ids that extend it with a `-` suffix that is not a
/// version number, so `claude-opus-5-5` covers `claude-opus-5-5-high` and
/// `claude-opus-4` covers `claude-opus-4-20250514` but not `claude-opus-4-8`. An
/// `anthropic/` provider prefix (OpenCode) is ignored.
pub fn lookup(table: &[PriceEntry], model: &str) -> Option<Price> {
    let model = model.strip_prefix("anthropic/").unwrap_or(model);
    table
        .iter()
        .filter(|entry| covers(entry.model, model))
        .max_by_key(|entry| entry.model.len())
        .map(|entry| entry.price)
}

fn covers(pattern: &str, model: &str) -> bool {
    let Some(rest) = model.strip_prefix(pattern) else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    let Some(suffix) = rest.strip_prefix('-') else {
        return false;
    };
    let segment = suffix.split('-').next().unwrap_or_default();
    let is_version =
        !segment.is_empty() && segment.len() <= 2 && segment.bytes().all(|b| b.is_ascii_digit());
    !is_version
}

/// Running estimated cost over priced models, remembering the models left out.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CostEstimate {
    pub usd: f64,
    pub unpriced: BTreeSet<String>,
}

impl CostEstimate {
    /// Add one model's tokens; returns its cost, or `None` when it has no known price.
    pub fn add(&mut self, model: &str, totals: &UsageTotals) -> Option<f64> {
        match builtin_price(model) {
            Some(price) => {
                let cost = price.cost_usd(totals);
                self.usd += cost;
                Some(cost)
            }
            None => {
                self.unpriced.insert(model.to_string());
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn price_of(model: &str) -> Option<f64> {
        builtin_price(model).map(|p| p.input)
    }

    #[test]
    fn effort_suffixes_and_snapshots_share_the_family_price() {
        assert_eq!(price_of("claude-opus-5-5"), Some(4.0));
        assert_eq!(price_of("claude-opus-5-5-high"), Some(4.0));
        assert_eq!(price_of("claude-opus-5-5-low"), Some(4.0));
        assert_eq!(price_of("claude-sonnet-4-5-20250929"), Some(3.0));
        assert_eq!(price_of("claude-opus-4-20250514"), Some(15.0));
    }

    #[test]
    fn a_shorter_entry_never_claims_a_newer_version() {
        assert_eq!(price_of("claude-opus-4-8"), Some(5.0));
        assert_eq!(price_of("claude-opus-4-1-20250805"), Some(15.0));
        assert_eq!(price_of("claude-opus-4-9"), None);
        assert_eq!(price_of("claude-sonnet-5-9"), None);
        assert_eq!(price_of("claude-opus-55"), None);
    }

    #[test]
    fn anthropic_provider_prefix_is_ignored() {
        assert_eq!(price_of("anthropic/claude-sonnet-4"), Some(3.0));
    }

    #[test]
    fn plan_aliases_have_no_price() {
        for model in [
            "gemini-4-neon-high",
            "gemini-4-hydrogen-low",
            "gemini-3-pro",
            "zai-coding-plan/glm-4.5",
            "glm-4.5",
        ] {
            assert_eq!(builtin_price(model), None, "{model}");
        }
    }

    #[test]
    fn every_builtin_entry_is_unique_and_positive() {
        let mut seen = BTreeSet::new();
        for entry in BUILTIN_PRICES {
            assert!(seen.insert(entry.model), "duplicate {}", entry.model);
            let p = entry.price;
            assert!(p.input > 0.0 && p.output > 0.0 && p.cache_read > 0.0 && p.cache_write > 0.0);
            assert_eq!(builtin_price(entry.model), Some(p), "{}", entry.model);
        }
    }
}

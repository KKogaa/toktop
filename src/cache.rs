//! Cache efficiency: hit ratio and estimated USD saved by cache reads.
//!
//! Which cache fields a harness reports is a property of its log format, not of the
//! usage seen, so a harness that never reports a field shows `n/a`, never `0`.

use crate::pricing::{Price, Prices};
use crate::sources::Harness;
use crate::usage::UsageTotals;

const TOKENS_PER_PRICE_UNIT: f64 = 1_000_000.0;

/// Cache token fields a harness writes to its logs (ADR 0002).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheFields {
    pub read: bool,
    pub write: bool,
}

impl CacheFields {
    pub fn of(harness: Harness) -> Self {
        match harness {
            Harness::ClaudeCode | Harness::Opencode => CacheFields {
                read: true,
                write: true,
            },
            // PLANNER_RESPONSE has `cache_read_tokens` but no cache-write field.
            Harness::Agy => CacheFields {
                read: true,
                write: false,
            },
        }
    }

    /// Fields for totals that mix `harnesses`. A hit ratio needs every harness to report
    /// cache reads, or the input of the others would dilute it; a cache-write sum only
    /// needs one harness that reports writes.
    pub fn across(harnesses: &[Harness]) -> Self {
        CacheFields {
            read: harnesses.iter().all(|&h| Self::of(h).read),
            write: harnesses.iter().any(|&h| Self::of(h).write),
        }
    }
}

/// Share of prompt tokens served from cache: `cache_read / (input + cache_read)`, in `0..=1`.
/// `None` when there are no input or cache-read tokens.
pub fn hit_ratio(totals: &UsageTotals) -> Option<f64> {
    let prompt = totals.input + totals.cache_read;
    (prompt > 0).then(|| totals.cache_read as f64 / prompt as f64)
}

/// USD saved by reading `totals.cache_read` tokens from cache instead of as input.
pub fn saved_usd(price: &Price, totals: &UsageTotals) -> f64 {
    totals.cache_read as f64 * (price.input - price.cache_read) / TOKENS_PER_PRICE_UNIT
}

/// [`saved_usd`] at the effective price of `model`; `None` when it has no known price.
pub fn model_saved_usd(prices: &Prices, model: &str, totals: &UsageTotals) -> Option<f64> {
    prices.price(model).map(|price| saved_usd(&price, totals))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(input: u64, cache_read: u64) -> UsageTotals {
        UsageTotals {
            input,
            output: 7,
            cache_read,
            cache_write: 11,
        }
    }

    #[test]
    fn hit_ratio_is_cache_reads_over_prompt_tokens() {
        assert_eq!(hit_ratio(&prompt(1_000, 3_000)), Some(0.75));
        assert_eq!(hit_ratio(&prompt(1_000, 0)), Some(0.0));
        assert_eq!(hit_ratio(&prompt(0, 500)), Some(1.0));
    }

    #[test]
    fn no_prompt_tokens_has_no_ratio_rather_than_zero() {
        assert_eq!(hit_ratio(&prompt(0, 0)), None);
    }

    #[test]
    fn savings_are_cache_reads_at_input_minus_cache_read_price() {
        // claude-opus-5-5: $4 input, $0.20 cache read per million tokens.
        let saved =
            model_saved_usd(&Prices::builtin(), "claude-opus-5-5", &prompt(1, 3_000_000)).unwrap();
        assert!((saved - 11.4).abs() < 1e-9, "{saved}");
        assert_eq!(
            model_saved_usd(&Prices::builtin(), "claude-opus-5-5", &prompt(1_000_000, 0)),
            Some(0.0)
        );
    }

    #[test]
    fn unpriced_model_has_no_savings() {
        assert_eq!(
            model_saved_usd(&Prices::builtin(), "mystery-model-1", &prompt(1, 1_000)),
            None
        );
    }

    #[test]
    fn agy_reports_cache_reads_but_not_writes() {
        assert_eq!(
            CacheFields::of(Harness::Agy),
            CacheFields {
                read: true,
                write: false
            }
        );
        for h in [Harness::ClaudeCode, Harness::Opencode] {
            assert_eq!(
                CacheFields::of(h),
                CacheFields {
                    read: true,
                    write: true
                }
            );
        }
    }

    #[test]
    fn mixed_totals_need_every_harness_for_reads_and_any_for_writes() {
        assert_eq!(
            CacheFields::across(&[Harness::Agy]),
            CacheFields::of(Harness::Agy)
        );
        assert_eq!(
            CacheFields::across(&Harness::ALL),
            CacheFields {
                read: true,
                write: true
            }
        );
    }
}

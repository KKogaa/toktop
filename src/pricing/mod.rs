//! Estimated USD cost from per-model token prices (ADR 0005).
//!
//! Prices come from `pricing.toml` overrides ([`overrides`]) first, then the built-in table
//! in [`builtin`]. A model with no matching price has no
//! cost (`None`), never `$0`, so callers can show `n/a` and leave it out of totals.

mod builtin;
mod overrides;

use std::borrow::Cow;
use std::collections::BTreeSet;

use crate::usage::UsageTotals;

pub use builtin::BUILTIN_PRICES;
pub use overrides::{config_path, resolve_config_path, LoadError};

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

/// One `pricing.toml` entry: a model-id glob and its price.
#[derive(Debug, Clone, PartialEq)]
pub struct Override {
    pub pattern: String,
    pub price: Price,
}

/// Effective prices: `pricing.toml` overrides first, then the built-in table.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Prices {
    overrides: Vec<Override>,
}

impl Prices {
    /// The built-in table with no overrides.
    pub fn builtin() -> Self {
        Self::default()
    }

    /// Built-in prices with `overrides` on top, in file order.
    pub fn with_overrides(overrides: Vec<Override>) -> Self {
        Self { overrides }
    }

    /// Price of `model`: the most specific matching override, else the built-in price.
    pub fn price(&self, model: &str) -> Option<Price> {
        best_match(
            self.overrides.iter().map(|o| (o.pattern.as_str(), o.price)),
            model,
        )
        .or_else(|| builtin_price(model))
    }
}

/// Built-in price for `model`, or `None` when it has no known price.
pub fn builtin_price(model: &str) -> Option<Price> {
    lookup(BUILTIN_PRICES, model)
}

/// Most specific entry in `table` covering `model`; see [`covers`].
pub fn lookup(table: &[PriceEntry], model: &str) -> Option<Price> {
    best_match(table.iter().map(|e| (e.model, e.price)), model)
}

/// Most specific pattern covering `model`: the most literal (non-wildcard) characters,
/// then a pattern without `*`, then the most `?` wildcards, then the later entry.
fn best_match<'a>(entries: impl Iterator<Item = (&'a str, Price)>, model: &str) -> Option<Price> {
    let normalized = normalize_claude_model(model);
    let bare = provider_model(model).map(normalize_claude_model);
    entries
        .enumerate()
        .filter(|(_, (pattern, _))| {
            covers(pattern, model)
                || covers(pattern, normalized.as_ref())
                || bare
                    .as_ref()
                    .is_some_and(|bare| covers(pattern, bare.as_ref()))
        })
        .max_by_key(|(index, (pattern, _))| {
            (
                literal_len(pattern),
                !pattern.contains('*'),
                pattern.chars().filter(|&c| c == '?').count(),
                *index,
            )
        })
        .map(|(_, (_, price))| price)
}

fn provider_model(model: &str) -> Option<&str> {
    let (provider, model) = model.split_once('/')?;
    matches!(
        provider,
        "anthropic" | "zai-coding-plan" | "opencode" | "zai" | "openai" | "google"
    )
    .then_some(model)
}

fn normalize_claude_model(model: &str) -> Cow<'_, str> {
    let claude_model = provider_model(model).unwrap_or(model);
    if claude_model.starts_with("claude-") && claude_model.contains('.') {
        Cow::Owned(claude_model.replace('.', "-"))
    } else {
        Cow::Borrowed(model)
    }
}

fn literal_len(pattern: &str) -> usize {
    pattern.chars().filter(|c| !matches!(c, '*' | '?')).count()
}

fn covers(pattern: &str, model: &str) -> bool {
    glob_match(pattern, model)
        || model
            .match_indices('-')
            .any(|(i, _)| family_suffix(&model[i + 1..]) && glob_match(pattern, &model[..i]))
}

/// `suffix` (after a `-`) names a variant, not a newer version like `8` or `8-1`.
fn family_suffix(suffix: &str) -> bool {
    let segment = suffix.split('-').next().unwrap_or_default();
    let is_version =
        !segment.is_empty() && segment.len() <= 2 && segment.bytes().all(|b| b.is_ascii_digit());
    !is_version
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        match p.get(pi) {
            Some('*') => {
                star = Some((pi, ti));
                pi += 1;
            }
            Some(&c) if c == '?' || c == t[ti] => {
                pi += 1;
                ti += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    pi = sp + 1;
                    ti = st + 1;
                    star = Some((sp, st + 1));
                }
                None => return false,
            },
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// Running estimated cost over priced models, remembering the models left out.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CostEstimate {
    pub usd: f64,
    pub unpriced: BTreeSet<String>,
}

impl CostEstimate {
    /// Add one model's tokens; returns its cost, or `None` when it has no known price.
    pub fn add(&mut self, prices: &Prices, model: &str, totals: &UsageTotals) -> Option<f64> {
        match prices.price(model) {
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
    fn provider_prefixes_are_ignored() {
        for (model, expected) in [
            ("anthropic/claude-sonnet-4", 3.0),
            ("zai-coding-plan/glm-5.3-flash", 0.15),
            ("opencode/glm-5-turbo", 1.20),
            ("zai/glm-5.4", 1.40),
            ("openai/gpt-6-luna", 0.10),
            ("google/gemini-4-neon", 3.0),
        ] {
            assert_eq!(price_of(model), Some(expected), "{model}");
        }
    }

    #[test]
    fn dotted_claude_versions_are_normalized_for_lookup() {
        for (model, expected) in [
            ("claude-haiku-5.5", 0.10),
            ("claude-opus-5.5", 4.0),
            ("claude-haiku-4.5", 1.0),
        ] {
            assert_eq!(price_of(model), Some(expected), "{model}");
        }
    }

    #[test]
    fn new_price_families_cover_effort_suffixes() {
        for (model, expected) in [
            ("gemini-4-neon-high", 3.0),
            ("gemini-4-hydrogen-low", 1.5),
            ("glm-5.2-high", 1.40),
            ("gpt-6.3-astra-low", 8.0),
            ("mai-code-2-flash-high", 0.05),
        ] {
            assert_eq!(price_of(model), Some(expected), "{model}");
        }
    }

    #[test]
    fn free_and_local_model_ids_are_priced_at_zero() {
        for model in [
            "opencode/anthropic/claude-opus-free",
            "openai/gemma4:26b",
            "bonsai/custom-model",
        ] {
            assert_eq!(price_of(model), Some(0.0), "{model}");
        }
    }

    #[test]
    fn unknown_models_have_no_price() {
        for model in ["gemini-3-pro", "zai-coding-plan/glm-4.5", "glm-4.5"] {
            assert_eq!(builtin_price(model), None, "{model}");
        }
    }

    fn rate(input: f64) -> Price {
        Price {
            input,
            output: input * 2.0,
            cache_read: input / 10.0,
            cache_write: input * 1.25,
        }
    }

    fn prices(entries: &[(&str, f64)]) -> Prices {
        Prices::with_overrides(
            entries
                .iter()
                .map(|&(pattern, input)| Override {
                    pattern: pattern.to_owned(),
                    price: rate(input),
                })
                .collect(),
        )
    }

    fn input_of(prices: &Prices, model: &str) -> Option<f64> {
        prices.price(model).map(|p| p.input)
    }

    #[test]
    fn glob_override_prices_a_plan_alias() {
        let p = prices(&[("gemini-4-neon-*", 1.25)]);
        assert_eq!(p.price("gemini-4-neon-preview"), Some(rate(1.25)));
        assert_eq!(input_of(&p, "gemini-4-neon-high"), Some(1.25));
        assert_eq!(input_of(&p, "gemini-4-hydrogen-low"), Some(1.5));
    }

    #[test]
    fn globs_support_star_and_question_mark() {
        assert!(glob_match("gemini-*-high", "gemini-4-neon-high"));
        assert!(glob_match("glm-4.?", "glm-4.5"));
        assert!(glob_match("*", ""));
        assert!(glob_match("a*b*c", "aXbYbZc"));
        assert!(!glob_match("glm-4.?", "glm-4.50"));
        assert!(!glob_match("gemini-*-high", "gemini-4-neon-low"));
    }

    #[test]
    fn override_beats_the_builtin_price() {
        let p = prices(&[("claude-opus-5-5", 9.0)]);
        assert_eq!(input_of(&p, "claude-opus-5-5"), Some(9.0));
        assert_eq!(input_of(&p, "claude-opus-5-5-high"), Some(9.0));
        assert_eq!(input_of(&p, "anthropic/claude-opus-5-5"), Some(9.0));
        // A broad glob still beats a more specific built-in entry.
        let p = prices(&[("claude-*", 7.0)]);
        assert_eq!(input_of(&p, "claude-haiku-4-5"), Some(7.0));
        // Models no override covers keep the built-in price.
        assert_eq!(input_of(&p, "gpt-5"), None);
        assert_eq!(
            input_of(&prices(&[("gemini-*", 1.0)]), "claude-sonnet-4-6"),
            Some(3.0)
        );
    }

    #[test]
    fn literal_override_follows_builtin_family_rules() {
        let p = prices(&[("glm-4", 0.5)]);
        assert_eq!(input_of(&p, "glm-4-air"), Some(0.5));
        assert_eq!(input_of(&p, "glm-4-6"), None);
    }

    #[test]
    fn most_literal_characters_win_among_overrides() {
        let p = prices(&[
            ("gemini-4-neon-high", 3.0),
            ("gemini-*", 1.0),
            ("gemini-4-neon-*", 2.0),
        ]);
        assert_eq!(input_of(&p, "gemini-4-neon-high"), Some(3.0));
        assert_eq!(input_of(&p, "gemini-4-neon-low"), Some(2.0));
        assert_eq!(input_of(&p, "gemini-3-pro"), Some(1.0));
    }

    #[test]
    fn ties_prefer_no_star_then_more_question_marks_then_the_later_entry() {
        // Same literal count: an exact pattern beats a trailing `*` in either order.
        for entries in [
            [("gemini-4-neon*", 1.0), ("gemini-4-neon", 2.0)],
            [("gemini-4-neon", 2.0), ("gemini-4-neon*", 1.0)],
        ] {
            assert_eq!(input_of(&prices(&entries), "gemini-4-neon"), Some(2.0));
        }
        // `?` pins one character, `*` and `**` do not.
        for entries in [
            [("glm-4.?", 2.0), ("glm-4.*", 1.0)],
            [("glm-4.?", 2.0), ("glm-4.**", 1.0)],
            [("glm-4.**", 1.0), ("glm-4.?", 2.0)],
        ] {
            assert_eq!(input_of(&prices(&entries), "glm-4.5"), Some(2.0));
        }
        // Both have a `*` and the same literal count (`gemini-4-`); `*?` has one more `?`.
        let p = prices(&[("gemini-4-*?", 2.0), ("gemini-4-*", 1.0)]);
        assert_eq!(input_of(&p, "gemini-4-pro"), Some(2.0));
        // Same literal count and length: the later entry wins.
        let p = prices(&[("*-pro", 1.0), ("gemi*", 2.0)]);
        assert_eq!(input_of(&p, "gemini-pro"), Some(2.0));
        let p = prices(&[("gemi*", 2.0), ("*-pro", 1.0)]);
        assert_eq!(input_of(&p, "gemini-pro"), Some(1.0));
    }

    #[test]
    fn cost_uses_all_four_override_rates() {
        let p = prices(&[("gemini-4-neon-*", 2.0)]);
        let totals = UsageTotals {
            input: 1_000_000,
            output: 1_000_000,
            cache_read: 1_000_000,
            cache_write: 1_000_000,
        };
        let mut estimate = CostEstimate::default();
        // 2 input + 4 output + 0.2 cache read + 2.5 cache write.
        let cost = estimate.add(&p, "gemini-4-neon-preview", &totals).unwrap();
        assert!((cost - 8.7).abs() < 1e-9, "{cost}");
        assert!(estimate.unpriced.is_empty());
    }

    #[test]
    fn every_builtin_entry_is_unique_and_nonnegative() {
        let mut seen = BTreeSet::new();
        for entry in BUILTIN_PRICES {
            assert!(seen.insert(entry.model), "duplicate {}", entry.model);
            let p = entry.price;
            assert!(
                [p.input, p.output, p.cache_read, p.cache_write]
                    .into_iter()
                    .all(|rate| rate.is_finite() && rate >= 0.0),
                "{}",
                entry.model
            );
            assert_eq!(builtin_price(entry.model), Some(p), "{}", entry.model);
        }
    }
}

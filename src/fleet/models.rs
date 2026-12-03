//! Reader for fleet-route's `fleet-models.json`: which models each harness may use, its quota
//! pools and its usage limits.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Context;
use serde::Deserialize;

use crate::usage::Window;

/// Warning fraction of a limit when the config sets no `threshold` (fleet-route's default).
pub const DEFAULT_THRESHOLD: f64 = 0.8;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct FleetModels {
    /// Model globs each harness may route to, keyed by harness name.
    #[serde(default)]
    pub allowed: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub harnesses: BTreeMap<String, HarnessConfig>,
    /// Named routing roles (`plan`, `implement`, `review`, `scout`, ...) and their candidate chains.
    #[serde(default)]
    pub roles: BTreeMap<String, RoleConfig>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct RoleConfig {
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub agents: Vec<String>,
    #[serde(default)]
    pub candidates: Vec<RoleCandidate>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct RoleCandidate {
    pub harness: String,
    pub model: String,
    #[serde(default)]
    pub effort: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct HarnessConfig {
    /// Quota pools: pool name to the model globs it covers (agy has `gemini` and `claude`).
    #[serde(default)]
    pub pools: BTreeMap<String, Vec<String>>,
    /// Limits keyed by window (`5h`, `7d`); keys that match no toktop window are ignored.
    #[serde(default)]
    pub limits: BTreeMap<String, Option<WindowLimit>>,
    /// Per-model calibrated output tokens keyed by model (or glob) then window (`5h`, `7d`).
    #[serde(default)]
    pub calibration: BTreeMap<String, BTreeMap<String, Option<WindowLimit>>>,
    /// Fraction of a limit at which usage is a warning.
    #[serde(default)]
    pub threshold: Option<f64>,
}

/// One window's cap. `null` means not calibrated yet.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct WindowLimit {
    #[serde(default)]
    pub output_tokens: Option<u64>,
}

impl HarnessConfig {
    /// The output-token cap for `window`, or `None` when it is absent, `null` or zero.
    pub fn limit(&self, window: Window) -> Option<u64> {
        self.limits
            .get(window.name())?
            .as_ref()?
            .output_tokens
            .filter(|&n| n > 0)
    }

    /// Calibrated output tokens for `model` in `window`, or `None` when absent, `null` or zero.
    /// Exact model key wins; otherwise the most specific matching glob (most literal chars).
    pub fn calibration(&self, model: &str, window: Window) -> Option<u64> {
        let windows = self.calibration.get(model).or_else(|| {
            self.calibration
                .iter()
                .filter(|(pattern, _)| glob_match(pattern, model))
                .max_by_key(|(pattern, _)| pattern.chars().filter(|&c| c != '*').count())
                .map(|(_, windows)| windows)
        })?;
        windows
            .get(window.name())?
            .as_ref()?
            .output_tokens
            .filter(|&n| n > 0)
    }

    /// The configured warning fraction, or `DEFAULT_THRESHOLD` when missing or not positive.
    pub fn threshold(&self) -> f64 {
        self.threshold
            .filter(|t| t.is_finite() && *t > 0.0)
            .unwrap_or(DEFAULT_THRESHOLD)
    }

    /// The pool `model` belongs to on this harness, or `None` when the harness has one quota.
    pub fn pool_of(&self, model: &str) -> Option<&str> {
        self.pools
            .iter()
            .find(|(_, globs)| globs.iter().any(|g| glob_match(g, model)))
            .map(|(name, _)| name.as_str())
    }
}

impl FleetModels {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    /// The pool `model` belongs to on `harness`, or `None` when the harness has one quota.
    pub fn pool_of(&self, harness: &str, model: &str) -> Option<&str> {
        self.harnesses.get(harness)?.pool_of(model)
    }

    /// Whether `model` matches any glob in `allowed[harness]`.
    pub fn is_allowed(&self, harness: &str, model: &str) -> bool {
        self.allowed
            .get(harness)
            .is_some_and(|globs| globs.iter().any(|g| glob_match(g, model)))
    }
}

/// fleet-route's glob: `*` matches any run of characters, everything else is literal.
pub fn glob_match(pattern: &str, s: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or("");
    let Some(mut rest) = s.strip_prefix(first) else {
        return false;
    };
    let tail: Vec<&str> = parts.collect();
    let Some((last, middle)) = tail.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(i) => rest = &rest[i + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

#[cfg(test)]
mod tests {
    use super::glob_match;

    #[test]
    fn glob_matches_like_fleet_route() {
        assert!(glob_match("gemini-*", "gemini-4-neon-*"));
        assert!(glob_match("flash", "flash"));
        assert!(!glob_match("flash", "flash-2"));
        assert!(glob_match("claude-*", "claude-opus-5-5-x"));
        assert!(!glob_match("claude-*", "gemini-4"));
        assert!(glob_match("a*b*c", "abc"));
        assert!(!glob_match("ab*ba", "aba"));
        assert!(glob_match("*", ""));
    }
}

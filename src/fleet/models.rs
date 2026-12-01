//! Reader for fleet-route's `fleet-models.json`: which models each harness may use, and its
//! quota pools.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Context;
use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct FleetModels {
    /// Model globs each harness may route to, keyed by harness name.
    #[serde(default)]
    pub allowed: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub harnesses: BTreeMap<String, HarnessConfig>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct HarnessConfig {
    /// Quota pools: pool name to the model globs it covers (agy has `gemini` and `claude`).
    #[serde(default)]
    pub pools: BTreeMap<String, Vec<String>>,
}

impl FleetModels {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }

    /// The pool `model` belongs to on `harness`, or `None` when the harness has one quota.
    pub fn pool_of(&self, harness: &str, model: &str) -> Option<&str> {
        self.harnesses
            .get(harness)?
            .pools
            .iter()
            .find(|(_, globs)| globs.iter().any(|g| glob_match(g, model)))
            .map(|(name, _)| name.as_str())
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

//! Usage-cache and quota-scan settings from `config.toml`, over bundled defaults.

use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

use crate::fleet::resolve_config_path;
use crate::sources::Roots;

const DEFAULTS: &str = include_str!("../config/cache-defaults.toml");
const SECS_PER_DAY: u64 = 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// Least time between two saves of the dashboard's usage cache.
    pub cache_save_interval: Duration,
    /// How far back `opencode.db` is searched for rate-limit errors.
    pub opencode_lookback: Duration,
    /// How long a killed vendor CLI's output is still waited for.
    pub killed_drain: Duration,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct File {
    cache: CacheSection,
    opencode: OpencodeSection,
    vendor_cli: VendorCliSection,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct CacheSection {
    save_interval_seconds: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct OpencodeSection {
    limit_lookback_days: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct VendorCliSection {
    killed_drain_ms: Option<u64>,
}

impl Settings {
    pub fn load(roots: &Roots) -> Result<Self, String> {
        Self::load_from_path(&resolve_config_path(
            roots,
            std::env::var_os("XDG_CONFIG_HOME"),
        ))
    }

    /// The defaults shipped with toktop, ignoring any user file.
    pub fn bundled() -> Self {
        Self::merge(File::default()).expect("bundled cache defaults must be complete")
    }

    fn load_from_path(path: &Path) -> Result<Self, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(err) => return Err(format!("cannot read {}: {err}", path.display())),
        };
        let user = toml::from_str(&text)
            .map_err(|err| format!("invalid settings in {}: {err}", path.display()))?;
        Self::merge(user)
    }

    fn merge(user: File) -> Result<Self, String> {
        let defaults: File = toml::from_str(DEFAULTS)
            .map_err(|err| format!("invalid bundled cache defaults: {err}"))?;
        let save_secs = positive(
            "cache.save_interval_seconds",
            user.cache
                .save_interval_seconds
                .or(defaults.cache.save_interval_seconds),
        )?;
        let lookback_days = positive(
            "opencode.limit_lookback_days",
            user.opencode
                .limit_lookback_days
                .or(defaults.opencode.limit_lookback_days),
        )?;
        let drain_ms = positive(
            "vendor_cli.killed_drain_ms",
            user.vendor_cli
                .killed_drain_ms
                .or(defaults.vendor_cli.killed_drain_ms),
        )?;
        Ok(Self {
            cache_save_interval: Duration::from_secs(save_secs),
            opencode_lookback: Duration::from_secs(lookback_days.saturating_mul(SECS_PER_DAY)),
            killed_drain: Duration::from_millis(drain_ms),
        })
    }
}

fn positive(key: &str, value: Option<u64>) -> Result<u64, String> {
    value
        .filter(|&v| v > 0)
        .ok_or_else(|| format!("{key} must be positive"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_values_override_bundled_defaults_and_other_sections_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[route]\ntimeout_seconds = 7\n[cache]\nsave_interval_seconds = 5\n",
        )
        .unwrap();

        let settings = Settings::load_from_path(&path).unwrap();

        assert_eq!(settings.cache_save_interval, Duration::from_secs(5));
        assert_eq!(
            settings.opencode_lookback,
            Duration::from_secs(8 * SECS_PER_DAY)
        );
    }

    #[test]
    fn a_zero_value_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[opencode]\nlimit_lookback_days = 0\n").unwrap();

        let error = Settings::load_from_path(&path).unwrap_err();

        assert!(error.contains("opencode.limit_lookback_days"), "{error}");
    }
}

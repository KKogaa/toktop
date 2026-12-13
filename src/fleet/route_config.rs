use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use serde::Deserialize;

use crate::sources::Roots;

const DEFAULTS: &str = include_str!("../../config/route-defaults.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteSettings {
    pub timeout: Duration,
    pub refresh_interval: Duration,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DefaultsFile {
    route: RequiredRouteSettings,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequiredRouteSettings {
    timeout_seconds: u64,
    refresh_interval_seconds: u64,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct UserFile {
    route: Option<UserRouteSettings>,
    cache: serde::de::IgnoredAny,
    opencode: serde::de::IgnoredAny,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct UserRouteSettings {
    timeout_seconds: Option<u64>,
    refresh_interval_seconds: Option<u64>,
}

impl RouteSettings {
    pub fn load(roots: &Roots) -> anyhow::Result<Self> {
        let path = resolve_config_path(roots, std::env::var_os("XDG_CONFIG_HOME"));
        Self::load_from_path(&path)
    }

    fn load_from_path(path: &Path) -> anyhow::Result<Self> {
        let defaults: DefaultsFile =
            toml::from_str(DEFAULTS).context("invalid bundled route defaults")?;
        let user = match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str::<UserFile>(&text)
                .with_context(|| format!("invalid route settings at {}", path.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => UserFile::default(),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("cannot read route settings at {}", path.display()));
            }
        };
        let user_route = user.route.unwrap_or_default();
        let timeout_seconds = user_route
            .timeout_seconds
            .unwrap_or(defaults.route.timeout_seconds);
        let refresh_interval_seconds = user_route
            .refresh_interval_seconds
            .unwrap_or(defaults.route.refresh_interval_seconds);
        anyhow::ensure!(
            timeout_seconds > 0,
            "route.timeout_seconds must be positive"
        );
        anyhow::ensure!(
            refresh_interval_seconds > 0,
            "route.refresh_interval_seconds must be positive"
        );
        Ok(Self {
            timeout: Duration::from_secs(timeout_seconds),
            refresh_interval: Duration::from_secs(refresh_interval_seconds),
        })
    }
}

pub(crate) fn resolve_config_path(roots: &Roots, xdg_config_home: Option<OsString>) -> PathBuf {
    xdg_config_home
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| roots.home.join(".config"))
        .join("toktop/config.toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_defaults_supply_route_timing() {
        let dir = tempfile::tempdir().unwrap();
        let settings = RouteSettings::load_from_path(&dir.path().join("missing.toml")).unwrap();
        assert_eq!(settings.timeout, Duration::from_secs(15));
        assert_eq!(settings.refresh_interval, Duration::from_secs(30));
    }

    #[test]
    fn user_route_values_override_defaults_independently() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[route]\ntimeout_seconds = 7\n").unwrap();
        let settings = RouteSettings::load_from_path(&path).unwrap();
        assert_eq!(settings.timeout, Duration::from_secs(7));
        assert_eq!(settings.refresh_interval, Duration::from_secs(30));
    }

    #[test]
    fn cache_and_opencode_sections_do_not_break_route_timing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[cache]\nsave_interval_seconds = 5\n[opencode]\nlimit_lookback_days = 1\n",
        )
        .unwrap();
        let settings = RouteSettings::load_from_path(&path).unwrap();
        assert_eq!(settings.timeout, Duration::from_secs(15));
    }

    #[test]
    fn invalid_route_timing_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[route]\nrefresh_interval_seconds = 0\n").unwrap();
        let error = RouteSettings::load_from_path(&path).unwrap_err();
        assert!(error.to_string().contains("route.refresh_interval_seconds"));
    }
}

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::Deserialize;

use super::runner::{CommandRunner, RunError};
use super::{FetchOutcome, QuotaProvider, QuotaSnapshot, QuotaWindow, WindowQuota, FETCH_TIMEOUT};
use crate::sources::{Harness, Roots};
use crate::usage::{now_ms, parse_timestamp_ms};

pub const SOURCE: &str = "copilot-user";
pub const GROUP: &str = "premium requests";
const DEFAULT_API_URL: &str = "https://api.github.com/copilot_internal/user";
const DEFAULT_GH_PROGRAM: &str = "gh";
const DEFAULT_CURL_PROGRAM: &str = "curl";
const TOKEN_ENV_VARS: [&str; 3] = ["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"];

type EnvLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

pub struct CopilotQuota {
    pub gh_program: String,
    pub curl_program: String,
    pub api_url: String,
    pub github_user: Option<String>,
    config_error: Option<String>,
    env: EnvLookup,
    last: Mutex<Vec<QuotaSnapshot>>,
}

impl fmt::Debug for CopilotQuota {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CopilotQuota")
            .field("gh_program", &self.gh_program)
            .field("curl_program", &self.curl_program)
            .field("api_url", &self.api_url)
            .field("github_user", &self.github_user)
            .finish_non_exhaustive()
    }
}

impl Default for CopilotQuota {
    fn default() -> Self {
        Self::with_env(None, Arc::new(|name| std::env::var(name).ok()))
    }
}

impl CopilotQuota {
    pub fn from_roots(roots: &Roots) -> Self {
        let (github_user, config_error) = match load_github_user(&config_path(roots)) {
            Ok(user) => (user, None),
            Err(err) => (None, Some(err)),
        };
        Self {
            config_error,
            ..Self::with_env(github_user, Arc::new(|name| std::env::var(name).ok()))
        }
    }

    pub fn with_env(github_user: Option<String>, env: EnvLookup) -> Self {
        Self {
            gh_program: DEFAULT_GH_PROGRAM.to_owned(),
            curl_program: DEFAULT_CURL_PROGRAM.to_owned(),
            api_url: DEFAULT_API_URL.to_owned(),
            github_user,
            config_error: None,
            env,
            last: Mutex::new(Vec::new()),
        }
    }

    fn resolve_token(&self, runner: &dyn CommandRunner) -> Result<String, String> {
        for var in TOKEN_ENV_VARS {
            if let Some(raw) = (self.env)(var) {
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    return validate_token(trimmed);
                }
            }
        }
        if let Some(err) = &self.config_error {
            return Err(err.clone());
        }
        let mut args = vec!["auth", "token"];
        if let Some(user) = self.github_user.as_deref() {
            args.push("-u");
            args.push(user);
        }
        match runner.run(&self.gh_program, &args, FETCH_TIMEOUT) {
            Err(RunError::NotFound) => Err(self.not_signed_in_message()),
            Err(RunError::Timeout(t)) => {
                Err(format!("gh auth token timed out after {}s", t.as_secs()))
            }
            Err(RunError::Spawn(_)) => Err("cannot run gh auth token".to_owned()),
            Ok(out) if out.status != Some(0) => Err(self.not_signed_in_message()),
            Ok(out) => {
                let trimmed = out.stdout.trim();
                if trimmed.is_empty() {
                    return Err(self.not_signed_in_message());
                }
                validate_token(trimmed)
            }
        }
    }

    fn not_signed_in_message(&self) -> String {
        match self.github_user.as_deref() {
            Some(user) => format!(
                "not signed in to GitHub Copilot as {user}: run `gh auth login` or set COPILOT_GITHUB_TOKEN"
            ),
            None => {
                "not signed in to GitHub Copilot: run `gh auth login` or set COPILOT_GITHUB_TOKEN"
                    .to_owned()
            }
        }
    }

    fn run_curl(
        &self,
        runner: &dyn CommandRunner,
        token: &str,
    ) -> Result<super::CommandOutput, String> {
        let timeout_secs = FETCH_TIMEOUT.as_secs().max(1).to_string();
        let args = [
            "-sS",
            "--max-time",
            timeout_secs.as_str(),
            "-w",
            "\n%{http_code}",
            "-K",
            "-",
            self.api_url.as_str(),
        ];
        let curl_config = format!(
            "header = \"Authorization: Bearer {token}\"\n\
             header = \"Accept: application/vnd.github+json\"\n\
             header = \"User-Agent: toktop\"\n"
        );
        match runner.run_with_stdin(
            &self.curl_program,
            &args,
            curl_config.as_bytes(),
            FETCH_TIMEOUT,
        ) {
            Err(RunError::NotFound) => Err("curl not found".to_owned()),
            Err(RunError::Timeout(t)) => Err(format!(
                "GitHub Copilot quota request timed out after {}s",
                t.as_secs()
            )),
            Err(RunError::Spawn(err)) => Err(format!("cannot run curl: {err}")),
            Ok(out) if out.status != Some(0) => Err(curl_exit_error(out.status)),
            Ok(out) => Ok(out),
        }
    }

    fn fetch_user_json(&self, runner: &dyn CommandRunner, token: &str) -> Result<String, String> {
        let output = self.run_curl(runner, token)?;
        let (body, status) = split_http_response(&output.stdout)?;
        match status {
            200 => Ok(body.to_owned()),
            401 | 403 => Err(format!("not signed in to GitHub Copilot (HTTP {status})")),
            _ => Err(format!(
                "GitHub Copilot quota request failed (HTTP {status})"
            )),
        }
    }

    fn fetch_snapshots(&self, runner: &dyn CommandRunner) -> Result<Vec<QuotaSnapshot>, String> {
        let token = self.resolve_token(runner)?;
        let body = self.fetch_user_json(runner, &token)?;
        parse_user_json(&body, now_ms())
    }
}

fn curl_exit_error(status: Option<i32>) -> String {
    match status {
        Some(code) => format!("GitHub Copilot quota request failed (curl exit {code})"),
        None => "GitHub Copilot quota request was killed by a signal".to_owned(),
    }
}

pub fn config_path(roots: &Roots) -> PathBuf {
    let xdg = match std::env::var_os("HOME").map(PathBuf::from) {
        Some(env_home) if env_home == roots.home => std::env::var_os("XDG_CONFIG_HOME"),
        _ => None,
    };
    resolve_config_path(roots, xdg)
}

pub fn resolve_config_path(roots: &Roots, xdg_config_home: Option<OsString>) -> PathBuf {
    xdg_config_home
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| roots.home.join(".config"))
        .join("toktop/config.toml")
}

#[derive(Deserialize, Default)]
struct ToktopConfig {
    #[serde(default)]
    copilot: CopilotConfig,
}

#[derive(Deserialize, Default)]
struct CopilotConfig {
    #[serde(default)]
    github_user: Option<String>,
}

pub fn load_github_user(path: &Path) -> Result<Option<String>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("cannot read {}: {err}", path.display())),
    };
    let parsed: ToktopConfig =
        toml::from_str(&text).map_err(|err| format!("invalid {}: {err}", path.display()))?;
    Ok(parsed
        .copilot
        .github_user
        .map(|u| u.trim().to_owned())
        .filter(|u| !u.is_empty()))
}

fn validate_token(raw: &str) -> Result<String, String> {
    let valid = !raw.is_empty()
        && raw
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\');
    if !valid {
        return Err("invalid GitHub token format".to_owned());
    }
    Ok(raw.to_owned())
}

fn split_http_response(stdout: &str) -> Result<(&str, u16), String> {
    let trimmed = stdout.trim_end_matches(['\r', '\n']);
    let (body, code_text) = match trimmed.rsplit_once('\n') {
        Some((body, code)) => (body, code),
        None => ("", trimmed),
    };
    let status = code_text
        .trim()
        .parse::<u16>()
        .map_err(|_| "GitHub Copilot quota response missing HTTP status".to_owned())?;
    Ok((body, status))
}

#[derive(Deserialize)]
struct UserResponse {
    copilot_plan: Option<String>,
    access_type_sku: Option<String>,
    quota_reset_date: Option<String>,
    quota_reset_date_utc: Option<String>,
    quota_snapshots: Option<BTreeMap<String, RawQuotaSnapshot>>,
}

#[derive(Deserialize)]
struct RawQuotaSnapshot {
    entitlement: Option<u64>,
    remaining: Option<i64>,
    percent_remaining: Option<f64>,
    unlimited: Option<bool>,
    overage_permitted: Option<bool>,
}

pub fn parse_reset_date_ms(
    quota_reset_date: Option<&str>,
    quota_reset_date_utc: Option<&str>,
) -> Option<i64> {
    quota_reset_date
        .and_then(parse_date_or_timestamp)
        .or_else(|| quota_reset_date_utc.and_then(parse_timestamp_ms))
}

fn parse_date_or_timestamp(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.len() == 10 {
        parse_timestamp_ms(&format!("{trimmed}T00:00:00Z"))
    } else {
        parse_timestamp_ms(trimmed)
    }
}

fn group_name(key: &str) -> String {
    if key == "premium_interactions" {
        GROUP.to_owned()
    } else {
        key.replace('_', " ")
    }
}

fn used_pct_from_remaining(percent_remaining: Option<f64>) -> Option<f64> {
    percent_remaining
        .filter(|p| p.is_finite())
        .map(|p| ((100.0 - p.clamp(0.0, 100.0)) * 100.0).round() / 100.0)
}

fn build_snapshot(
    key: &str,
    raw: &RawQuotaSnapshot,
    plan: &Option<String>,
    resets_at_ms: Option<i64>,
    fetched_at_ms: i64,
) -> QuotaSnapshot {
    QuotaSnapshot {
        harness: Harness::Copilot,
        group: group_name(key),
        windows: vec![WindowQuota {
            window: QuotaWindow::Monthly,
            used_pct: used_pct_from_remaining(raw.percent_remaining),
            resets_at_ms,
            disabled: false,
            entitlement: raw.entitlement,
            remaining: raw.remaining,
            overage_permitted: raw.overage_permitted,
        }],
        fetched_at_ms: Some(fetched_at_ms),
        source: SOURCE.to_owned(),
        stale: false,
        error: None,
        plan: plan.clone(),
    }
}

pub fn parse_user_json(text: &str, fetched_at_ms: i64) -> Result<Vec<QuotaSnapshot>, String> {
    let parsed: UserResponse = serde_json::from_str(text)
        .map_err(|err| format!("GitHub Copilot quota response is not valid JSON: {err}"))?;
    let Some(snapshots) = parsed.quota_snapshots else {
        if parsed.access_type_sku.as_deref() == Some("no_access") {
            return Err(
                "no GitHub Copilot subscription on this account (set copilot.github_user or COPILOT_GITHUB_TOKEN)"
                    .to_owned(),
            );
        }
        return Err("GitHub Copilot quota response has no quota_snapshots".to_owned());
    };
    if snapshots.is_empty() {
        return Err("GitHub Copilot quota response has empty quota_snapshots".to_owned());
    }

    let resets_at_ms = parse_reset_date_ms(
        parsed.quota_reset_date.as_deref(),
        parsed.quota_reset_date_utc.as_deref(),
    );
    let plan = parsed
        .copilot_plan
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty());

    let mut out = Vec::new();
    if let Some(raw) = snapshots.get("premium_interactions") {
        if raw.unlimited != Some(true) {
            out.push(build_snapshot(
                "premium_interactions",
                raw,
                &plan,
                resets_at_ms,
                fetched_at_ms,
            ));
        }
    }
    for (key, raw) in &snapshots {
        if key == "premium_interactions" || raw.unlimited == Some(true) {
            continue;
        }
        out.push(build_snapshot(key, raw, &plan, resets_at_ms, fetched_at_ms));
    }

    if out.is_empty() {
        out.push(QuotaSnapshot {
            harness: Harness::Copilot,
            group: GROUP.to_owned(),
            windows: Vec::new(),
            fetched_at_ms: Some(fetched_at_ms),
            source: SOURCE.to_owned(),
            stale: false,
            error: None,
            plan,
        });
    }
    Ok(out)
}

impl QuotaProvider for CopilotQuota {
    fn harness(&self) -> Harness {
        Harness::Copilot
    }

    fn placeholder(&self) -> QuotaSnapshot {
        QuotaSnapshot {
            harness: Harness::Copilot,
            group: GROUP.to_owned(),
            windows: vec![WindowQuota::unknown(QuotaWindow::Monthly)],
            fetched_at_ms: None,
            source: SOURCE.to_owned(),
            stale: false,
            error: None,
            plan: None,
        }
    }

    fn read(&self, _roots: &Roots) -> Result<Vec<QuotaSnapshot>, String> {
        Ok(self.last.lock().map(|g| g.clone()).unwrap_or_default())
    }

    fn fetch(&self, runner: &dyn CommandRunner) -> FetchOutcome {
        match self.fetch_snapshots(runner) {
            Ok(snaps) => {
                if let Ok(mut last) = self.last.lock() {
                    *last = snaps;
                }
                FetchOutcome::Done
            }
            Err(err) => FetchOutcome::Failed(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_date_parses_date_only_at_midnight_utc() {
        assert_eq!(
            parse_reset_date_ms(Some("2027-01-01"), None),
            parse_timestamp_ms("2027-01-01T00:00:00Z")
        );
        assert_eq!(
            parse_reset_date_ms(None, Some("2027-01-01T00:00:00.000Z")),
            parse_timestamp_ms("2027-01-01T00:00:00Z")
        );
        assert_eq!(parse_reset_date_ms(Some("not-a-date"), None), None);
    }

    #[test]
    fn validate_token_rejects_control_chars_without_echoing_secret() {
        let err = validate_token("bad\"token\nsecret").unwrap_err();
        assert!(!err.contains("secret"));
        assert!(validate_token("gho_synthetic123").is_ok());
    }
}

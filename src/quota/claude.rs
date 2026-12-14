//! Claude Code quota: `claude -p "/usage"` refreshes `cachedUsageUtilization` in `~/.claude.json`.
//!
//! Only the quota keys are parsed. Account and OAuth fields in the same file are never read.

use std::path::PathBuf;

use serde::Deserialize;

use super::runner::{CommandRunner, RunError};
use super::{FetchOutcome, QuotaProvider, QuotaSnapshot, QuotaWindow, WindowQuota, FETCH_TIMEOUT};
use crate::sources::{Harness, Roots};
use crate::usage::parse_timestamp_ms;

const SOURCE: &str = "claude-usage";
const GROUP: &str = "all";

#[derive(Debug, Clone)]
pub struct ClaudeQuota {
    /// Program to run; `claude` unless a test points it at a fake.
    pub program: String,
}

impl Default for ClaudeQuota {
    fn default() -> Self {
        Self {
            program: "claude".to_owned(),
        }
    }
}

#[derive(Deserialize, Default)]
struct ClaudeJson {
    #[serde(rename = "cachedUsageUtilization")]
    cached: Option<Cached>,
}

#[derive(Deserialize)]
struct Cached {
    #[serde(rename = "fetchedAtMs")]
    fetched_at_ms: Option<i64>,
    utilization: Option<Utilization>,
}

#[derive(Deserialize, Default)]
struct Utilization {
    five_hour: Option<Block>,
    seven_day: Option<Block>,
    limits: Option<Vec<Limit>>,
}

#[derive(Deserialize)]
struct Block {
    utilization: Option<f64>,
    utilization_precise: Option<f64>,
    resets_at: Option<String>,
    locked_reason: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Limit {
    kind: Option<String>,
    percent: Option<f64>,
    percent_precise: Option<f64>,
    resets_at: Option<String>,
}

fn window_from_block(window: QuotaWindow, block: Option<&Block>) -> Option<WindowQuota> {
    let block = block?;
    Some(WindowQuota {
        window,
        used_pct: block
            .utilization
            .or(block.utilization_precise)
            .map(|p| p.clamp(0.0, 100.0)),
        resets_at_ms: block.resets_at.as_deref().and_then(parse_timestamp_ms),
        disabled: block.locked_reason.as_ref().is_some_and(|v| !v.is_null()),
        ..WindowQuota::unknown(window)
    })
}

fn window_from_limit(window: QuotaWindow, limits: &[Limit], kind: &str) -> Option<WindowQuota> {
    let limit = limits.iter().find(|l| l.kind.as_deref() == Some(kind))?;
    Some(WindowQuota {
        window,
        used_pct: limit
            .percent
            .or(limit.percent_precise)
            .map(|p| p.clamp(0.0, 100.0)),
        resets_at_ms: limit.resets_at.as_deref().and_then(parse_timestamp_ms),
        disabled: false,
        ..WindowQuota::unknown(window)
    })
}

/// Parse the contents of `~/.claude.json`. `Ok(None)` when there is no usable quota block.
pub fn parse_claude_json(text: &str) -> Result<Option<QuotaSnapshot>, String> {
    let parsed: ClaudeJson =
        serde_json::from_str(text).map_err(|err| format!("~/.claude.json is not valid: {err}"))?;
    let Some(cached) = parsed.cached else {
        return Ok(None);
    };
    let util = cached.utilization.unwrap_or_default();
    let limits = util.limits.unwrap_or_default();
    let pick = |window, block: Option<&Block>, kind| {
        window_from_block(window, block)
            .filter(|w| w.used_pct.is_some())
            .or_else(|| window_from_limit(window, &limits, kind))
            .unwrap_or(WindowQuota::unknown(window))
    };
    Ok(Some(QuotaSnapshot {
        harness: Harness::ClaudeCode,
        group: GROUP.to_owned(),
        windows: vec![
            pick(QuotaWindow::FiveHour, util.five_hour.as_ref(), "session"),
            pick(QuotaWindow::Weekly, util.seven_day.as_ref(), "weekly_all"),
        ],
        fetched_at_ms: cached.fetched_at_ms,
        source: SOURCE.to_owned(),
        stale: false,
        error: None,
        plan: None,
    }))
}

fn mentions_login(text: &str) -> bool {
    let text = text.to_lowercase();
    [
        "login",
        "log in",
        "logged in",
        "authenticat",
        "sign in",
        "/oauth",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

impl QuotaProvider for ClaudeQuota {
    fn placeholder(&self) -> QuotaSnapshot {
        QuotaSnapshot::unknown(Harness::ClaudeCode, GROUP, SOURCE)
    }

    fn harness(&self) -> Harness {
        Harness::ClaudeCode
    }

    fn read(&self, roots: &Roots) -> Result<Vec<QuotaSnapshot>, String> {
        let path: PathBuf = roots.claude_json();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(format!("cannot read ~/.claude.json: {err}")),
        };
        Ok(parse_claude_json(&text)?.into_iter().collect())
    }

    fn fetch(&self, runner: &dyn CommandRunner) -> FetchOutcome {
        match runner.run(&self.program, &["-p", "/usage"], FETCH_TIMEOUT) {
            Err(RunError::NotFound) => FetchOutcome::Failed("claude CLI not found".to_owned()),
            Err(RunError::Timeout(t)) => {
                FetchOutcome::Failed(format!("claude timed out after {}s", t.as_secs()))
            }
            Err(RunError::Spawn(err)) => FetchOutcome::Failed(format!("cannot run claude: {err}")),
            Ok(out)
                if out.status != Some(0)
                    && (mentions_login(&out.stdout) || mentions_login(&out.stderr)) =>
            {
                FetchOutcome::Failed("claude needs a login: run `claude` and /login".to_owned())
            }
            Ok(out) if out.status != Some(0) => FetchOutcome::Failed(match out.status {
                Some(code) => format!("claude exited with status {code}"),
                None => "claude was killed by a signal".to_owned(),
            }),
            Ok(_) => FetchOutcome::Done,
        }
    }
}

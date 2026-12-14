//! agy quota: `agy -p "/quota" --output-format json` prints `command.data.groups[].buckets[]`.
//!
//! agy keeps no local copy, so a fetch parses stdout and holds the result in memory; the engine
//! persists it in toktop's cache file. Only the quota keys are parsed.

use std::sync::Mutex;

use serde::Deserialize;

use super::runner::{CommandRunner, RunError};
use super::{FetchOutcome, QuotaProvider, QuotaSnapshot, QuotaWindow, WindowQuota, FETCH_TIMEOUT};
use crate::sources::{Harness, Roots};
use crate::usage::{now_ms, parse_timestamp_ms};

const SOURCE: &str = "agy-quota";
const PLACEHOLDER_GROUP: &str = "Gemini Models";

#[derive(Debug)]
pub struct AgyQuota {
    /// Program to run; `agy` unless a test points it at a fake.
    pub program: String,
    last: Mutex<Vec<QuotaSnapshot>>,
}

impl Default for AgyQuota {
    fn default() -> Self {
        Self {
            program: "agy".to_owned(),
            last: Mutex::new(Vec::new()),
        }
    }
}

#[derive(Deserialize, Default)]
struct Output {
    command: Option<Command>,
}

#[derive(Deserialize)]
struct Command {
    data: Option<Data>,
}

#[derive(Deserialize)]
struct Data {
    groups: Option<Vec<Group>>,
}

#[derive(Deserialize)]
struct Group {
    name: Option<String>,
    buckets: Option<Vec<Bucket>>,
}

#[derive(Deserialize)]
struct Bucket {
    window: Option<String>,
    remaining_fraction: Option<f64>,
    reset_time: Option<String>,
    disabled: Option<bool>,
}

fn window_of(name: &str) -> Option<QuotaWindow> {
    match name {
        "5h" => Some(QuotaWindow::FiveHour),
        "weekly" => Some(QuotaWindow::Weekly),
        _ => None,
    }
}

/// A disabled bucket has no meaningful fraction (agy reports 1), and a bucket without a reset
/// time that reads 100% left is indistinguishable from "not started": both stay unknown.
fn window_from_bucket(window: QuotaWindow, bucket: &Bucket) -> WindowQuota {
    let resets_at_ms = bucket.reset_time.as_deref().and_then(parse_timestamp_ms);
    let disabled = bucket.disabled == Some(true);
    let left = bucket
        .remaining_fraction
        .filter(|f| f.is_finite())
        .map(|f| f.clamp(0.0, 1.0));
    let used_pct = match left {
        Some(f) if !disabled && (resets_at_ms.is_some() || f < 1.0) => {
            Some(((1.0 - f) * 1e6).round() / 1e4)
        }
        _ => None,
    };
    WindowQuota {
        window,
        used_pct,
        resets_at_ms,
        disabled,
        ..WindowQuota::unknown(window)
    }
}

/// Parse the stdout of `agy -p "/quota" --output-format json`, one snapshot per group.
pub fn parse_quota_json(text: &str, fetched_at_ms: i64) -> Result<Vec<QuotaSnapshot>, String> {
    let parsed: Output = serde_json::from_str(text)
        .map_err(|err| format!("agy /quota output is not valid JSON: {err}"))?;
    let groups = parsed
        .command
        .and_then(|c| c.data)
        .and_then(|d| d.groups)
        .ok_or_else(|| "agy /quota output has no command.data".to_owned())?;
    Ok(groups
        .into_iter()
        .filter_map(|group| {
            let name = group.name?;
            let buckets = group.buckets.unwrap_or_default();
            let pick = |window| {
                buckets
                    .iter()
                    .find(|b| b.window.as_deref().and_then(window_of) == Some(window))
                    .map_or(WindowQuota::unknown(window), |b| {
                        window_from_bucket(window, b)
                    })
            };
            Some(QuotaSnapshot {
                harness: Harness::Agy,
                group: name,
                windows: vec![pick(QuotaWindow::FiveHour), pick(QuotaWindow::Weekly)],
                fetched_at_ms: Some(fetched_at_ms),
                source: SOURCE.to_owned(),
                stale: false,
                error: None,
                plan: None,
            })
        })
        .collect())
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

impl QuotaProvider for AgyQuota {
    fn harness(&self) -> Harness {
        Harness::Agy
    }

    fn placeholder(&self) -> QuotaSnapshot {
        QuotaSnapshot::unknown(Harness::Agy, PLACEHOLDER_GROUP, SOURCE)
    }

    fn read(&self, _roots: &Roots) -> Result<Vec<QuotaSnapshot>, String> {
        Ok(self.last.lock().map(|g| g.clone()).unwrap_or_default())
    }

    fn fetch(&self, runner: &dyn CommandRunner) -> FetchOutcome {
        let args = ["-p", "/quota", "--output-format", "json"];
        match runner.run(&self.program, &args, FETCH_TIMEOUT) {
            Err(RunError::NotFound) => FetchOutcome::Failed("agy CLI not found".to_owned()),
            Err(RunError::Timeout(t)) => {
                FetchOutcome::Failed(format!("agy timed out after {}s", t.as_secs()))
            }
            Err(RunError::Spawn(err)) => FetchOutcome::Failed(format!("cannot run agy: {err}")),
            Ok(out)
                if out.status != Some(0)
                    && (mentions_login(&out.stdout) || mentions_login(&out.stderr)) =>
            {
                FetchOutcome::Failed("agy needs a login: run `agy` and sign in".to_owned())
            }
            Ok(out) if out.status != Some(0) => FetchOutcome::Failed(match out.status {
                Some(code) => format!("agy exited with status {code}"),
                None => "agy was killed by a signal".to_owned(),
            }),
            Ok(out) => match parse_quota_json(&out.stdout, now_ms()) {
                Ok(snaps) => {
                    if let Ok(mut last) = self.last.lock() {
                        *last = snaps;
                    }
                    FetchOutcome::Done
                }
                Err(err) => FetchOutcome::Failed(err),
            },
        }
    }
}

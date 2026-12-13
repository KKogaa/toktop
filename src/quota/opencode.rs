//! OpenCode quota: real 5h and weekly percentages from `zai-usage --json` (ADR 0004), with
//! fallback to the z.ai 429 rate-limit errors in `opencode.db` (ADR 0002).
//!
//! `zai-usage` reads `$ZAI_API_KEY` or OpenCode's `auth.json` itself; toktop never reads, logs
//! or passes the key. When `zai-usage` is unavailable or fails, or when a fresher 429 arrives
//! in `opencode.db` after the last percentage snapshot, the offline 429 "exhausted until"
//! behaviour takes over.
//!
//! The 429 reset text, `Usage limit reached for 5 hour. Your limit will reset at 2026-12-01
//! 15:00:39`, carries no zone. z.ai writes it in China Standard Time (UTC+8): in the same
//! error, its `x-log-id` header starts with the local stamp `20261201140551` while the `date`
//! header says `06:05:51 GMT`. The time is converted with that fixed offset.

use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use serde::Deserialize;

use super::runner::{CommandRunner, RunError};
use super::{FetchOutcome, QuotaProvider, QuotaSnapshot, QuotaWindow, WindowQuota, FETCH_TIMEOUT};
use crate::settings::Settings;
use crate::sources::opencode::{db_path, open_read_only};
use crate::sources::{Harness, Roots};
use crate::usage::{now_ms, parse_timestamp_ms};

/// Shown in `source` for 429 fallback snapshots, and what `toktop quota` / the TUI key their
/// "exhausted until" wording on.
pub const SOURCE: &str = "rate-limit error";
/// Shown in `source` for snapshots fetched via `zai-usage --json`.
pub const ZAI_SOURCE: &str = "zai-usage";
const GROUP: &str = "z.ai";
/// z.ai's clock, hours ahead of UTC.
const ZAI_UTC_OFFSET_MS: i64 = 8 * 3_600_000;
const RESET_MARKER: &str = "reset at ";
const STAMP_LEN: usize = "2026-12-01 15:00:39".len();

#[derive(Debug)]
pub struct OpencodeQuota {
    /// Program to run; `zai-usage` unless a test points it at a fake.
    pub program: String,
    lookback: Duration,
    last: Mutex<Option<QuotaSnapshot>>,
}

impl Default for OpencodeQuota {
    fn default() -> Self {
        Self {
            program: "zai-usage".to_owned(),
            lookback: Settings::bundled().opencode_lookback,
            last: Mutex::new(None),
        }
    }
}

impl OpencodeQuota {
    /// The provider with the lookback from the user's `config.toml`; bundled if it is invalid.
    pub fn from_roots(roots: &Roots) -> Self {
        let settings = Settings::load(roots).unwrap_or_else(|_| Settings::bundled());
        Self {
            lookback: settings.opencode_lookback,
            ..Self::default()
        }
    }
}

/// What one read of the database found.
#[derive(Debug, Clone, PartialEq)]
pub struct OpencodeReport {
    pub snapshot: QuotaSnapshot,
    /// 429 rows that were skipped because their text did not parse.
    pub warnings: u64,
    /// Creation timestamp (epoch ms) of the newest live 429, if any.
    newest_live_created_ms: Option<i64>,
}

#[derive(Deserialize)]
struct ZaiOutput {
    quota: Option<ZaiQuota>,
}

#[derive(Deserialize)]
struct ZaiQuota {
    limits: Option<Vec<ZaiLimit>>,
}

#[derive(Deserialize)]
struct ZaiLimit {
    #[serde(rename = "type")]
    kind: Option<String>,
    unit: Option<u64>,
    number: Option<u64>,
    percentage: Option<f64>,
    #[serde(rename = "nextResetTime")]
    next_reset_time: Option<i64>,
}

fn zai_window(limit: &ZaiLimit) -> Option<QuotaWindow> {
    if limit.kind.as_deref() != Some("TOKENS_LIMIT") {
        return None;
    }
    match (limit.unit, limit.number) {
        (Some(3), Some(5)) => Some(QuotaWindow::FiveHour),
        (Some(6), Some(1)) => Some(QuotaWindow::Weekly),
        _ => None,
    }
}

fn window_from_limit(window: QuotaWindow, limit: &ZaiLimit) -> WindowQuota {
    let used_pct = limit
        .percentage
        .filter(|p| p.is_finite())
        .map(|p| p.clamp(0.0, 100.0));
    WindowQuota {
        window,
        used_pct,
        resets_at_ms: limit.next_reset_time,
        disabled: false,
        ..WindowQuota::unknown(window)
    }
}

/// Parse the stdout of `zai-usage --json` into an OpenCode quota snapshot.
pub fn parse_quota_json(text: &str, fetched_at_ms: i64) -> Result<QuotaSnapshot, String> {
    let parsed: ZaiOutput = serde_json::from_str(text)
        .map_err(|err| format!("zai-usage output is not valid JSON: {err}"))?;
    let limits = parsed
        .quota
        .and_then(|q| q.limits)
        .ok_or_else(|| "zai-usage output has no quota.limits".to_owned())?;
    let pick = |window| {
        limits
            .iter()
            .find(|l| zai_window(l) == Some(window))
            .map_or(WindowQuota::unknown(window), |l| {
                window_from_limit(window, l)
            })
    };
    Ok(QuotaSnapshot {
        harness: Harness::Opencode,
        group: GROUP.to_owned(),
        windows: vec![pick(QuotaWindow::FiveHour), pick(QuotaWindow::Weekly)],
        fetched_at_ms: Some(fetched_at_ms),
        source: ZAI_SOURCE.to_owned(),
        stale: false,
        error: None,
        plan: None,
    })
}

#[derive(Deserialize)]
struct Message {
    #[serde(default)]
    error: Option<ErrorValue>,
}

#[derive(Deserialize)]
struct ErrorValue {
    #[serde(default)]
    data: Option<ErrorData>,
}

#[derive(Deserialize)]
struct ErrorData {
    #[serde(rename = "statusCode", default)]
    status_code: Option<i64>,
    #[serde(default)]
    message: Option<String>,
    #[serde(rename = "responseBody", default)]
    response_body: Option<String>,
}

#[derive(Deserialize)]
struct Body {
    #[serde(default)]
    error: Option<BodyError>,
}

#[derive(Deserialize)]
struct BodyError {
    #[serde(default)]
    message: Option<String>,
}

/// A parsed 429: which window ran out, when it resets, and when it was recorded.
#[derive(Debug, PartialEq)]
struct RateLimit {
    window: QuotaWindow,
    resets_at_ms: i64,
    created_at_ms: i64,
}

enum Row {
    /// Not a 429; ignore it.
    Other,
    /// A 429 whose text did not give a window and a reset time.
    Unparsed,
    Limit(RateLimit),
}

fn window_of(text: &str) -> Option<QuotaWindow> {
    let text = text.to_lowercase();
    if text.contains("5 hour") || text.contains("5-hour") {
        Some(QuotaWindow::FiveHour)
    } else if text.contains("week") {
        Some(QuotaWindow::Weekly)
    } else {
        None
    }
}

fn reset_ms(text: &str) -> Option<i64> {
    let start = text.find(RESET_MARKER)? + RESET_MARKER.len();
    let stamp = text.get(start..start + STAMP_LEN)?;
    let (date, time) = stamp.split_once(' ')?;
    let utc = parse_timestamp_ms(&format!("{date}T{time}Z"))?;
    Some(utc - ZAI_UTC_OFFSET_MS)
}

fn parse_row(data: &str, created_at_ms: i64) -> Row {
    let Ok(message) = serde_json::from_str::<Message>(data) else {
        return Row::Unparsed;
    };
    let Some(error) = message.error.and_then(|e| e.data) else {
        return Row::Other;
    };
    if error.status_code != Some(429) {
        return Row::Other;
    }
    let from_body = error
        .response_body
        .as_deref()
        .and_then(|b| serde_json::from_str::<Body>(b).ok())
        .and_then(|b| b.error)
        .and_then(|e| e.message);
    let text = [from_body, error.message]
        .into_iter()
        .flatten()
        .find(|t| window_of(t).is_some() && reset_ms(t).is_some());
    match text {
        Some(text) => match (window_of(&text), reset_ms(&text)) {
            (Some(window), Some(resets_at_ms)) => Row::Limit(RateLimit {
                window,
                resets_at_ms,
                created_at_ms,
            }),
            _ => Row::Unparsed,
        },
        None => Row::Unparsed,
    }
}

/// Snapshot from the newest 429 per window whose reset time is still ahead of `now_ms`.
/// Newest-first rows are expected; a window with no live 429 stays unknown.
fn build(limits: &[RateLimit], warnings: u64, now_ms: i64) -> OpencodeReport {
    let mut snapshot = QuotaSnapshot::unknown(Harness::Opencode, GROUP, SOURCE);
    snapshot.fetched_at_ms = Some(now_ms);
    let mut newest_live_created_ms: Option<i64> = None;
    for w in &mut snapshot.windows {
        let newest = limits.iter().find(|l| l.window == w.window);
        if let Some(limit) = newest.filter(|l| l.resets_at_ms > now_ms) {
            *w = WindowQuota {
                window: w.window,
                used_pct: Some(100.0),
                resets_at_ms: Some(limit.resets_at_ms),
                disabled: false,
                ..WindowQuota::unknown(w.window)
            };
            newest_live_created_ms = Some(
                newest_live_created_ms.map_or(limit.created_at_ms, |m| m.max(limit.created_at_ms)),
            );
        }
    }
    OpencodeReport {
        snapshot,
        warnings,
        newest_live_created_ms,
    }
}

/// Read the rate-limit errors newer than `lookback` from `db`, as of `now_ms`. `Ok(None)` when
/// there is no database.
pub fn read_report(
    db: &Path,
    now_ms: i64,
    lookback: Duration,
) -> Result<Option<OpencodeReport>, String> {
    if !db.exists() {
        return Ok(None);
    }
    let conn = open_read_only(db).map_err(|e| format!("cannot open opencode.db: {e}"))?;
    // No ORDER BY: SQLite would sort the large `data` column through a temp file on disk.
    let mut stmt = conn
        .prepare(
            "SELECT time_created, data FROM message WHERE time_created >= ?1 AND data LIKE '%429%'",
        )
        .map_err(|e| format!("unsupported opencode.db schema: {e}"))?;
    let rows = stmt
        .query_map([since_ms(now_ms, lookback)], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|e| format!("cannot read opencode.db: {e}"))?;
    let (mut limits, mut warnings) = (Vec::new(), 0u64);
    for row in rows {
        match row.map(|(created, data)| parse_row(&data, created)) {
            Ok(Row::Limit(limit)) => limits.push(limit),
            Ok(Row::Unparsed) | Err(_) => warnings += 1,
            Ok(Row::Other) => {}
        }
    }
    limits.sort_by_key(|limit| std::cmp::Reverse(limit.created_at_ms));
    Ok(Some(build(&limits, warnings, now_ms)))
}

fn since_ms(now_ms: i64, lookback: Duration) -> i64 {
    now_ms.saturating_sub(i64::try_from(lookback.as_millis()).unwrap_or(i64::MAX))
}

impl QuotaProvider for OpencodeQuota {
    fn harness(&self) -> Harness {
        Harness::Opencode
    }

    fn placeholder(&self) -> QuotaSnapshot {
        QuotaSnapshot::unknown(Harness::Opencode, GROUP, SOURCE)
    }

    fn read(&self, _roots: &Roots) -> Result<Vec<QuotaSnapshot>, String> {
        Ok(self
            .last
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .into_iter()
            .collect())
    }

    fn fetch(&self, runner: &dyn CommandRunner) -> FetchOutcome {
        match runner.run(&self.program, &["--json"], FETCH_TIMEOUT) {
            Err(RunError::NotFound) => FetchOutcome::Failed("zai-usage not found".to_owned()),
            Err(RunError::Timeout(t)) => {
                FetchOutcome::Failed(format!("zai-usage timed out after {}s", t.as_secs()))
            }
            Err(RunError::Spawn(err)) => {
                FetchOutcome::Failed(format!("cannot run zai-usage: {err}"))
            }
            Ok(out) if out.status != Some(0) => FetchOutcome::Failed(match out.status {
                Some(code) => format!("zai-usage exited with status {code}"),
                None => "zai-usage was killed by a signal".to_owned(),
            }),
            Ok(out) => match parse_quota_json(&out.stdout, now_ms()) {
                Ok(snap) => {
                    if let Ok(mut last) = self.last.lock() {
                        *last = Some(snap);
                    }
                    FetchOutcome::Done
                }
                Err(err) => FetchOutcome::Failed(err),
            },
        }
    }

    fn apply_local(
        &self,
        roots: &Roots,
        snaps: &mut Vec<QuotaSnapshot>,
        now_ms: i64,
    ) -> Result<(), String> {
        let Some(report) = read_report(&db_path(&roots.home), now_ms, self.lookback)? else {
            return Ok(());
        };
        let Some(newest_429) = report.newest_live_created_ms else {
            return Ok(());
        };
        let cached_fetched_ms = snaps.iter().filter_map(|s| s.fetched_at_ms).max();
        if cached_fetched_ms.map_or(true, |t| newest_429 > t) {
            *snaps = vec![report.snapshot];
        }
        Ok(())
    }
}

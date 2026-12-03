//! OpenCode "exhausted until", from the z.ai rate-limit errors in `opencode.db`.
//!
//! OpenCode has no quota command and its plan reports no percentage, so the only quota signal
//! is a 429 assistant message whose text says when the limit resets. The database is opened
//! read-only (ADR 0002); nothing is spawned and nothing touches the network (ADR 0004).
//!
//! The reset text, `Usage limit reached for 5 hour. Your limit will reset at 2026-12-01
//! 15:00:39`, carries no zone. z.ai writes it in China Standard Time (UTC+8): in the same
//! error, its `x-log-id` header starts with the local stamp `20261201140551` while the `date`
//! header says `06:05:51 GMT`. The time is converted with that fixed offset.

use std::path::Path;

use serde::Deserialize;

use super::runner::CommandRunner;
use super::{FetchOutcome, QuotaProvider, QuotaSnapshot, QuotaWindow, WindowQuota};
use crate::sources::opencode::{db_path, open_read_only};
use crate::sources::{Harness, Roots};
use crate::usage::{now_ms, parse_timestamp_ms};

/// Shown in `source`, and what `toktop quota` keys its "exhausted until" wording on.
pub const SOURCE: &str = "rate-limit error";
const GROUP: &str = "z.ai";
/// z.ai's clock, hours ahead of UTC.
const ZAI_UTC_OFFSET_MS: i64 = 8 * 3_600_000;
const RESET_MARKER: &str = "reset at ";
const STAMP_LEN: usize = "2026-12-01 15:00:39".len();

#[derive(Debug, Default, Clone, Copy)]
pub struct OpencodeQuota;

/// What one read of the database found.
#[derive(Debug, Clone, PartialEq)]
pub struct OpencodeReport {
    pub snapshot: QuotaSnapshot,
    /// 429 rows that were skipped because their text did not parse.
    pub warnings: u64,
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

/// A parsed 429: which window ran out and when it resets.
#[derive(Debug, PartialEq)]
struct RateLimit {
    window: QuotaWindow,
    resets_at_ms: i64,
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

fn parse_row(data: &str) -> Row {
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
    for w in &mut snapshot.windows {
        let newest = limits.iter().find(|l| l.window == w.window);
        if let Some(limit) = newest.filter(|l| l.resets_at_ms > now_ms) {
            *w = WindowQuota {
                window: w.window,
                used_pct: Some(100.0),
                resets_at_ms: Some(limit.resets_at_ms),
                disabled: false,
            };
        }
    }
    OpencodeReport { snapshot, warnings }
}

/// Read the rate-limit errors from `db`, as of `now_ms`. `Ok(None)` when there is no database.
pub fn read_report(db: &Path, now_ms: i64) -> Result<Option<OpencodeReport>, String> {
    if !db.exists() {
        return Ok(None);
    }
    let conn = open_read_only(db).map_err(|e| format!("cannot open opencode.db: {e}"))?;
    let mut stmt = conn
        .prepare("SELECT data FROM message WHERE data LIKE '%429%' ORDER BY time_created DESC")
        .map_err(|e| format!("unsupported opencode.db schema: {e}"))?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|e| format!("cannot read opencode.db: {e}"))?;
    let (mut limits, mut warnings) = (Vec::new(), 0u64);
    for data in rows {
        match data.map(|d| parse_row(&d)) {
            Ok(Row::Limit(limit)) => limits.push(limit),
            Ok(Row::Unparsed) | Err(_) => warnings += 1,
            Ok(Row::Other) => {}
        }
    }
    Ok(Some(build(&limits, warnings, now_ms)))
}

impl QuotaProvider for OpencodeQuota {
    fn harness(&self) -> Harness {
        Harness::Opencode
    }

    fn placeholder(&self) -> QuotaSnapshot {
        QuotaSnapshot::unknown(Harness::Opencode, GROUP, SOURCE)
    }

    fn read(&self, roots: &Roots) -> Result<Vec<QuotaSnapshot>, String> {
        Ok(read_report(&db_path(&roots.home), now_ms())?
            .map(|r| vec![r.snapshot])
            .unwrap_or_default())
    }

    /// There is nothing to run: the database is the source.
    fn fetch(&self, _runner: &dyn CommandRunner) -> FetchOutcome {
        FetchOutcome::Done
    }
}

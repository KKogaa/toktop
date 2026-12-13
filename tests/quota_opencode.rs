use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::Connection;
use tempfile::TempDir;
use toktop::quota::opencode::{
    self, parse_quota_json, OpencodeQuota, OpencodeReport, SOURCE, ZAI_SOURCE,
};
use toktop::quota::{
    write_table, CommandOutput, CommandRunner, QuotaConfig, QuotaEngine, QuotaProvider,
    QuotaReport, QuotaWindow, RunError,
};
use toktop::settings::Settings;
use toktop::sources::{Harness, Roots};
use toktop::status;
use toktop::tui::home;
use toktop::usage::{now_ms, parse_timestamp_ms};

fn read_report(db: &std::path::Path, now: i64) -> Result<Option<OpencodeReport>, String> {
    opencode::read_report(db, now, Settings::bundled().opencode_lookback)
}

/// z.ai writes its reset text in UTC+8, so 15:00:39 there is 07:00:39 UTC.
const RESET_TEXT: &str = "2026-12-01 15:00:39";
const RESET_UTC: &str = "2026-12-01T07:00:39Z";

fn at(ts: &str) -> i64 {
    parse_timestamp_ms(ts).unwrap()
}

fn fixture(name: &str) -> String {
    fs::read_to_string(format!("tests/fixtures/quota/{name}")).unwrap()
}

struct NoSpawn;

impl CommandRunner for NoSpawn {
    fn run(&self, _: &str, _: &[&str], _: Duration) -> Result<CommandOutput, RunError> {
        panic!("OpenCode quota must not spawn when offline or cached");
    }
}

type Behavior = Box<dyn Fn() -> Result<CommandOutput, RunError> + Send + Sync>;

struct FakeRunner {
    calls: AtomicUsize,
    timeout: Mutex<Option<Duration>>,
    behavior: Behavior,
}

impl FakeRunner {
    fn new(behavior: Behavior) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            timeout: Mutex::new(None),
            behavior,
        })
    }

    fn printing(name: &'static str) -> Arc<Self> {
        Self::new(Box::new(move || Ok(output(0, fixture(name)))))
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl CommandRunner for FakeRunner {
    fn run(
        &self,
        program: &str,
        args: &[&str],
        timeout: Duration,
    ) -> Result<CommandOutput, RunError> {
        assert_eq!(program, "zai-usage");
        assert_eq!(args, ["--json"]);
        *self.timeout.lock().unwrap() = Some(timeout);
        self.calls.fetch_add(1, Ordering::SeqCst);
        (self.behavior)()
    }
}

fn output(status: i32, stdout: String) -> CommandOutput {
    CommandOutput {
        status: Some(status),
        stdout,
        stderr: String::new(),
    }
}

fn engine(home: &TempDir, offline: bool, runner: Arc<dyn CommandRunner>) -> QuotaEngine {
    QuotaEngine::new(
        Roots {
            home: home.path().to_path_buf(),
        },
        QuotaConfig {
            interval: Duration::from_secs(300),
            offline,
        },
        vec![Box::new(OpencodeQuota::default())],
        runner,
    )
}

fn limit_row(message: &str) -> String {
    let body = serde_json::json!({"error": {"code": "1308", "message": message}}).to_string();
    serde_json::json!({
        "role": "assistant",
        "error": {"name": "APIError", "data": {
            "message": message, "statusCode": 429, "responseBody": body
        }}
    })
    .to_string()
}

fn db(rows: &[(i64, String)]) -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("opencode.db");
    write_db(&path, rows);
    (dir, path)
}

fn write_db(path: &std::path::Path, rows: &[(i64, String)]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
         time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);
         DELETE FROM message;",
    )
    .unwrap();
    for (i, (time, data)) in rows.iter().enumerate() {
        conn.execute(
            "INSERT INTO message VALUES (?1, 's', ?2, ?2, ?3)",
            rusqlite::params![format!("m{i}"), time, data],
        )
        .unwrap();
    }
}

fn home_db_path(home: &TempDir) -> PathBuf {
    home.path().join(".local/share/opencode/opencode.db")
}

/// A creation time shortly before the reset times these tests use.
fn recorded(seconds: i64) -> i64 {
    at("2026-12-01T00:00:00Z") + seconds * 1_000
}

fn five_hour(text: &str) -> String {
    limit_row(&format!(
        "Usage limit reached for 5 hour. Your limit will reset at {text}"
    ))
}

#[test]
fn parses_zai_usage_tokens_limits_and_ignores_time_limit_and_unknown_units() {
    let snap = parse_quota_json(&fixture("zai-usage.json"), 42).unwrap();
    assert_eq!(snap.harness, Harness::Opencode);
    assert_eq!(snap.group, "z.ai");
    assert_eq!(snap.source, ZAI_SOURCE);
    assert_eq!(snap.fetched_at_ms, Some(42));
    assert_eq!(snap.windows.len(), 2);

    let five = &snap.windows[0];
    assert_eq!(five.window, QuotaWindow::FiveHour);
    assert_eq!(five.used_pct, Some(12.0));
    assert_eq!(five.left_pct(), Some(88.0));
    assert_eq!(five.resets_at_ms, Some(1_796_621_421_972));

    let week = &snap.windows[1];
    assert_eq!(week.window, QuotaWindow::Weekly);
    assert_eq!(week.used_pct, Some(34.0));
    assert_eq!(week.left_pct(), Some(66.0));
    assert_eq!(week.resets_at_ms, Some(1_796_858_445_983));
}

#[test]
fn zai_usage_missing_window_or_percentage_stays_unknown_never_zero_or_hundred() {
    let partial = r#"{"quota":{"limits":[{"type":"TOKENS_LIMIT","unit":3,"number":5,"nextResetTime":1796621421972}]}}"#;
    let snap = parse_quota_json(partial, 100).unwrap();
    assert_eq!(snap.windows[0].used_pct, None);
    assert_eq!(snap.windows[0].resets_at_ms, Some(1_796_621_421_972));
    assert_eq!(snap.windows[1].used_pct, None);
    assert_eq!(snap.windows[1].resets_at_ms, None);
}

#[test]
fn zai_usage_malformed_or_missing_limits_is_an_error() {
    assert!(parse_quota_json(&fixture("zai-usage-malformed.json"), 0).is_err());
    assert!(parse_quota_json("{}", 0).is_err());
    assert!(parse_quota_json(r#"{"quota":{}}"#, 0).is_err());
    assert!(parse_quota_json("", 0).is_err());
}

#[test]
fn fetch_runs_zai_usage_with_ten_second_timeout_and_renders_across_views() {
    let home = TempDir::new().unwrap();
    let runner = FakeRunner::printing("zai-usage.json");
    let now = now_ms();
    let snaps = engine(&home, false, runner.clone()).refresh(now);
    assert_eq!(runner.calls(), 1);
    assert_eq!(
        *runner.timeout.lock().unwrap(),
        Some(Duration::from_secs(10))
    );
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].source, ZAI_SOURCE);
    assert!(!snaps[0].stale);
    assert!(snaps[0].error.is_none());
    assert_eq!(snaps[0].windows[0].used_pct, Some(12.0));
    assert_eq!(snaps[0].windows[1].used_pct, Some(34.0));

    let mut out = Vec::new();
    write_table(&mut out, &snaps, now).unwrap();
    let table = String::from_utf8(out).unwrap();
    assert!(table.contains("OpenCode (z.ai)"), "{table}");
    assert!(table.contains("12% used"), "{table}");
    assert!(table.contains("88% left"), "{table}");
    assert!(table.contains("34% used"), "{table}");
    assert!(table.contains("66% left"), "{table}");
    assert!(!table.contains("exhausted until"), "{table}");

    let report = serde_json::to_value(QuotaReport::new(&snaps, false)).unwrap();
    let rows = report["quotas"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["harness"], "opencode");
    assert_eq!(rows[0]["group"], "z.ai");
    assert_eq!(rows[0]["window"], "five_hour");
    assert_eq!(rows[0]["used_pct"], 12.0);
    assert_eq!(rows[0]["left_pct"], 88.0);
    assert_eq!(rows[0]["source"], ZAI_SOURCE);
    assert_eq!(rows[1]["window"], "weekly");
    assert_eq!(rows[1]["used_pct"], 34.0);

    let status_text = status::quota_part(&snaps);
    assert_eq!(status_text, "opencode 66%");

    let (gauges, notes) = home::gauges(&snaps, 1_796_620_000_000, 0);
    assert_eq!(gauges.len(), 2);
    assert_eq!(gauges[0].label, "opencode z.ai 5h");
    assert_eq!(gauges[0].percent_left, Some(88.0));
    assert!(gauges[0].resets_in.is_some());
    assert_eq!(gauges[1].label, "opencode z.ai week");
    assert_eq!(gauges[1].percent_left, Some(66.0));
    assert!(notes.is_empty());
}

#[test]
fn zai_usage_failures_fall_back_to_429_with_error_and_never_invent_percentages() {
    let failures: Vec<(Behavior, &str)> = vec![
        (Box::new(|| Err(RunError::NotFound)), "not found"),
        (
            Box::new(|| Err(RunError::Timeout(Duration::from_secs(10)))),
            "timed out",
        ),
        (Box::new(|| Ok(output(1, String::new()))), "status 1"),
        (
            Box::new(|| Ok(output(0, fixture("zai-usage-malformed.json")))),
            "not valid JSON",
        ),
    ];
    for (behavior, expect) in failures {
        // Without a 429 row: unknown (None), never 0 or 100, with error set.
        let home_empty = TempDir::new().unwrap();
        let now = now_ms();
        let snaps = engine(&home_empty, false, FakeRunner::new(behavior)).refresh(now);
        assert_eq!(snaps.len(), 1, "{expect}");
        assert_eq!(snaps[0].source, SOURCE, "{expect}");
        assert!(snaps[0].windows.iter().all(|w| w.used_pct.is_none()));
        let err = snaps[0].error.as_deref().unwrap();
        assert!(err.contains(expect), "{err} should contain {expect}");
    }

    // With a live 429 row in opencode.db: falls back to "exhausted until" and sets error.
    let home_429 = TempDir::new().unwrap();
    write_db(
        &home_db_path(&home_429),
        &[(now_ms(), five_hour("2999-01-01 00:00:00"))],
    );
    let now = now_ms();
    let snaps = engine(
        &home_429,
        false,
        FakeRunner::new(Box::new(|| Err(RunError::NotFound))),
    )
    .refresh(now);
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].source, SOURCE);
    assert_eq!(snaps[0].windows[0].used_pct, Some(100.0));
    assert_eq!(snaps[0].windows[1].used_pct, None);
    assert!(snaps[0].error.as_deref().unwrap().contains("not found"));

    let mut out = Vec::new();
    write_table(&mut out, &snaps, now).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("exhausted until"), "{text}");
    assert!(text.contains("! zai-usage not found"), "{text}");
}

#[test]
fn a_fresh_429_wins_over_an_older_zai_usage_percentage_snapshot() {
    let home = TempDir::new().unwrap();
    let now = now_ms();
    // First, zai-usage succeeds and caches a percentage snapshot.
    let snaps = engine(&home, false, FakeRunner::printing("zai-usage.json")).refresh(now);
    assert_eq!(snaps[0].source, ZAI_SOURCE);
    assert_eq!(snaps[0].windows[0].used_pct, Some(12.0));

    // A fresh 429 arrives in opencode.db *after* the zai-usage fetch.
    let after_fetch = now + 10_000;
    write_db(
        &home_db_path(&home),
        &[(after_fetch, five_hour("2999-01-01 00:00:00"))],
    );
    let snaps = engine(&home, false, Arc::new(NoSpawn)).refresh(after_fetch + 1_000);
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].source, SOURCE);
    assert_eq!(snaps[0].windows[0].used_pct, Some(100.0));
    assert!(!snaps[0].stale);
}

#[test]
fn an_older_429_does_not_override_a_newer_zai_usage_snapshot() {
    let home = TempDir::new().unwrap();
    let now = now_ms();
    // An older 429 recorded before zai-usage ran.
    write_db(
        &home_db_path(&home),
        &[(now - 60_000, five_hour("2999-01-01 00:00:00"))],
    );
    let snaps = engine(&home, false, FakeRunner::printing("zai-usage.json")).refresh(now);
    assert_eq!(snaps[0].source, ZAI_SOURCE);
    assert_eq!(snaps[0].windows[0].used_pct, Some(12.0));
}

#[test]
fn a_second_instance_reuses_cached_zai_usage_without_spawning() {
    let home = TempDir::new().unwrap();
    let now = now_ms();
    engine(&home, false, FakeRunner::printing("zai-usage.json")).refresh(now);
    let snaps = engine(&home, false, Arc::new(NoSpawn)).refresh(now + 60_000);
    assert_eq!(snaps[0].source, ZAI_SOURCE);
    assert_eq!(snaps[0].windows[0].used_pct, Some(12.0));
    assert!(!snaps[0].stale);
}

#[test]
fn a_future_429_means_exhausted_until_its_reset_in_utc_plus_8() {
    let (_dir, path) = db(&[(recorded(1), five_hour(RESET_TEXT))]);
    let now = at("2026-12-01T06:30:00Z");
    let report = read_report(&path, now).unwrap().unwrap();
    let snap = report.snapshot;
    assert_eq!(
        (snap.harness, snap.group.as_str()),
        (Harness::Opencode, "z.ai")
    );
    assert_eq!(snap.source, SOURCE);
    let five = &snap.windows[0];
    assert_eq!(five.window, QuotaWindow::FiveHour);
    assert_eq!(five.used_pct, Some(100.0));
    assert_eq!(five.resets_at_ms, Some(at(RESET_UTC)));
    assert_eq!(snap.windows[1].used_pct, None);
    assert_eq!(report.warnings, 0);
}

#[test]
fn a_passed_reset_or_no_429_is_no_quota_data_not_a_percentage() {
    let (_dir, path) = db(&[(recorded(1), five_hour(RESET_TEXT))]);
    let after = at("2026-12-01T07:00:40Z");
    let snap = read_report(&path, after).unwrap().unwrap().snapshot;
    assert!(snap
        .windows
        .iter()
        .all(|w| w.used_pct.is_none() && w.resets_at_ms.is_none()));

    let (_dir, empty) = db(&[(recorded(1), r#"{"role":"assistant"}"#.to_owned())]);
    let snap = read_report(&empty, after).unwrap().unwrap().snapshot;
    assert!(snap.windows.iter().all(|w| w.used_pct.is_none()));

    let mut out = Vec::new();
    write_table(&mut out, &[snap], after).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(text.matches("no quota data").count(), 2);
    assert!(!text.contains('%'));
}

#[test]
fn only_the_newest_429_per_window_counts() {
    let newer = five_hour("2026-12-01 10:00:00");
    let older = five_hour("2026-12-01 20:00:00");
    let (_dir, path) = db(&[(recorded(1), older), (recorded(2), newer)]);
    let snap = read_report(&path, at("2026-12-01T01:00:00Z"))
        .unwrap()
        .unwrap()
        .snapshot;
    assert_eq!(
        snap.windows[0].resets_at_ms,
        Some(at("2026-12-01T02:00:00Z"))
    );
}

#[test]
fn a_429_that_does_not_parse_is_skipped_and_counted() {
    let rows = [
        (
            recorded(4),
            r#"{"error":{"data":{"statusCode":429,"message":"slow down"}}}"#.to_owned(),
        ),
        (recorded(3), "{not json 429".to_owned()),
        (recorded(2), five_hour("not a time at all!!!")),
        (recorded(1), five_hour(RESET_TEXT)),
    ];
    let (_dir, path) = db(&rows);
    let report = read_report(&path, at("2026-12-01T06:30:00Z"))
        .unwrap()
        .unwrap();
    assert_eq!(report.warnings, 3);
    assert_eq!(report.snapshot.windows[0].resets_at_ms, Some(at(RESET_UTC)));
}

#[test]
fn a_429_older_than_the_weekly_window_is_not_read() {
    let now = at("2026-12-01T06:30:00Z");
    let week = 7 * 86_400_000;
    let (_dir, path) = db(&[(now - week - 2 * 86_400_000, five_hour(RESET_TEXT))]);
    let report = read_report(&path, now).unwrap().unwrap();
    assert!(report.snapshot.windows.iter().all(|w| w.used_pct.is_none()));

    let (_dir, path) = db(&[(now - week, five_hour(RESET_TEXT))]);
    let report = read_report(&path, now).unwrap().unwrap();
    assert_eq!(report.snapshot.windows[0].used_pct, Some(100.0));
}

#[test]
fn a_weekly_limit_fills_the_weekly_window() {
    let row = limit_row("Weekly usage limit reached. Your limit will reset at 2026-12-07 00:00:00");
    let (_dir, path) = db(&[(recorded(0) - 60_000, row)]);
    let snap = read_report(&path, at("2026-12-01T00:00:00Z"))
        .unwrap()
        .unwrap()
        .snapshot;
    assert_eq!(snap.windows[0].used_pct, None);
    assert_eq!(snap.windows[1].used_pct, Some(100.0));
}

#[test]
fn a_missing_database_has_nothing_and_never_panics() {
    let dir = TempDir::new().unwrap();
    assert_eq!(read_report(&dir.path().join("none.db"), 0), Ok(None));
    let bad = dir.path().join("opencode.db");
    fs::write(&bad, "not sqlite").unwrap();
    assert!(read_report(&bad, 0).is_err());
}

#[test]
fn the_engine_shows_exhausted_until_offline_without_spawning_and_forgets_it_after_reset() {
    let home = TempDir::new().unwrap();
    // Far in the future, so it is live whenever the real clock is read.
    write_db(
        &home_db_path(&home),
        &[(now_ms(), five_hour("2999-01-01 00:00:00"))],
    );

    let eng = engine(&home, true, Arc::new(NoSpawn));
    let now = now_ms();
    let snaps = eng.refresh(now);
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].windows[0].used_pct, Some(100.0));
    assert!(!snaps[0].stale);
    let mut out = Vec::new();
    write_table(&mut out, &snaps, now).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("exhausted until"), "{text}");
    assert!(text.contains("no quota data"), "{text}");

    // The limit is gone: the cached exhausted snapshot must not linger.
    write_db(&home_db_path(&home), &[]);
    let snaps = eng.refresh(now + 1);
    assert!(snaps[0].windows.iter().all(|w| w.used_pct.is_none()));
    let _ = OpencodeQuota::default().harness();
}

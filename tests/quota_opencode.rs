use std::path::PathBuf;
use std::sync::Arc;

use rusqlite::Connection;
use tempfile::TempDir;
use toktop::quota::opencode::{read_report, OpencodeQuota};
use toktop::quota::{
    write_table, CommandOutput, CommandRunner, QuotaConfig, QuotaEngine, QuotaProvider,
    QuotaWindow, RunError,
};
use toktop::sources::{Harness, Roots};
use toktop::usage::parse_timestamp_ms;

/// z.ai writes its reset text in UTC+8, so 15:00:39 there is 07:00:39 UTC.
const RESET_TEXT: &str = "2026-12-01 15:00:39";
const RESET_UTC: &str = "2026-12-01T07:00:39Z";

fn at(ts: &str) -> i64 {
    parse_timestamp_ms(ts).unwrap()
}

struct NoSpawn;

impl CommandRunner for NoSpawn {
    fn run(&self, _: &str, _: &[&str], _: std::time::Duration) -> Result<CommandOutput, RunError> {
        panic!("OpenCode quota never spawns a process");
    }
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
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
         time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);",
    )
    .unwrap();
    for (i, (time, data)) in rows.iter().enumerate() {
        conn.execute(
            "INSERT INTO message VALUES (?1, 's', ?2, ?2, ?3)",
            rusqlite::params![format!("m{i}"), time, data],
        )
        .unwrap();
    }
    (dir, path)
}

fn five_hour(text: &str) -> String {
    limit_row(&format!(
        "Usage limit reached for 5 hour. Your limit will reset at {text}"
    ))
}

#[test]
fn a_future_429_means_exhausted_until_its_reset_in_utc_plus_8() {
    let (_dir, path) = db(&[(1000, five_hour(RESET_TEXT))]);
    let now = at("2026-12-01T06:30:00Z");
    let report = read_report(&path, now).unwrap().unwrap();
    let snap = report.snapshot;
    assert_eq!(
        (snap.harness, snap.group.as_str()),
        (Harness::Opencode, "z.ai")
    );
    assert_eq!(snap.source, "rate-limit error");
    let five = &snap.windows[0];
    assert_eq!(five.window, QuotaWindow::FiveHour);
    assert_eq!(five.used_pct, Some(100.0));
    assert_eq!(five.resets_at_ms, Some(at(RESET_UTC)));
    assert_eq!(snap.windows[1].used_pct, None);
    assert_eq!(report.warnings, 0);
}

#[test]
fn a_passed_reset_or_no_429_is_no_quota_data_not_a_percentage() {
    let (_dir, path) = db(&[(1000, five_hour(RESET_TEXT))]);
    let after = at("2026-12-01T07:00:40Z");
    let snap = read_report(&path, after).unwrap().unwrap().snapshot;
    assert!(snap
        .windows
        .iter()
        .all(|w| w.used_pct.is_none() && w.resets_at_ms.is_none()));

    let (_dir, empty) = db(&[(1, r#"{"role":"assistant"}"#.to_owned())]);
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
    let (_dir, path) = db(&[(2000, newer), (1000, older)]);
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
            4000,
            r#"{"error":{"data":{"statusCode":429,"message":"slow down"}}}"#.to_owned(),
        ),
        (3000, "{not json 429".to_owned()),
        (2000, five_hour("not a time at all!!!")),
        (1000, five_hour(RESET_TEXT)),
    ];
    let (_dir, path) = db(&rows);
    let report = read_report(&path, at("2026-12-01T06:30:00Z"))
        .unwrap()
        .unwrap();
    assert_eq!(report.warnings, 3);
    assert_eq!(report.snapshot.windows[0].resets_at_ms, Some(at(RESET_UTC)));
}

#[test]
fn a_weekly_limit_fills_the_weekly_window() {
    let row = limit_row("Weekly usage limit reached. Your limit will reset at 2026-12-07 00:00:00");
    let (_dir, path) = db(&[(1, row)]);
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
    std::fs::write(&bad, "not sqlite").unwrap();
    assert!(read_report(&bad, 0).is_err());
}

#[test]
fn the_engine_shows_exhausted_until_offline_without_spawning_and_forgets_it_after_reset() {
    let home = TempDir::new().unwrap();
    let dir = home.path().join(".local/share/opencode");
    std::fs::create_dir_all(&dir).unwrap();
    let conn = Connection::open(dir.join("opencode.db")).unwrap();
    conn.execute_batch("CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL);").unwrap();
    // Far in the future, so it is live whenever the real clock is read.
    let row = five_hour("2999-01-01 00:00:00");
    conn.execute("INSERT INTO message VALUES ('m', 's', 1, 1, ?1)", [row])
        .unwrap();
    drop(conn);

    let config = QuotaConfig {
        offline: true,
        ..QuotaConfig::default()
    };
    let engine = QuotaEngine::new(
        Roots {
            home: home.path().to_owned(),
        },
        config,
        vec![Box::new(OpencodeQuota)],
        Arc::new(NoSpawn),
    );
    let now = toktop::usage::now_ms();
    let snaps = engine.refresh(now);
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].windows[0].used_pct, Some(100.0));
    assert!(!snaps[0].stale);
    let mut out = Vec::new();
    write_table(&mut out, &snaps, now).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("exhausted until"), "{text}");
    assert!(text.contains("no quota data"), "{text}");

    // The limit is gone: the cached exhausted snapshot must not linger.
    let conn = Connection::open(dir.join("opencode.db")).unwrap();
    conn.execute("DELETE FROM message", []).unwrap();
    drop(conn);
    let snaps = engine.refresh(now + 1);
    assert!(snaps[0].windows.iter().all(|w| w.used_pct.is_none()));
    let _ = OpencodeQuota.harness();
}

#[path = "common/toktop_bin.rs"]
mod toktop_bin;

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;
use toktop::sources::{self, copilot, Harness, Roots, Status};

fn create_copilot_db(home: &Path, wal_mode: bool) -> PathBuf {
    let dir = home.join(".copilot");
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("session-store.db");
    let conn = Connection::open(&db_path).unwrap();
    if wal_mode {
        conn.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
    }
    conn.execute_batch(
        "CREATE TABLE sessions (
            id TEXT PRIMARY KEY,
            cwd TEXT,
            repository TEXT
        );
        CREATE TABLE assistant_usage_events (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id TEXT NOT NULL,
            model TEXT NOT NULL,
            input_tokens INTEGER,
            output_tokens INTEGER,
            cache_read_tokens INTEGER,
            cache_write_tokens INTEGER,
            created_at TEXT
        );",
    )
    .unwrap();
    db_path
}

fn insert_session(conn: &Connection, id: &str, cwd: Option<&str>, repo: Option<&str>) {
    conn.execute(
        "INSERT INTO sessions (id, cwd, repository) VALUES (?1, ?2, ?3)",
        rusqlite::params![id, cwd, repo],
    )
    .unwrap();
}

#[allow(clippy::too_many_arguments)]
fn insert_usage(
    conn: &Connection,
    session_id: &str,
    model: &str,
    input: i64,
    output: i64,
    cache_read: i64,
    cache_write: i64,
    created_at: &str,
) {
    conn.execute(
        "INSERT INTO assistant_usage_events \
         (session_id, model, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            session_id,
            model,
            input,
            output,
            cache_read,
            cache_write,
            created_at
        ],
    )
    .unwrap();
}

#[test]
fn collect_db_subtracts_cache_tokens_from_input_and_joins_sessions() {
    let home = TempDir::new().unwrap();
    let db_path = create_copilot_db(home.path(), false);
    let conn = Connection::open(&db_path).unwrap();
    insert_session(&conn, "s-1", Some("/work/demo"), Some("owner/demo"));
    insert_session(&conn, "s-2", None, Some("owner/fallback"));
    insert_usage(
        &conn,
        "s-1",
        "gpt-6-luna",
        10_000,
        250,
        7_000,
        2_000,
        "2026-12-07T23:05:10.243Z",
    );
    insert_usage(
        &conn,
        "s-2",
        "claude-sonnet-4-5",
        5_000,
        100,
        3_000,
        0,
        "2026-12-07 22:00:00",
    );
    insert_usage(&conn, "s-1", "", 100, 10, 0, 0, "2026-12-07T23:05:11Z");
    insert_usage(
        &conn,
        "s-1",
        "gpt-6-luna",
        0,
        0,
        0,
        0,
        "2026-12-07T23:05:12Z",
    );
    drop(conn);

    let usage = copilot::collect_db(&db_path);
    assert!(usage.unsupported_schema.is_none());
    assert_eq!(usage.warnings, 1);
    assert_eq!(usage.events.len(), 2);

    let first = &usage.events[0];
    assert_eq!(first.harness, Harness::Copilot);
    assert_eq!(first.model, "gpt-6-luna");
    assert_eq!(first.project, "/work/demo");
    assert_eq!(first.cwd.as_deref(), Some("/work/demo"));
    assert_eq!(first.subagent, None);
    assert_eq!(first.session, "s-1");
    assert_eq!(first.timestamp, "2026-12-07T23:05:10.243Z");
    assert_eq!(first.input, 1_000);
    assert_eq!(first.output, 250);
    assert_eq!(first.cache_read, 7_000);
    assert_eq!(first.cache_write, 2_000);

    let second = &usage.events[1];
    assert_eq!(second.project, "owner/fallback");
    assert_eq!(second.cwd, None);
    assert_eq!(second.timestamp, "2026-12-07T22:00:00Z");
    assert_eq!(second.input, 2_000);
    assert_eq!(second.output, 100);
    assert_eq!(second.cache_read, 3_000);
    assert_eq!(second.cache_write, 0);
}

#[test]
fn unsupported_schema_reports_hint() {
    let home = TempDir::new().unwrap();
    let dir = home.path().join(".copilot");
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("session-store.db");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch("CREATE TABLE sessions (id TEXT PRIMARY KEY);")
        .unwrap();
    drop(conn);

    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let collected = sources::collect(&roots);
    let cp = collected
        .iter()
        .find(|s| s.harness == Harness::Copilot)
        .unwrap();
    assert_eq!(cp.status, Status::UnsupportedSchema);
    assert!(cp
        .hint
        .as_deref()
        .unwrap()
        .contains("assistant_usage_events"));
}

#[test]
fn incremental_cache_reuses_and_invalidates_copilot_wal_db() {
    let home = TempDir::new().unwrap();
    let db_path = create_copilot_db(home.path(), true);
    let conn = Connection::open(&db_path).unwrap();
    insert_session(&conn, "s-1", Some("/work/demo"), None);
    insert_usage(
        &conn,
        "s-1",
        "gpt-6-luna",
        1_000,
        50,
        600,
        0,
        "2026-12-07T23:05:10Z",
    );

    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let (cold, cold_stats) = sources::collect_with_stats(&roots);
    assert!(!cold_stats.db_reused);
    assert_eq!(
        cold.iter()
            .find(|s| s.harness == Harness::Copilot)
            .unwrap()
            .events
            .len(),
        1
    );

    let (warm, warm_stats) = sources::collect_with_stats(&roots);
    assert!(warm_stats.db_reused);
    assert_eq!(
        warm.iter()
            .find(|s| s.harness == Harness::Copilot)
            .unwrap()
            .events
            .len(),
        1
    );

    insert_usage(
        &conn,
        "s-1",
        "gpt-6-luna",
        2_000,
        80,
        1_500,
        0,
        "2026-12-07T23:06:10Z",
    );
    let (updated, updated_stats) = sources::collect_with_stats(&roots);
    assert!(!updated_stats.db_reused);
    assert_eq!(
        updated
            .iter()
            .find(|s| s.harness == Harness::Copilot)
            .unwrap()
            .events
            .len(),
        2
    );
}

#[test]
fn summary_projects_and_sessions_cli_include_copilot() {
    let home = TempDir::new().unwrap();
    let db_path = create_copilot_db(home.path(), false);
    let conn = Connection::open(&db_path).unwrap();
    insert_session(&conn, "cp-sess-1", Some("/work/copilot-app"), None);
    insert_usage(
        &conn,
        "cp-sess-1",
        "claude-sonnet-4-5",
        4_000,
        200,
        3_000,
        0,
        "2026-12-07T23:05:10Z",
    );
    drop(conn);

    let run = |args: &[&str]| -> Value {
        let out = toktop_bin::toktop()
            .args(args)
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path().join(".config"))
            .env_remove("XDG_CACHE_HOME")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };

    let summary = run(&["summary", "--json"]);
    let cp = summary["harnesses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["harness"] == "copilot")
        .unwrap();
    assert_eq!(cp["status"], "found");
    assert_eq!(
        cp["totals"],
        json!({"input": 1000, "output": 200, "cache_read": 3000, "cache_write": 0})
    );
    assert_eq!(cp["usage"][0]["model"], "claude-sonnet-4-5");
    assert!((cp["usage"][0]["cache_hit_ratio"].as_f64().unwrap() - 0.75).abs() < 1e-9);

    let projects = run(&["projects", "--json"]);
    let proj = &projects["projects"][0];
    assert_eq!(proj["project"], "/work/copilot-app");
    assert_eq!(proj["harnesses"][0]["harness"], "copilot");

    let sessions = run(&["sessions", "--project", "/work/copilot-app", "--json"]);
    let sess = &sessions["sessions"][0];
    assert_eq!(sess["session"], "cp-sess-1");
    assert_eq!(sess["harness"], "copilot");
}

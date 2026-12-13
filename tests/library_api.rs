//! The public `toktop::api` surface, built with `--no-default-features` in CI.
//! Uses only `toktop::api` and synthetic fixtures; never spawns a vendor CLI.

use std::fs;
use std::path::PathBuf;
use std::sync::Once;

use serde_json::{json, Value};
use tempfile::TempDir;
use toktop::api::{self, Harness, QuotaConfig, QuotaSnapshot, QuotaWindow, Roots, Window};

const FETCHED_MS: i64 = 1_796_126_400_000;
const NOW_MS: i64 = FETCHED_MS + 60_000;

/// Point PATH at an empty dir so a regression that spawns fails instead of running real CLIs.
fn no_vendor_clis() {
    static EMPTY_PATH: Once = Once::new();
    EMPTY_PATH.call_once(|| {
        let dir = std::env::temp_dir().join("toktop-library-api-empty-path");
        fs::create_dir_all(&dir).unwrap();
        std::env::set_var("PATH", dir);
    });
}

fn home_with_claude_quota() -> (TempDir, Roots) {
    no_vendor_clis();
    let home = TempDir::new().unwrap();
    fs::copy(
        "tests/fixtures/quota/claude-full.json",
        home.path().join(".claude.json"),
    )
    .unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    (home, roots)
}

fn claude(snapshots: &[QuotaSnapshot]) -> &QuotaSnapshot {
    snapshots
        .iter()
        .find(|s| s.harness == Harness::ClaudeCode)
        .expect("claude-code snapshot")
}

#[test]
fn cached_quota_has_usage_reset_and_pace_per_window() {
    let (_home, roots) = home_with_claude_quota();

    let snapshots = api::quota_cached(&roots, QuotaConfig::default(), NOW_MS);

    let snap = claude(&snapshots);
    assert!(!snap.stale);
    assert_eq!(snap.fetched_at_ms, Some(FETCHED_MS));
    let five = &snap.windows[0];
    assert_eq!(five.window, QuotaWindow::FiveHour);
    assert_eq!(five.used_pct, Some(29.0));
    assert_eq!(five.resets_at_ms, Some(FETCHED_MS + 3 * 3_600_000 + 123));
    let pace = five.pace_at(NOW_MS);
    assert_eq!(pace.window_seconds, Some(18_000));
    let elapsed = pace.elapsed_pct.unwrap();
    assert!((40.0..41.0).contains(&elapsed), "elapsed {elapsed}");
    assert!((pace.pace.unwrap() - 29.0 / elapsed).abs() < 1e-9);
    assert_eq!(snap.windows[1].window, QuotaWindow::Weekly);
    assert_eq!(snap.windows[1].used_pct, Some(43.0));
}

#[test]
fn offline_refresh_never_spawns_and_report_matches_quota_json_shape() {
    let (_home, roots) = home_with_claude_quota();
    let config = QuotaConfig {
        offline: true,
        ..QuotaConfig::default()
    };

    let snapshots = api::quota_refresh(&roots, config, NOW_MS);
    let report = serde_json::to_value(api::quota_report(&snapshots, true, NOW_MS)).unwrap();

    assert_eq!(claude(&snapshots).windows[0].used_pct, Some(29.0));
    assert_eq!(report["schema_version"], api::JSON_SCHEMA_VERSION);
    assert_eq!(report["offline"], true);
    let row = report["quotas"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["harness"] == "claude-code" && r["window"] == "five_hour")
        .unwrap();
    assert_eq!(row["used_pct"], 29.0);
    assert_eq!(row["left_pct"], 71.0);
    assert_eq!(row["resets_at"], "2026-12-01T15:00:00Z");
    assert_eq!(row["stale"], false);
    assert!(row["pace"].as_f64().is_some());
}

fn claude_line(id: &str, cwd: &str, timestamp: &str, input: u64, output: u64) -> String {
    json!({
        "type": "assistant",
        "timestamp": timestamp,
        "sessionId": "sess-1",
        "cwd": cwd,
        "requestId": format!("req-{id}"),
        "message": {
            "id": format!("msg-{id}"),
            "model": "claude-sonnet-5-5",
            "usage": {
                "input_tokens": input,
                "output_tokens": output,
                "cache_read_input_tokens": 0,
                "cache_creation_input_tokens": 0
            }
        }
    })
    .to_string()
}

#[test]
fn cost_groups_usage_per_cwd_and_filters_by_window_and_cwd() {
    no_vendor_clis();
    let home = TempDir::new().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let dir = home.path().join(".claude/projects/-workspace-alpha");
    fs::create_dir_all(&dir).unwrap();
    let lines = [
        claude_line("1", "/workspace/alpha", "2026-12-01T11:00:00Z", 1_000, 200),
        claude_line(
            "2",
            "/workspace/alpha/sub",
            "2026-12-01T11:30:00Z",
            500,
            100,
        ),
        claude_line("3", "/workspace/beta", "2026-12-01T11:45:00Z", 7, 7),
        claude_line(
            "4",
            "/workspace/alpha",
            "2026-10-01T11:00:00Z",
            9_999,
            9_999,
        ),
    ];
    fs::write(dir.join("sess-1.jsonl"), lines.join("\n") + "\n").unwrap();

    let filter = [PathBuf::from("/workspace/alpha")];
    let (report, _notice) = api::cost(&roots, Some(Window::D7), &filter, NOW_MS);

    assert_eq!(report.schema_version, api::JSON_SCHEMA_VERSION);
    assert_eq!(report.window, Window::D7);
    assert_eq!(report.entries.len(), 1);
    let entry = &report.entries[0];
    assert_eq!(entry.cwd, "/workspace/alpha");
    assert_eq!(entry.harness, Harness::ClaudeCode);
    assert_eq!(entry.model, "claude-sonnet-5-5");
    assert_eq!((entry.input, entry.output), (1_500, 300));
    let json: Value = serde_json::to_value(&report).unwrap();
    assert_eq!(json["entries"][0]["sessions"], 1);
}

#[path = "common/toktop_bin.rs"]
mod toktop_bin;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Output;

use serde_json::Value;
use tempfile::TempDir;

const FIXTURE: &str = "tests/fixtures/quota/claude-full.json";

/// Run `toktop` with an isolated HOME and a PATH holding only `bin` (a fake `claude`).
fn run(home: &Path, bin: &Path, args: &[&str]) -> Output {
    toktop_bin::toktop()
        .args(args)
        .env("HOME", home)
        .env("PATH", bin)
        .env("TZ", "UTC")
        .env_remove("XDG_CACHE_HOME")
        .output()
        .unwrap()
}

/// A fake `claude` that records that it ran and stamps the quota file with the current time.
fn fake_claude(bin: &Path, home: &Path) {
    let marker = home.join("claude-ran");
    let body = format!(
        "#!/bin/sh\nPATH=/usr/bin:/bin\n[ \"$1\" = \"-p\" ] && [ \"$2\" = \"/usage\" ] || exit 9\n\
         echo ran > {marker}\n\
         now=$(date +%s%3N)\n\
         sed \"s/1796126400000/$now/\" {FIXTURE} > {json}\n",
        marker = marker.display(),
        json = home.join(".claude.json").display(),
        FIXTURE = Path::new(FIXTURE).canonicalize().unwrap().display(),
    );
    let path = bin.join("claude");
    fs::write(&path, body).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn json(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn offline_json_has_one_entry_per_window_and_never_spawns() {
    let (home, bin) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    fake_claude(bin.path(), home.path());
    fs::copy(FIXTURE, home.path().join(".claude.json")).unwrap();

    let out = run(home.path(), bin.path(), &["quota", "--json", "--offline"]);
    assert!(!home.path().join("claude-ran").exists());
    let report = json(&out);
    assert_eq!(report["schema_version"], 1);
    let rows: Vec<&Value> = report["quotas"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["harness"] == "claude-code")
        .collect();
    assert_eq!(rows.len(), 2);
    let five = &rows[0];
    assert_eq!(five["harness"], "claude-code");
    assert_eq!(five["group"], "all");
    assert_eq!(five["window"], "five_hour");
    assert_eq!(five["used_pct"], 29.0);
    assert_eq!(five["left_pct"], 71.0);
    assert_eq!(five["resets_at"], "2026-12-01T15:00:00Z");
    assert_eq!(five["fetched_at"], "2026-12-01T12:00:00Z");
    assert_eq!(five["window_seconds"], 18000);
    assert!(five["elapsed_pct"].is_number());
    assert!(five["pace"].is_number());
    assert_eq!(five["stale"], true, "fixture is long past 3x the interval");
    assert!(five["error"].is_null());
    assert_eq!(rows[1]["window"], "weekly");
    assert_eq!(rows[1]["window_seconds"], 604800);
    assert_eq!(rows[1]["used_pct"], 43.0);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(!text.contains("SECRET-SENTINEL"), "account fields leaked");
}

#[test]
fn text_output_shows_pct_reset_and_as_of_in_local_time() {
    let (home, bin) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    fs::copy(FIXTURE, home.path().join(".claude.json")).unwrap();
    let out = run(home.path(), bin.path(), &["--offline", "quota"]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("Claude Code (all)"), "{text}");
    assert!(text.contains("as of Tue 01 Dec 12:00"), "{text}");
    assert!(text.contains("STALE"), "{text}");
    let five = text
        .lines()
        .find(|l| l.contains("5h") && l.contains("used"))
        .unwrap();
    assert!(
        five.contains("29% used") && five.contains("71% left"),
        "{five}"
    );
    assert!(five.contains("resets Tue 01 Dec 15:00"), "{five}");
    assert!(!text.contains("SECRET-SENTINEL"));
}

#[test]
fn online_run_spawns_claude_once_then_reuses_the_cache() {
    let (home, bin) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    fake_claude(bin.path(), home.path());
    fs::copy(FIXTURE, home.path().join(".claude.json")).unwrap();

    let report = json(&run(home.path(), bin.path(), &["quota", "--json"]));
    assert!(home.path().join("claude-ran").exists());
    assert_eq!(report["quotas"][0]["stale"], false);
    assert!(report["quotas"][0]["error"].is_null());
    assert!(home.path().join(".cache/toktop/quota.json").exists());

    fs::remove_file(home.path().join("claude-ran")).unwrap();
    json(&run(home.path(), bin.path(), &["quota", "--json"]));
    assert!(
        !home.path().join("claude-ran").exists(),
        "second run spawned"
    );
}

#[test]
fn missing_claude_keeps_the_last_snapshot_and_reports_the_error() {
    let (home, bin) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    fs::copy(FIXTURE, home.path().join(".claude.json")).unwrap();
    let report = json(&run(home.path(), bin.path(), &["quota", "--json"]));
    let five = &report["quotas"][0];
    assert_eq!(five["used_pct"], 29.0);
    assert_eq!(five["stale"], true);
    assert_eq!(five["error"], "claude CLI not found");
    assert_eq!(five["fetched_at"], "2026-12-01T12:00:00Z");
}

#[test]
fn no_data_at_all_prints_unknown_not_zero() {
    let (home, bin) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let report = json(&run(
        home.path(),
        bin.path(),
        &["quota", "--json", "--offline"],
    ));
    let five = &report["quotas"][0];
    assert!(five["used_pct"].is_null() && five["left_pct"].is_null());
    assert!(five["fetched_at"].is_null());
    assert_eq!(five["window_seconds"], 18000);
    assert!(five["elapsed_pct"].is_null());
    assert!(five["pace"].is_null());
    let text = run(home.path(), bin.path(), &["quota", "--offline"]);
    assert!(String::from_utf8_lossy(&text.stdout).contains('?'));
}

#[test]
fn quota_json_and_text_expose_window_pace_fields_for_all_sources() {
    use toktop::quota::{write_table, QuotaReport, QuotaSnapshot, QuotaWindow, WindowQuota};
    use toktop::sources::Harness;
    use toktop::usage::parse_timestamp_ms;

    let now = parse_timestamp_ms("2026-12-12T15:59:00Z").unwrap();
    let weekly_reset = parse_timestamp_ms("2026-12-14T15:59:00Z").unwrap();
    let snapshots = vec![
        QuotaSnapshot {
            harness: Harness::ClaudeCode,
            group: "all".to_owned(),
            windows: vec![
                WindowQuota {
                    window: QuotaWindow::FiveHour,
                    used_pct: Some(50.0),
                    resets_at_ms: Some(now + 9_000_000),
                    disabled: false,
                    entitlement: None,
                    remaining: None,
                    overage_permitted: None,
                },
                WindowQuota {
                    window: QuotaWindow::Weekly,
                    used_pct: Some(74.0),
                    resets_at_ms: Some(weekly_reset),
                    disabled: false,
                    entitlement: None,
                    remaining: None,
                    overage_permitted: None,
                },
            ],
            fetched_at_ms: Some(now),
            source: "claude-usage".to_owned(),
            stale: false,
            error: None,
            plan: None,
        },
        QuotaSnapshot {
            harness: Harness::Agy,
            group: "Gemini Models".to_owned(),
            windows: vec![
                WindowQuota {
                    window: QuotaWindow::FiveHour,
                    used_pct: Some(10.0),
                    resets_at_ms: Some(now + 17_950_000),
                    disabled: false,
                    entitlement: None,
                    remaining: None,
                    overage_permitted: None,
                },
                WindowQuota {
                    window: QuotaWindow::Weekly,
                    used_pct: None,
                    resets_at_ms: None,
                    disabled: false,
                    entitlement: None,
                    remaining: None,
                    overage_permitted: None,
                },
            ],
            fetched_at_ms: Some(now),
            source: "agy-quota".to_owned(),
            stale: false,
            error: None,
            plan: None,
        },
        QuotaSnapshot {
            harness: Harness::Opencode,
            group: "z.ai".to_owned(),
            windows: vec![WindowQuota {
                window: QuotaWindow::FiveHour,
                used_pct: Some(25.0),
                resets_at_ms: Some(now + 9_000_000),
                disabled: false,
                entitlement: None,
                remaining: None,
                overage_permitted: None,
            }],
            fetched_at_ms: Some(now),
            source: "zai-usage".to_owned(),
            stale: false,
            error: None,
            plan: None,
        },
    ];

    let report = serde_json::to_value(QuotaReport::at(&snapshots, false, now)).unwrap();
    assert_eq!(report["schema_version"], 1);
    let rows = report["quotas"].as_array().unwrap();
    assert_eq!(rows.len(), 5);

    assert_eq!(rows[0]["window_seconds"], 18000);
    assert!((rows[0]["elapsed_pct"].as_f64().unwrap() - 50.0).abs() < 1e-6);
    assert!((rows[0]["pace"].as_f64().unwrap() - 1.0).abs() < 1e-6);

    assert_eq!(rows[1]["window_seconds"], 604800);
    let weekly_elapsed = rows[1]["elapsed_pct"].as_f64().unwrap();
    assert!((weekly_elapsed - (100.0 * 5.0 / 7.0)).abs() < 1e-6);
    assert!((rows[1]["pace"].as_f64().unwrap() - (74.0 / weekly_elapsed)).abs() < 1e-6);

    assert_eq!(rows[2]["window_seconds"], 18000);
    assert!(rows[2]["elapsed_pct"].as_f64().unwrap() < 1.0);
    assert!(rows[2]["pace"].is_null());

    assert_eq!(rows[3]["window_seconds"], 604800);
    assert!(rows[3]["elapsed_pct"].is_null());
    assert!(rows[3]["pace"].is_null());

    assert_eq!(rows[4]["window_seconds"], 18000);
    assert!((rows[4]["elapsed_pct"].as_f64().unwrap() - 50.0).abs() < 1e-6);
    assert!((rows[4]["pace"].as_f64().unwrap() - 0.5).abs() < 1e-6);

    let mut out = Vec::new();
    write_table(&mut out, &snapshots, now).unwrap();
    let table = String::from_utf8(out).unwrap();
    assert!(
        table.contains("71% of window gone, pace 1.04"),
        "missing weekly pace in:\n{table}"
    );
    assert!(
        table.contains("50% of window gone, pace 1.00"),
        "missing 5h pace in:\n{table}"
    );
    assert!(
        table.contains("50% of window gone, pace 0.50"),
        "missing z.ai pace in:\n{table}"
    );
    let agy_5h = table
        .lines()
        .find(|l| l.contains("10% used") && l.contains("90% left"))
        .unwrap();
    assert!(agy_5h.contains("0% of window gone"), "{agy_5h}");
    assert!(!agy_5h.contains("pace"), "{agy_5h}");
}

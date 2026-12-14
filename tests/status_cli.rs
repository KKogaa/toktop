#[path = "common/toktop_bin.rs"]
mod toktop_bin;

use std::fs;
use std::path::Path;
use std::process::Output;

use tempfile::TempDir;

fn run(home: &Path, extra_env: &[(&str, &str)]) -> Output {
    let mut cmd = toktop_bin::toktop();
    cmd.arg("status")
        .env("HOME", home)
        .env("PATH", home.join("empty-bin"))
        .env_remove("XDG_CACHE_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("NO_COLOR");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn stdout(out: &Output) -> String {
    assert!(out.status.success(), "{:?}", out);
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// `~/.claude.json` with 20% used in the 5h window and 40% in the weekly one, fetched now.
fn write_claude_quota(home: &Path) {
    let json = format!(
        r#"{{"cachedUsageUtilization":{{"fetchedAtMs":{},"utilization":{{
        "five_hour":{{"utilization":20,"utilization_precise":20.0,"resets_at":"2099-01-01T00:00:00+00:00"}},
        "seven_day":{{"utilization":40,"utilization_precise":40.0,"resets_at":"2099-01-02T00:00:00+00:00"}}}}}}}}"#,
        now_ms()
    );
    fs::write(home.join(".claude.json"), json).unwrap();
}

/// toktop's own cache holding an agy snapshot with `used` percent used in both windows.
fn write_agy_cache(home: &Path, used: f64) {
    let window = |w: &str| {
        format!(r#"{{"window":"{w}","used_pct":{used},"resets_at_ms":null,"disabled":false}}"#)
    };
    let json = format!(
        r#"{{"version":1,"harnesses":{{"agy":{{"last_attempt_ms":{now},"error":null,"snapshots":[
        {{"harness":"agy","group":"Gemini","windows":[{five},{weekly}],"fetched_at_ms":{now},
        "source":"agy","stale":false,"error":null}}]}}}}}}"#,
        now = now_ms(),
        five = window("five_hour"),
        weekly = window("weekly"),
    );
    let dir = home.join(".cache/toktop");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("quota.json"), json).unwrap();
}

/// One Claude Code assistant message an hour ago with 1M output tokens on sonnet-5-5 ($10).
fn write_recent_usage(home: &Path) {
    let when = chrono::DateTime::from_timestamp_millis(now_ms() - 3_600_000)
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let dir = home.join(".claude/projects/-tmp-demo");
    fs::create_dir_all(&dir).unwrap();
    let line = format!(
        r#"{{"type":"assistant","timestamp":"{when}","message":{{"id":"m1","model":"claude-sonnet-5-5","usage":{{"input_tokens":0,"output_tokens":1000000,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}}},"requestId":"r1","sessionId":"s1"}}"#
    );
    fs::write(dir.join("s1.jsonl"), line).unwrap();
}

#[test]
fn one_line_with_tightest_window_warn_mark_and_24h_cost() {
    let home = TempDir::new().unwrap();
    write_claude_quota(home.path());
    write_agy_cache(home.path(), 91.0);
    write_recent_usage(home.path());
    let out = run(home.path(), &[]);
    assert_eq!(stdout(&out), "claude 60% · agy 9% ! · $10.00\n");
    assert!(out.stderr.is_empty());
}

#[test]
fn exhausted_gets_a_double_mark() {
    let home = TempDir::new().unwrap();
    write_agy_cache(home.path(), 100.0);
    assert_eq!(stdout(&run(home.path(), &[])), "agy 0% !! · $0.00\n");
}

#[test]
fn no_cache_prints_quota_na_and_exits_zero() {
    let home = TempDir::new().unwrap();
    let out = run(home.path(), &[]);
    assert_eq!(stdout(&out), "quota: n/a · $0.00\n");
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn never_prints_escape_codes_with_or_without_no_color() {
    let home = TempDir::new().unwrap();
    write_claude_quota(home.path());
    write_agy_cache(home.path(), 95.0);
    for env in [&[][..], &[("NO_COLOR", "1")][..]] {
        let text = stdout(&run(home.path(), env));
        assert!(!text.contains('\u{1b}'), "{text:?}");
        assert_eq!(text.lines().count(), 1);
    }
}

#[test]
fn never_spawns_claude_or_agy_even_when_the_cache_is_stale() {
    let home = TempDir::new().unwrap();
    let bin = home.path().join("empty-bin");
    fs::create_dir_all(&bin).unwrap();
    for name in ["claude", "agy"] {
        let path = bin.join(name);
        let marker = home.path().join(format!("{name}-ran"));
        fs::write(
            &path,
            format!("#!/bin/sh\necho ran > {}\n", marker.display()),
        )
        .unwrap();
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }
    let out = run(home.path(), &[]);
    assert_eq!(stdout(&out), "quota: n/a · $0.00\n");
    assert!(!home.path().join("claude-ran").exists());
    assert!(!home.path().join("agy-ran").exists());
}

#[test]
fn finishes_well_within_the_budget_on_a_warm_cache() {
    let home = TempDir::new().unwrap();
    write_claude_quota(home.path());
    write_agy_cache(home.path(), 10.0);
    write_recent_usage(home.path());
    run(home.path(), &[]);
    let start = std::time::Instant::now();
    run(home.path(), &[]);
    assert!(start.elapsed().as_millis() < 200, "{:?}", start.elapsed());
}

#[test]
fn over_pace_window_appends_short_marker_on_one_line() {
    use toktop::quota::{QuotaSnapshot, QuotaWindow, WindowQuota};
    use toktop::sources::Harness;

    let now = 1_700_000_000_000_i64;
    let snaps = vec![
        QuotaSnapshot {
            harness: Harness::ClaudeCode,
            group: "all".to_owned(),
            windows: vec![WindowQuota {
                window: QuotaWindow::FiveHour,
                used_pct: Some(50.0),
                resets_at_ms: Some(now + 13_500_000),
                disabled: false,
                entitlement: None,
                remaining: None,
                overage_permitted: None,
            }],
            fetched_at_ms: Some(now),
            source: "claude-usage".to_owned(),
            stale: false,
            error: None,
            plan: None,
        },
        QuotaSnapshot {
            harness: Harness::Opencode,
            group: "z.ai".to_owned(),
            windows: vec![WindowQuota {
                window: QuotaWindow::FiveHour,
                used_pct: Some(20.0),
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
    let line = toktop::status::line_at(&snaps, 1.25, now);
    assert_eq!(line, "claude 50% ↑ · opencode 80% · $1.25");
    assert_eq!(line.lines().count(), 1);
    assert!(!line.contains('\u{1b}'));
}

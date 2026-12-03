use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tempfile::TempDir;
use toktop::quota::agy::{parse_quota_json, AgyQuota};
use toktop::quota::{
    write_table, CommandOutput, CommandRunner, QuotaConfig, QuotaEngine, QuotaReport, QuotaWindow,
    RunError,
};
use toktop::sources::{Harness, Roots};
use toktop::usage::{now_ms, parse_timestamp_ms};

fn at(ts: &str) -> i64 {
    parse_timestamp_ms(ts).unwrap()
}

fn fixture(name: &str) -> String {
    fs::read_to_string(format!("tests/fixtures/quota/{name}")).unwrap()
}

type Behavior = Box<dyn Fn() -> Result<CommandOutput, RunError> + Send + Sync>;

/// Stands in for `agy`: counts calls, records the Duration it was given and runs `behavior`.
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
        assert_eq!(program, "agy");
        assert_eq!(args, ["-p", "/quota", "--output-format", "json"]);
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

fn engine(home: &TempDir, offline: bool, runner: Arc<FakeRunner>) -> QuotaEngine {
    QuotaEngine::new(
        Roots {
            home: home.path().to_path_buf(),
        },
        QuotaConfig {
            interval: Duration::from_secs(300),
            offline,
        },
        vec![Box::new(AgyQuota::default())],
        runner,
    )
}

#[test]
fn maps_each_group_to_a_snapshot_with_both_windows() {
    let snaps = parse_quota_json(&fixture("agy-quota.json"), 42).unwrap();
    assert_eq!(snaps.len(), 3);
    let gemini = &snaps[0];
    assert_eq!(gemini.harness, Harness::Agy);
    assert_eq!(gemini.group, "Gemini Models");
    assert_eq!(gemini.fetched_at_ms, Some(42));
    let [five, week] = &gemini.windows[..] else {
        panic!("two windows")
    };
    assert_eq!(five.window, QuotaWindow::FiveHour);
    assert_eq!(five.left_pct(), Some(80.0));
    assert_eq!(five.resets_at_ms, Some(at("2026-12-03T06:00:00Z")));
    assert_eq!(week.window, QuotaWindow::Weekly);
    assert_eq!(week.used_pct, Some(75.0));
    assert_eq!(week.resets_at_ms, Some(at("2026-12-08T07:00:00Z")));
    assert_eq!(snaps[1].group, "Claude and GPT models");
    assert_eq!(snaps[1].windows[1].left_pct(), Some(0.0));
}

#[test]
fn disabled_and_resetless_buckets_are_never_100_percent_left() {
    let snaps = parse_quota_json(&fixture("agy-quota.json"), 0).unwrap();
    let disabled = &snaps[1].windows[0];
    assert!(disabled.disabled);
    assert_eq!(disabled.left_pct(), None);
    let idle = &snaps[2];
    assert_eq!(
        idle.windows[1].left_pct(),
        None,
        "weekly 100% with no reset"
    );
    assert_eq!(idle.windows[1].resets_at_ms, None);
    assert_eq!(idle.windows[0].left_pct(), Some(40.0));

    let mut out = Vec::new();
    write_table(&mut out, &snaps, now_ms()).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("disabled"));
    assert!(text.contains("no reset time"));
    assert!(!text.contains("100% left"));
}

#[test]
fn json_without_command_data_or_malformed_is_an_error() {
    assert!(parse_quota_json(&fixture("agy-no-data.json"), 0).is_err());
    assert!(parse_quota_json(&fixture("agy-malformed.json"), 0).is_err());
    assert!(parse_quota_json("", 0).is_err());
}

#[test]
fn fetch_runs_with_the_ten_second_timeout_and_publishes_groups() {
    let home = TempDir::new().unwrap();
    let runner = FakeRunner::printing("agy-quota.json");
    let snaps = engine(&home, false, runner.clone()).refresh(now_ms());
    assert_eq!(runner.calls(), 1);
    assert_eq!(
        *runner.timeout.lock().unwrap(),
        Some(Duration::from_secs(10))
    );
    assert_eq!(snaps.len(), 3);
    assert!(snaps.iter().all(|s| !s.stale && s.error.is_none()));
}

#[test]
fn json_report_has_each_group_with_both_windows() {
    let home = TempDir::new().unwrap();
    let snaps = engine(&home, false, FakeRunner::printing("agy-quota.json")).refresh(now_ms());
    let report = serde_json::to_value(QuotaReport::new(&snaps, false)).unwrap();
    let rows = report["quotas"].as_array().unwrap();
    assert_eq!(rows.len(), 6);
    assert!(rows.iter().all(|r| r["harness"] == "agy"));
    assert_eq!(rows[0]["group"], "Gemini Models");
    assert_eq!(rows[0]["window"], "five_hour");
    assert_eq!(rows[1]["window"], "weekly");
}

#[test]
fn failures_keep_the_last_good_snapshot_stale_with_the_error() {
    let failures: Vec<(Behavior, &str)> = vec![
        (Box::new(|| Err(RunError::NotFound)), "not found"),
        (
            Box::new(|| Err(RunError::Timeout(Duration::from_secs(10)))),
            "timed out",
        ),
        (Box::new(|| Ok(output(1, String::new()))), "status 1"),
        (
            Box::new(|| Ok(output(1, "please log in".to_owned()))),
            "login",
        ),
        (
            Box::new(|| Ok(output(0, fixture("agy-no-data.json")))),
            "no command.data",
        ),
        (
            Box::new(|| Ok(output(0, "not json".to_owned()))),
            "not valid JSON",
        ),
    ];
    for (behavior, expect) in failures {
        let home = TempDir::new().unwrap();
        let now = now_ms();
        // Good fetch first (same cache file), then a failing one an interval later.
        engine(&home, false, FakeRunner::printing("agy-quota.json")).refresh(now);
        let snaps = engine(&home, false, FakeRunner::new(behavior)).refresh(now + 301_000);
        assert_eq!(snaps.len(), 3, "{expect}");
        assert!(snaps.iter().all(|s| s.stale), "{expect}");
        let err = snaps[0].error.as_deref().unwrap();
        assert!(err.contains(expect), "{err} should contain {expect}");
        assert_eq!(snaps[0].windows[0].left_pct(), Some(80.0), "{expect}");
        assert_eq!(snaps[0].fetched_at_ms.map(|t| t >= now), Some(true));
    }
}

#[test]
fn failure_without_a_prior_snapshot_is_unknown_never_a_percentage() {
    let home = TempDir::new().unwrap();
    let runner = FakeRunner::new(Box::new(|| Err(RunError::NotFound)));
    let snaps = engine(&home, false, runner).refresh(now_ms());
    assert_eq!(snaps.len(), 1);
    assert!(snaps[0].windows.iter().all(|w| w.used_pct.is_none()));
    assert!(snaps[0].error.is_some());
}

#[test]
fn offline_never_spawns_and_is_unknown_without_a_cache() {
    let home = TempDir::new().unwrap();
    let runner = FakeRunner::new(Box::new(|| panic!("must not spawn")));
    let snaps = engine(&home, true, runner.clone()).refresh(now_ms());
    assert_eq!(runner.calls(), 0);
    assert!(snaps[0].windows.iter().all(|w| w.used_pct.is_none()));
    assert!(snaps[0].error.as_deref().unwrap().contains("--offline"));
}

#[test]
fn a_second_instance_reuses_the_cached_snapshot_without_spawning() {
    let home = TempDir::new().unwrap();
    let now = now_ms();
    engine(&home, false, FakeRunner::printing("agy-quota.json")).refresh(now);
    let second = FakeRunner::new(Box::new(|| panic!("must not spawn")));
    let snaps = engine(&home, false, second.clone()).refresh(now + 60_000);
    assert_eq!(second.calls(), 0);
    assert_eq!(snaps.len(), 3);
    assert!(!snaps[0].stale);
}

#[test]
fn a_long_lived_engine_prefers_newer_cached_data_from_another_instance() {
    let home = TempDir::new().unwrap();
    let now = now_ms();
    let a = engine(&home, false, FakeRunner::printing("agy-quota.json"));
    a.refresh(now);
    // Another instance fetched later and cached a different reading.
    let other = fixture("agy-quota.json").replace("0.8,", "0.3,");
    let b = engine(
        &home,
        false,
        FakeRunner::new(Box::new(move || Ok(output(0, other.clone())))),
    );
    std::thread::sleep(Duration::from_millis(5));
    b.refresh(now + 400_000);
    let snaps = a.refresh(now + 410_000);
    assert_eq!(snaps[0].windows[0].left_pct(), Some(30.0));
}

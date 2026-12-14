#[path = "common/isolated_path.rs"]
mod isolated_path;

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use tempfile::TempDir;
use toktop::quota::claude::{parse_claude_json, ClaudeQuota};
use toktop::quota::{
    CommandOutput, CommandRunner, QuotaConfig, QuotaEngine, QuotaProvider, QuotaWindow, Refresher,
    RunError, SystemRunner,
};
use toktop::sources::Roots;
use toktop::usage::parse_timestamp_ms;

const FETCHED: &str = "2026-12-01T12:00:00Z";

fn at(ts: &str) -> i64 {
    parse_timestamp_ms(ts).unwrap()
}

fn fixture(name: &str) -> String {
    fs::read_to_string(format!("tests/fixtures/quota/{name}")).unwrap()
}

fn roots_with(home: &TempDir, fixture_name: Option<&str>) -> Roots {
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    if let Some(name) = fixture_name {
        fs::write(roots.claude_json(), fixture(name)).unwrap();
    }
    roots
}

type Behavior = Box<dyn Fn() -> Result<CommandOutput, RunError> + Send + Sync>;

/// Stands in for `claude`: counts calls and runs `behavior` (which may rewrite `~/.claude.json`).
struct FakeRunner {
    calls: AtomicUsize,
    behavior: Behavior,
}

impl FakeRunner {
    fn new(behavior: Behavior) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            behavior,
        })
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl CommandRunner for FakeRunner {
    fn run(&self, program: &str, args: &[&str], _: Duration) -> Result<CommandOutput, RunError> {
        assert_eq!(program, "claude");
        assert_eq!(args, ["-p", "/usage"]);
        self.calls.fetch_add(1, Ordering::SeqCst);
        (self.behavior)()
    }
}

fn ok_output() -> CommandOutput {
    CommandOutput {
        status: Some(0),
        stdout: String::new(),
        stderr: String::new(),
    }
}

/// A `claude` that refreshes the quota file the way the real one does.
fn refreshing(roots: &Roots, fetched_ms: i64) -> Arc<FakeRunner> {
    let path = roots.claude_json();
    FakeRunner::new(Box::new(move || {
        let text = fs::read_to_string("tests/fixtures/quota/claude-full.json").unwrap();
        let text = text.replace("1796126400000", &fetched_ms.to_string());
        fs::write(&path, text).unwrap();
        Ok(ok_output())
    }))
}

fn engine(roots: &Roots, offline: bool, runner: Arc<FakeRunner>) -> QuotaEngine {
    QuotaEngine::new(
        roots.clone(),
        QuotaConfig {
            interval: Duration::from_secs(300),
            offline,
        },
        vec![Box::new(ClaudeQuota::default())],
        runner,
    )
}

#[test]
fn parses_five_hour_and_weekly() {
    let snap = parse_claude_json(&fixture("claude-full.json"))
        .unwrap()
        .unwrap();
    assert_eq!(snap.fetched_at_ms, Some(at(FETCHED)));
    let [five, week] = &snap.windows[..] else {
        panic!("two windows")
    };
    assert_eq!(five.window, QuotaWindow::FiveHour);
    assert_eq!(five.used_pct, Some(29.0));
    assert_eq!(five.left_pct(), Some(71.0));
    assert_eq!(five.resets_at_ms, Some(at("2026-12-01T15:00:00Z") + 123));
    assert_eq!(week.used_pct, Some(43.0));
    assert_eq!(week.resets_at_ms, Some(at("2026-12-05T01:00:00Z")));
}

#[test]
fn null_and_missing_fields_are_unknown_not_zero() {
    let snap = parse_claude_json(&fixture("claude-sparse.json"))
        .unwrap()
        .unwrap();
    // five_hour is null: the limits[] "session" entry fills it in.
    assert_eq!(snap.windows[0].used_pct, Some(61.0));
    // seven_day has a null utilization and there is no weekly_all limit.
    assert_eq!(snap.windows[1].used_pct, None);
    assert_eq!(snap.windows[1].left_pct(), None);
    assert_eq!(snap.windows[1].resets_at_ms, None);

    let snap = parse_claude_json(&fixture("claude-no-five-hour.json"))
        .unwrap()
        .unwrap();
    assert_eq!(snap.windows[0].used_pct, None);
    assert_eq!(snap.windows[1].used_pct, Some(10.0));
}

#[test]
fn file_without_quota_block_or_with_garbage_does_not_panic() {
    assert!(parse_claude_json("{}").unwrap().is_none());
    assert!(parse_claude_json(r#"{"cachedUsageUtilization":null}"#)
        .unwrap()
        .is_none());
    assert!(parse_claude_json(&fixture("claude-malformed.json")).is_err());
    assert!(parse_claude_json("").is_err());
}

#[test]
fn offline_reads_the_file_and_never_spawns() {
    let home = TempDir::new().unwrap();
    let roots = roots_with(&home, Some("claude-full.json"));
    let runner = FakeRunner::new(Box::new(|| panic!("must not spawn")));
    let snaps = engine(&roots, true, runner.clone()).refresh(at("2026-12-01T12:02:00Z"));
    assert_eq!(runner.calls(), 0);
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].windows[0].used_pct, Some(29.0));
    assert!(!snaps[0].stale);
}

#[test]
fn offline_without_data_is_unknown_with_a_reason() {
    let home = TempDir::new().unwrap();
    let roots = roots_with(&home, None);
    let snaps = engine(&roots, true, FakeRunner::new(Box::new(|| panic!()))).refresh(at(FETCHED));
    assert_eq!(snaps[0].windows[0].used_pct, None);
    assert_eq!(snaps[0].fetched_at_ms, None);
    assert!(snaps[0].error.as_deref().unwrap().contains("--offline"));
}

#[test]
fn snapshot_older_than_three_intervals_is_stale() {
    let home = TempDir::new().unwrap();
    let roots = roots_with(&home, Some("claude-full.json"));
    let eng = engine(&roots, true, FakeRunner::new(Box::new(|| panic!())));
    assert!(!eng.snapshots(at("2026-12-01T12:15:00Z"))[0].stale);
    let late = eng.snapshots(at("2026-12-01T12:15:01Z"));
    assert!(late[0].stale);
    assert!(late[0].error.is_none());
    assert_eq!(late[0].fetched_at_ms, Some(at(FETCHED)));
}

#[test]
fn fetches_in_the_background_cadence_and_refreshes_the_snapshot() {
    let home = TempDir::new().unwrap();
    let roots = roots_with(&home, Some("claude-full.json"));
    let now = at("2026-12-01T12:30:00Z");
    let runner = refreshing(&roots, now);
    let eng = engine(&roots, false, runner.clone());

    let snaps = eng.refresh(now);
    assert_eq!(runner.calls(), 1);
    assert_eq!(snaps[0].fetched_at_ms, Some(now));
    assert!(!snaps[0].stale && snaps[0].error.is_none());

    // Within the interval nothing is spawned; at 5 minutes it is.
    eng.refresh(now + 299_000);
    assert_eq!(runner.calls(), 1);
    eng.refresh(now + 301_000);
    assert_eq!(runner.calls(), 2);
}

#[test]
fn a_second_instance_reuses_the_cached_snapshot() {
    let home = TempDir::new().unwrap();
    let roots = roots_with(&home, Some("claude-full.json"));
    let now = at("2026-12-01T12:30:00Z");
    let first = refreshing(&roots, now);
    engine(&roots, false, first.clone()).refresh(now);
    assert_eq!(first.calls(), 1);

    let second = FakeRunner::new(Box::new(|| panic!("second instance must not spawn")));
    let snaps = engine(&roots, false, second.clone()).refresh(now + 60_000);
    assert_eq!(second.calls(), 0);
    assert_eq!(snaps[0].fetched_at_ms, Some(now));
}

#[test]
fn a_failed_attempt_is_not_retried_within_the_interval() {
    let home = TempDir::new().unwrap();
    let roots = roots_with(&home, None);
    let runner = FakeRunner::new(Box::new(|| Err(RunError::NotFound)));
    let now = at("2026-12-01T12:30:00Z");
    let eng = engine(&roots, false, runner.clone());
    let snaps = eng.refresh(now);
    assert_eq!(snaps[0].error.as_deref(), Some("claude CLI not found"));
    assert_eq!(snaps[0].windows[0].used_pct, None);
    // A new process reads the same cache file and does not wait on a missing binary again.
    engine(&roots, false, runner.clone()).refresh(now + 60_000);
    assert_eq!(runner.calls(), 1);
}

fn failure_cases() -> Vec<(&'static str, Behavior, &'static str)> {
    let exit = |code, stdout: &str| {
        let stdout = stdout.to_owned();
        Box::new(move || {
            Ok(CommandOutput {
                status: code,
                stdout: stdout.clone(),
                stderr: String::new(),
            })
        }) as Behavior
    };
    vec![
        (
            "missing",
            Box::new(|| Err(RunError::NotFound)),
            "claude CLI not found",
        ),
        (
            "timeout",
            Box::new(|| Err(RunError::Timeout(Duration::from_secs(10)))),
            "timed out after 10s",
        ),
        ("exit", exit(Some(3), ""), "status 3"),
        ("signal", exit(None, ""), "signal"),
        ("login", exit(Some(1), "Please run /login"), "login"),
        ("no-refresh", exit(Some(0), ""), "did not refresh"),
    ]
}

#[test]
fn failures_keep_the_last_good_snapshot_stale_with_the_error() {
    for (name, behavior, expect) in failure_cases() {
        let home = TempDir::new().unwrap();
        let roots = roots_with(&home, Some("claude-full.json"));
        let eng = engine(&roots, false, FakeRunner::new(behavior));
        let snaps = eng.refresh(at("2026-12-01T12:30:00Z"));
        let snap = &snaps[0];
        assert!(snap.stale, "{name}: stale");
        assert!(
            snap.error.as_deref().unwrap().contains(expect),
            "{name}: {:?}",
            snap.error
        );
        assert_eq!(snap.fetched_at_ms, Some(at(FETCHED)), "{name}: as-of kept");
        assert_eq!(snap.windows[0].used_pct, Some(29.0), "{name}: not 0 or 100");
        assert_eq!(snap.windows[1].used_pct, Some(43.0), "{name}");
    }
}

#[test]
fn last_good_snapshot_survives_an_unreadable_claude_json() {
    let home = TempDir::new().unwrap();
    let roots = roots_with(&home, Some("claude-full.json"));
    let now = at("2026-12-01T12:30:00Z");
    let eng = engine(&roots, false, refreshing(&roots, now));
    eng.refresh(now);
    fs::write(roots.claude_json(), fixture("claude-malformed.json")).unwrap();
    let snaps = eng.snapshots(now + 1_000);
    assert_eq!(snaps[0].windows[0].used_pct, Some(29.0));
    assert!(snaps[0].stale);
    assert!(snaps[0].error.is_some());
}

#[test]
fn refresher_never_blocks_the_caller_on_a_slow_fetch() {
    let home = TempDir::new().unwrap();
    let roots = roots_with(&home, Some("claude-full.json"));
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let started_tx = Mutex::new(started_tx);
    let release_rx = Mutex::new(release_rx);
    let runner = FakeRunner::new(Box::new(move || {
        started_tx.lock().unwrap().send(()).unwrap();
        let _ = release_rx
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(10));
        Err(RunError::NotFound)
    }));
    let begun = Instant::now();
    let refresher = Refresher::spawn(engine(&roots, false, runner));
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    // The fetch is in flight and blocked; the cached snapshot is still readable at once.
    let snaps = refresher.latest();
    assert_eq!(snaps[0].windows[0].used_pct, Some(29.0));
    assert!(begun.elapsed() < Duration::from_secs(5));
    release_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while refresher.latest()[0].error.is_none() {
        assert!(Instant::now() < deadline, "error never published");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn script(dir: &Path, name: &str, body: &str) -> String {
    isolated_path::no_vendor_clis();
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path.to_string_lossy().into_owned()
}

#[test]
fn system_runner_kills_a_command_that_outlives_the_timeout() {
    let dir = TempDir::new().unwrap();
    let slow = script(dir.path(), "slow", "/bin/sleep 30");
    let begun = Instant::now();
    let err = SystemRunner
        .run(&slow, &[], Duration::from_millis(300))
        .unwrap_err();
    assert_eq!(err, RunError::Timeout(Duration::from_millis(300)));
    assert!(begun.elapsed() < Duration::from_secs(5));
}

#[test]
fn system_runner_closes_stdin_and_captures_output() {
    let dir = TempDir::new().unwrap();
    // `read` would hang on an open terminal; with a null stdin it returns at once.
    let prog = script(
        dir.path(),
        "ask",
        "read answer; echo out; echo err >&2; exit 4",
    );
    let out = SystemRunner
        .run(&prog, &[], Duration::from_secs(5))
        .unwrap();
    assert_eq!(out.status, Some(4));
    assert_eq!(out.stdout.trim(), "out");
    assert_eq!(out.stderr.trim(), "err");
    assert_eq!(
        SystemRunner
            .run("/nonexistent/claude-fake", &[], Duration::from_secs(1))
            .unwrap_err(),
        RunError::NotFound
    );
}

#[test]
fn claude_provider_maps_runner_results_to_outcomes() {
    use toktop::quota::FetchOutcome;
    let dir = TempDir::new().unwrap();
    let prog = script(
        dir.path(),
        "claude",
        r#"[ "$1" = "-p" ] && [ "$2" = "/usage" ]"#,
    );
    let provider = ClaudeQuota { program: prog };
    assert_eq!(provider.fetch(&SystemRunner), FetchOutcome::Done);
    let bad = ClaudeQuota {
        program: script(dir.path(), "bad", "exit 1"),
    };
    assert!(matches!(bad.fetch(&SystemRunner), FetchOutcome::Failed(m) if m.contains("status 1")));
}

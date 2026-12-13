use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ratatui::backend::TestBackend;
use ratatui::Terminal;
use serde_json::Value;
use tempfile::TempDir;
use toktop::fleet::FleetPaths;
use toktop::quota::copilot::{load_github_user, parse_user_json, CopilotQuota};
use toktop::quota::{
    write_table, CommandOutput, CommandRunner, QuotaConfig, QuotaEngine, QuotaReport, QuotaWindow,
    RunError,
};
use toktop::sources::{Harness, Roots};
use toktop::status;
use toktop::tui::{headroom, home};
use toktop::usage::{now_ms, parse_timestamp_ms, Window};

type EnvFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

fn fixture(name: &str) -> String {
    fs::read_to_string(format!("tests/fixtures/quota/{name}")).unwrap()
}

fn at(ts: &str) -> i64 {
    parse_timestamp_ms(ts).unwrap()
}

fn env_map(pairs: &[(&str, &str)]) -> EnvFn {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    Arc::new(move |key| map.get(key).cloned())
}

struct NoSpawn;

impl CommandRunner for NoSpawn {
    fn run(&self, _: &str, _: &[&str], _: Duration) -> Result<CommandOutput, RunError> {
        panic!("Copilot quota must not spawn when offline or cached");
    }
}

#[derive(Debug, Clone)]
struct RecordedCall {
    program: String,
    args: Vec<String>,
    stdin: Option<String>,
}

type Handler =
    Box<dyn Fn(&str, &[&str], Option<&[u8]>) -> Result<CommandOutput, RunError> + Send + Sync>;

struct FakeRunner {
    calls: Mutex<Vec<RecordedCall>>,
    count: AtomicUsize,
    handler: Handler,
}

impl FakeRunner {
    fn new(handler: Handler) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            count: AtomicUsize::new(0),
            handler,
        })
    }

    fn calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().unwrap().clone()
    }

    fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
}

impl CommandRunner for FakeRunner {
    fn run(
        &self,
        program: &str,
        args: &[&str],
        _timeout: Duration,
    ) -> Result<CommandOutput, RunError> {
        self.count.fetch_add(1, Ordering::SeqCst);
        self.calls.lock().unwrap().push(RecordedCall {
            program: program.to_owned(),
            args: args.iter().map(|s| (*s).to_owned()).collect(),
            stdin: None,
        });
        (self.handler)(program, args, None)
    }

    fn run_with_stdin(
        &self,
        program: &str,
        args: &[&str],
        stdin: &[u8],
        _timeout: Duration,
    ) -> Result<CommandOutput, RunError> {
        self.count.fetch_add(1, Ordering::SeqCst);
        self.calls.lock().unwrap().push(RecordedCall {
            program: program.to_owned(),
            args: args.iter().map(|s| (*s).to_owned()).collect(),
            stdin: Some(String::from_utf8_lossy(stdin).into_owned()),
        });
        (self.handler)(program, args, Some(stdin))
    }
}

fn ok_out(stdout: String) -> CommandOutput {
    CommandOutput {
        status: Some(0),
        stdout,
        stderr: String::new(),
    }
}

fn err_out(status: i32, stderr: &str) -> CommandOutput {
    CommandOutput {
        status: Some(status),
        stdout: String::new(),
        stderr: stderr.to_owned(),
    }
}

fn engine(
    home: &TempDir,
    offline: bool,
    provider: CopilotQuota,
    runner: Arc<dyn CommandRunner>,
) -> QuotaEngine {
    QuotaEngine::new(
        Roots {
            home: home.path().to_path_buf(),
        },
        QuotaConfig {
            interval: Duration::from_secs(300),
            offline,
        },
        vec![Box::new(provider)],
        runner,
    )
}

#[test]
fn parses_business_fixture_skips_unlimited_and_converts_reset_date() {
    let fetched = at("2026-12-12T12:00:00Z");
    let snaps = parse_user_json(&fixture("copilot-user.json"), fetched).unwrap();
    assert_eq!(snaps.len(), 1);
    let snap = &snaps[0];
    assert_eq!(snap.harness, Harness::Copilot);
    assert_eq!(snap.group, "premium requests");
    assert_eq!(snap.source, "copilot-user");
    assert_eq!(snap.plan.as_deref(), Some("business"));
    assert_eq!(snap.fetched_at_ms, Some(fetched));
    assert_eq!(snap.windows.len(), 1);

    let w = &snap.windows[0];
    assert_eq!(w.window, QuotaWindow::Monthly);
    assert_eq!(w.used_pct, Some(14.7));
    assert_eq!(w.left_pct(), Some(85.3));
    assert_eq!(w.resets_at_ms, Some(at("2027-01-01T00:00:00Z")));
    assert_eq!(w.entitlement, Some(3000));
    assert_eq!(w.remaining, Some(2561));
    assert_eq!(w.overage_permitted, Some(true));
    assert!(!w.disabled);
}

#[test]
fn all_unlimited_fixture_skips_rows_in_json_and_renders_unlimited_in_text() {
    let fetched = at("2026-12-12T12:00:00Z");
    let snaps = parse_user_json(&fixture("copilot-all-unlimited.json"), fetched).unwrap();
    assert_eq!(snaps.len(), 1);
    assert!(snaps[0].windows.is_empty());

    let report = QuotaReport::new(&snaps, false);
    assert!(report.quotas.is_empty());

    let mut buf = Vec::new();
    write_table(&mut buf, &snaps, fetched + 60_000).unwrap();
    let text = String::from_utf8(buf).unwrap();
    assert!(
        text.contains("GitHub Copilot (enterprise)  premium requests"),
        "{text}"
    );
    assert!(text.contains("unlimited"), "{text}");
}

#[test]
fn no_access_and_malformed_json_produce_clear_errors() {
    let no_access = parse_user_json(&fixture("copilot-no-access.json"), 0).unwrap_err();
    assert!(
        no_access.contains("no GitHub Copilot subscription"),
        "{no_access}"
    );

    let bad = parse_user_json(&fixture("copilot-malformed.json"), 0).unwrap_err();
    assert!(bad.contains("not valid JSON"), "{bad}");
}

#[test]
fn token_precedence_uses_copilot_env_first_and_never_puts_token_in_argv_or_cache() {
    let home = TempDir::new().unwrap();
    let sentinel = "SYNTHETIC_COPILOT_TOKEN_SENTINEL";
    let body = format!("{}\n200", fixture("copilot-user.json"));
    let runner = FakeRunner::new(Box::new(move |prog, _args, _stdin| {
        assert_eq!(prog, "curl", "gh must not run when env token is present");
        Ok(ok_out(body.clone()))
    }));
    let provider = CopilotQuota::with_env(
        None,
        env_map(&[
            ("COPILOT_GITHUB_TOKEN", sentinel),
            ("GH_TOKEN", "other-token"),
            ("GITHUB_TOKEN", "third-token"),
        ]),
    );
    let eng = engine(&home, false, provider, runner.clone());
    let snaps = eng.refresh(now_ms());
    assert_eq!(snaps.len(), 1);
    assert!(snaps[0].error.is_none());

    let calls = runner.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].program, "curl");
    assert!(
        calls[0].args.iter().all(|a| !a.contains(sentinel)),
        "token leaked into curl args: {:?}",
        calls[0].args
    );
    assert!(calls[0]
        .stdin
        .as_deref()
        .unwrap()
        .contains(&format!("Authorization: Bearer {sentinel}")));

    let report_json = serde_json::to_string(&QuotaReport::new(&snaps, false)).unwrap();
    assert!(!report_json.contains(sentinel));
    assert!(!report_json.contains("SECRET-SENTINEL"));

    let cache_text = fs::read_to_string(home.path().join(".cache/toktop/quota.json")).unwrap();
    assert!(!cache_text.contains(sentinel));
    assert!(!cache_text.contains("SECRET-SENTINEL"));
}

#[test]
fn config_github_user_passes_minus_u_to_gh_auth_token() {
    let home = TempDir::new().unwrap();
    let cfg_dir = home.path().join(".config/toktop");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("config.toml"),
        "[copilot]\ngithub_user = \"work-user\"\n",
    )
    .unwrap();

    let user = load_github_user(&cfg_dir.join("config.toml")).unwrap();
    assert_eq!(user.as_deref(), Some("work-user"));

    let body = format!("{}\n200", fixture("copilot-user.json"));
    let runner = FakeRunner::new(Box::new(move |prog, args, _stdin| match prog {
        "gh" => {
            assert_eq!(args, ["auth", "token", "-u", "work-user"]);
            Ok(ok_out("synthetic-gh-token\n".to_owned()))
        }
        "curl" => Ok(ok_out(body.clone())),
        other => panic!("unexpected program {other}"),
    }));
    let provider = CopilotQuota::with_env(user, env_map(&[]));
    let eng = engine(&home, false, provider, runner.clone());
    let snaps = eng.refresh(now_ms());
    assert!(snaps[0].error.is_none());
    assert_eq!(runner.count(), 2);
}

#[test]
fn missing_token_produces_not_signed_in_error_row_with_unknown_pct() {
    let home = TempDir::new().unwrap();
    let runner = FakeRunner::new(Box::new(|prog, _args, _stdin| {
        assert_eq!(prog, "gh");
        Ok(err_out(1, "not logged into any GitHub hosts"))
    }));
    let provider = CopilotQuota::with_env(None, env_map(&[]));
    let eng = engine(&home, false, provider, runner);
    let snaps = eng.refresh(now_ms());
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].harness, Harness::Copilot);
    assert_eq!(snaps[0].group, "premium requests");
    assert_eq!(snaps[0].windows[0].window, QuotaWindow::Monthly);
    assert_eq!(snaps[0].windows[0].used_pct, None);
    assert_eq!(snaps[0].windows[0].left_pct(), None);
    let err = snaps[0].error.as_deref().unwrap();
    assert!(err.contains("not signed in"), "{err}");
}

#[test]
fn http_errors_keep_last_good_snapshot_mark_stale_and_hide_token() {
    let home = TempDir::new().unwrap();
    let sentinel = "SYNTHETIC_SECRET_401";
    let body = format!("{}\n200", fixture("copilot-user.json"));
    let good_runner = FakeRunner::new(Box::new(move |_prog, _args, _stdin| {
        Ok(ok_out(body.clone()))
    }));
    let provider = CopilotQuota::with_env(None, env_map(&[("GH_TOKEN", sentinel)]));
    let eng = engine(&home, false, provider, good_runner);
    let t0 = now_ms();
    let initial = eng.refresh(t0);
    assert!(!initial[0].stale);
    assert_eq!(initial[0].windows[0].used_pct, Some(14.7));

    let fail_runner = FakeRunner::new(Box::new(|_prog, _args, _stdin| {
        Ok(ok_out("{\"message\":\"Bad credentials\"}\n401".to_owned()))
    }));
    let provider2 = CopilotQuota::with_env(None, env_map(&[("GH_TOKEN", sentinel)]));
    let eng2 = engine(&home, false, provider2, fail_runner);
    let after = eng2.refresh(t0 + 301_000);
    assert!(after[0].stale);
    assert_eq!(after[0].windows[0].used_pct, Some(14.7));
    let err = after[0].error.as_deref().unwrap();
    assert!(
        err.contains("not signed in") && err.contains("401"),
        "{err}"
    );
    assert!(!err.contains(sentinel));
}

#[test]
fn offline_mode_never_spawns_and_reads_cache_only() {
    let home = TempDir::new().unwrap();
    let provider = CopilotQuota::with_env(None, env_map(&[("GH_TOKEN", "synthetic-tok")]));
    let eng_offline = engine(&home, true, provider, Arc::new(NoSpawn));
    let empty = eng_offline.refresh(now_ms());
    assert_eq!(empty[0].windows[0].used_pct, None);
    assert!(empty[0]
        .error
        .as_deref()
        .unwrap()
        .contains("run without --offline"));

    let body = format!("{}\n200", fixture("copilot-user.json"));
    let runner = FakeRunner::new(Box::new(move |_, _, _| Ok(ok_out(body.clone()))));
    let t0 = now_ms();
    engine(
        &home,
        false,
        CopilotQuota::with_env(None, env_map(&[("GH_TOKEN", "synthetic-tok")])),
        runner,
    )
    .refresh(t0);

    let cached = engine(
        &home,
        true,
        CopilotQuota::with_env(None, env_map(&[("GH_TOKEN", "synthetic-tok")])),
        Arc::new(NoSpawn),
    )
    .refresh(t0 + 1_000);
    assert!(!cached[0].stale);
    assert!(cached[0].error.is_none());
    assert_eq!(cached[0].windows[0].used_pct, Some(14.7));
}

#[test]
fn report_status_home_and_headroom_render_copilot_quota() {
    let fetched = at("2026-12-12T12:00:00Z");
    let now = at("2026-12-12T12:05:00Z");
    let snaps = parse_user_json(&fixture("copilot-user.json"), fetched).unwrap();

    let report = serde_json::to_value(QuotaReport::at(&snaps, false, now)).unwrap();
    assert_eq!(report["schema_version"], 1);
    let row = &report["quotas"][0];
    assert_eq!(row["harness"], "copilot");
    assert_eq!(row["group"], "premium requests");
    assert_eq!(row["window"], "monthly");
    assert_eq!(row["window_seconds"], 2_678_400);
    assert_eq!(row["used_pct"], 14.7);
    assert_eq!(row["left_pct"], 85.3);
    assert_eq!(row["resets_at"], "2027-01-01T00:00:00Z");
    assert_eq!(row["fetched_at"], "2026-12-12T12:00:00Z");
    assert_eq!(row["source"], "copilot-user");
    assert_eq!(row["plan"], "business");
    assert_eq!(row["entitlement"], 3000);
    assert_eq!(row["remaining"], 2561);
    assert_eq!(row["overage_permitted"], true);

    std::env::set_var("TZ", "UTC");
    let mut table = Vec::new();
    write_table(&mut table, &snaps, now).unwrap();
    let table = String::from_utf8(table).unwrap();
    assert!(
        table.contains("GitHub Copilot (business)  premium requests"),
        "{table}"
    );
    assert!(
        table.contains("monthly")
            && table.contains("15% used")
            && table.contains("85% left (2561/3000)")
            && table.contains("resets Fri 01 Jan 00:00"),
        "{table}"
    );

    assert_eq!(status::quota_part(&snaps), "copilot 85%");

    let (gauges, notes) = home::gauges(&snaps, now, 0);
    assert!(notes.is_empty());
    assert_eq!(gauges.len(), 1);
    assert_eq!(gauges[0].harness, Harness::Copilot);
    assert_eq!(gauges[0].label, "copilot month");
    assert_eq!(gauges[0].percent_left, Some(85.3));
    assert!(gauges[0].resets_in.as_deref().unwrap().starts_with("19d"));

    let dir = TempDir::new().unwrap();
    let models_path = dir.path().join("fleet-models.json");
    fs::write(
        &models_path,
        r#"{"allowed":{"copilot":["auto"]},"harnesses":{"copilot":{"limits":{}}}}"#,
    )
    .unwrap();
    let roots = Roots {
        home: dir.path().to_path_buf(),
    };
    let paths = FleetPaths::resolve(&roots, Some(OsString::from(&models_path)), None);
    let hr = toktop::fleet::Headroom::load(&paths, now);

    let mut exhausted = snaps.clone();
    exhausted[0].windows[0].used_pct = Some(100.0);
    let mut term = Terminal::new(TestBackend::new(80, 12)).unwrap();
    term.draw(|f| headroom::render(f, f.area(), &hr, Window::H24, None, &exhausted, now))
        .unwrap();
    let screen: String = term
        .backend()
        .buffer()
        .content()
        .chunks(80)
        .map(|l| l.iter().map(|c| c.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(screen.contains("copilot"), "{screen}");
    assert!(screen.contains("monthly"), "{screen}");
    assert!(
        screen.contains("mismatch: quota 0% left, route ok"),
        "{screen}"
    );
}

#[test]
fn cli_fetches_via_fake_gh_and_curl_and_reuses_cache() {
    let home = TempDir::new().unwrap();
    let bin = TempDir::new().unwrap();
    let fixture_path = Path::new("tests/fixtures/quota/copilot-user.json")
        .canonicalize()
        .unwrap();
    let marker = home.path().join("curl-ran");

    let gh_path = bin.path().join("gh");
    fs::write(
        &gh_path,
        "#!/bin/sh\n[ \"$1\" = \"auth\" ] && [ \"$2\" = \"token\" ] || exit 2\necho synthetic-cli-token\n",
    )
    .unwrap();
    fs::set_permissions(&gh_path, fs::Permissions::from_mode(0o755)).unwrap();

    let curl_path = bin.path().join("curl");
    fs::write(
        &curl_path,
        format!(
            "#!/bin/sh\nPATH=/usr/bin:/bin\ncfg=$(cat)\necho \"$cfg\" | grep -q 'Authorization: Bearer synthetic-cli-token' || exit 3\necho ran > {}\ncat {}\nprintf '\\n200'\n",
            marker.display(),
            fixture_path.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&curl_path, fs::Permissions::from_mode(0o755)).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_toktop"))
        .args(["quota", "--json"])
        .env("HOME", home.path())
        .env("PATH", bin.path())
        .env("TZ", "UTC")
        .env_remove("XDG_CACHE_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("COPILOT_GITHUB_TOKEN")
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(marker.exists());

    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let copilot = report["quotas"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["harness"] == "copilot")
        .unwrap();
    assert_eq!(copilot["group"], "premium requests");
    assert_eq!(copilot["window"], "monthly");
    assert_eq!(copilot["used_pct"], 14.7);
    assert_eq!(copilot["left_pct"], 85.3);
    assert_eq!(copilot["plan"], "business");
    assert_eq!(copilot["entitlement"], 3000);
    assert_eq!(copilot["remaining"], 2561);
    assert_eq!(copilot["overage_permitted"], true);
    assert_eq!(copilot["stale"], false);
    assert!(copilot["error"].is_null());

    fs::remove_file(&marker).unwrap();
    let status_out = Command::new(env!("CARGO_BIN_EXE_toktop"))
        .arg("status")
        .env("HOME", home.path())
        .env("PATH", bin.path())
        .env_remove("XDG_CACHE_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("COPILOT_GITHUB_TOKEN")
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .output()
        .unwrap();
    assert!(status_out.status.success());
    assert!(!marker.exists(), "status must never spawn");
    let status_text = String::from_utf8(status_out.stdout).unwrap();
    assert!(status_text.contains("copilot 85%"), "{status_text}");
}

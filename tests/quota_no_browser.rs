//! A quota fetch never opens a browser, leaves no process behind and runs once at a time, against
//! a fake `agy` on `PATH`.

#[path = "common/toktop_bin.rs"]
mod toktop_bin;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use tempfile::TempDir;
use toktop::quota::agy::AgyQuota;
use toktop::quota::{
    CommandOutput, CommandRunner, QuotaConfig, QuotaEngine, RunError, SystemRunner,
};
use toktop::sources::Roots;

const NOW_MS: i64 = 1_800_000_000_000;
const QUOTA_JSON: &str = r#"{"command":{"data":{"groups":[{"name":"Gemini Models","buckets":[{"window":"5h","remaining_fraction":0.5,"reset_time":"2027-01-01T00:00:00Z"}]}]}}}"#;

/// A fake `agy` shell script; it may only use builtins and absolute paths.
fn roots(home: &Path) -> Roots {
    Roots {
        home: home.to_path_buf(),
    }
}

fn fake_agy(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("agy");
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn running(pid: &str) -> bool {
    fs::read_to_string(format!("/proc/{}/stat", pid.trim()))
        .is_ok_and(|stat| !stat.contains(") Z "))
}

fn wait_for(what: &str, ready: impl Fn() -> bool) {
    let done = (0..250).any(|_| {
        thread::sleep(Duration::from_millis(20));
        ready()
    });
    assert!(done, "timed out waiting for {what}");
}

fn read_pid(path: &Path) -> String {
    wait_for("the fake agy to start", || {
        fs::read_to_string(path).is_ok_and(|text| text.ends_with('\n'))
    });
    fs::read_to_string(path).unwrap()
}

#[test]
fn agy_gets_no_display_a_no_op_browser_and_its_own_process_group() {
    let home = TempDir::new().unwrap();
    let seen = home.path().join("seen");
    fake_agy(
        home.path(),
        &format!(
            "read -r _ _ _ _ group _ < /proc/$$/stat\n\
             echo \"$BROWSER ${{DISPLAY-unset}} ${{WAYLAND_DISPLAY-unset}} $XDG_CURRENT_DESKTOP $((group - $$))\" > '{}'\n\
             echo '{QUOTA_JSON}'",
            seen.display()
        ),
    );

    let out = toktop_bin::toktop()
        .args(["quota", "--json"])
        .env("PATH", home.path())
        .env("HOME", home.path())
        .env_remove("XDG_CACHE_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_DATA_HOME")
        .env("DISPLAY", ":9")
        .env("WAYLAND_DISPLAY", "wayland-9")
        .env("BROWSER", "firefox")
        .env("XDG_CURRENT_DESKTOP", "GNOME")
        .output()
        .unwrap();

    assert!(out.status.success());
    assert_eq!(
        fs::read_to_string(seen).unwrap(),
        "true unset unset X-Generic 0\n"
    );
}

#[test]
fn a_timeout_kills_the_whole_process_tree() {
    let dir = TempDir::new().unwrap();
    let pid_file = dir.path().join("pid");
    let agy = fake_agy(
        dir.path(),
        &format!("/bin/sleep 30 &\necho $! > '{}'\nwait", pid_file.display()),
    );

    let result = SystemRunner.run(agy.to_str().unwrap(), &[], Duration::from_millis(500));

    assert_eq!(
        result.unwrap_err(),
        RunError::Timeout(Duration::from_millis(500))
    );
    let grandchild = read_pid(&pid_file);
    wait_for("the grandchild to die", || !running(&grandchild));
}

#[test]
fn a_timeout_after_a_sign_in_link_returns_the_output() {
    let dir = TempDir::new().unwrap();
    let agy = fake_agy(
        dir.path(),
        "echo 'Open in your browser:  https://accounts.google.com/o/oauth2/auth?x=1'\n/bin/sleep 30",
    );

    let out = SystemRunner
        .run(agy.to_str().unwrap(), &[], Duration::from_millis(500))
        .unwrap();

    assert_eq!(out.status, None);
    assert!(out.stdout.contains("oauth2"));
}

#[test]
fn a_signed_out_agy_is_reported_as_needing_a_login() {
    let dir = TempDir::new().unwrap();
    let mut provider = AgyQuota::default();
    provider.program = fake_agy(
        dir.path(),
        "echo 'Open in your browser:  https://accounts.google.com/o/oauth2/auth?x=1'\nexit 1",
    )
    .display()
    .to_string();
    let engine = QuotaEngine::new(
        roots(dir.path()),
        QuotaConfig::default(),
        vec![Box::new(provider)],
        Arc::new(SystemRunner),
    );

    let snapshots = engine.refresh(NOW_MS);

    assert_eq!(
        snapshots[0].error.as_deref(),
        Some("agy needs a login: run `agy` and sign in")
    );
}

#[test]
fn agy_dies_with_a_toktop_that_is_killed_mid_fetch() {
    let home = TempDir::new().unwrap();
    let pid_file = home.path().join("pid");
    fake_agy(
        home.path(),
        &format!("echo $$ > '{}'\nexec /bin/sleep 30", pid_file.display()),
    );
    let mut toktop = toktop_bin::toktop()
        .args(["quota", "--json"])
        .env("PATH", home.path())
        .env("HOME", home.path())
        .env_remove("XDG_CACHE_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_DATA_HOME")
        .spawn()
        .unwrap();
    let agy = read_pid(&pid_file);

    toktop.kill().unwrap();
    toktop.wait().unwrap();

    wait_for("agy to die", || !running(&agy));
}

/// Runs a second engine over the same cache while the first one is inside its fetch.
struct Overlapping {
    home: PathBuf,
    calls: Arc<AtomicUsize>,
}

struct Counting(Arc<AtomicUsize>);

impl CommandRunner for Counting {
    fn run(&self, _: &str, _: &[&str], timeout: Duration) -> Result<CommandOutput, RunError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(RunError::Timeout(timeout))
    }
}

impl CommandRunner for Overlapping {
    fn run(&self, _: &str, _: &[&str], timeout: Duration) -> Result<CommandOutput, RunError> {
        let second = agy_engine(&self.home, Arc::new(Counting(Arc::clone(&self.calls))));
        // Past the interval, so only the lock can stop it.
        second.refresh(NOW_MS + 3_600_000);
        Err(RunError::Timeout(timeout))
    }
}

fn agy_engine(home: &Path, runner: Arc<dyn CommandRunner>) -> QuotaEngine {
    QuotaEngine::new(
        roots(home),
        QuotaConfig::default(),
        vec![Box::new(AgyQuota::default())],
        runner,
    )
}

#[test]
fn one_fetch_per_harness_at_a_time_and_a_failure_waits_an_interval() {
    let home = TempDir::new().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let first = agy_engine(
        home.path(),
        Arc::new(Overlapping {
            home: home.path().to_path_buf(),
            calls: Arc::clone(&calls),
        }),
    );

    first.refresh(NOW_MS);
    assert_eq!(calls.load(Ordering::SeqCst), 0, "fetched while locked");

    let later = agy_engine(home.path(), Arc::new(Counting(Arc::clone(&calls))));
    later.refresh(NOW_MS + 60_000);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "retried within the interval"
    );

    later.refresh(NOW_MS + 600_000);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

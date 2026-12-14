//! Quota left per harness, group and window (ADR 0004).
//!
//! [`QuotaSnapshot`] is the shared contract: providers (Claude Code here, agy and OpenCode in
//! their own stories) implement [`QuotaProvider`]; the CLI, the dashboard and the status line read
//! snapshots from a [`QuotaEngine`] or a background [`Refresher`].

pub mod agy;
pub mod claude;
pub mod copilot;
pub mod opencode;
mod report;
pub mod runner;
mod store;

use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use chrono::{DateTime, Months, Utc};
use serde::{Deserialize, Serialize};

pub use report::{write_table, QuotaReport, QuotaRow};
pub use runner::{CommandOutput, CommandRunner, RunError, SystemRunner};

use crate::sources::{Harness, Roots};
use store::{Store, StoreEntry};

/// Default time between fetch attempts.
pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(300);
/// A command still running after this is killed and the fetch counts as failed.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// A snapshot older than this many intervals is stale even without an error.
pub const STALE_AFTER_INTERVALS: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaWindow {
    FiveHour,
    Weekly,
    Monthly,
}

impl QuotaWindow {
    pub fn label(self) -> &'static str {
        match self {
            QuotaWindow::FiveHour => "5h",
            QuotaWindow::Weekly => "weekly",
            QuotaWindow::Monthly => "monthly",
        }
    }

    pub fn window_seconds(self) -> Option<u64> {
        match self {
            QuotaWindow::FiveHour => Some(18_000),
            QuotaWindow::Weekly => Some(604_800),
            QuotaWindow::Monthly => None,
        }
    }
}

fn monthly_window_seconds(resets_at_ms: Option<i64>) -> Option<u64> {
    let reset = DateTime::<Utc>::from_timestamp_millis(resets_at_ms?)?;
    let start = reset.checked_sub_months(Months::new(1))?;
    u64::try_from((reset - start).num_seconds()).ok()
}

/// How fast a window is being used compared with how much of it has elapsed.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct WindowPace {
    /// Length of the window; `None` when unknown.
    pub window_seconds: Option<u64>,
    /// Share of the window already elapsed, 0-100.
    pub elapsed_pct: Option<f64>,
    /// `used_pct / elapsed_pct`: above 1.0 runs out before the reset.
    pub pace: Option<f64>,
}

pub fn compute_window_pace(
    window_seconds: Option<u64>,
    used_pct: Option<f64>,
    resets_at_ms: Option<i64>,
    now_ms: i64,
) -> WindowPace {
    let window_seconds = window_seconds.filter(|&secs| secs > 0);
    let elapsed_pct = window_seconds.zip(resets_at_ms).map(|(secs, resets)| {
        let remaining_secs = resets.saturating_sub(now_ms) as f64 / 1000.0;
        (100.0 * (1.0 - remaining_secs / secs as f64)).clamp(0.0, 100.0)
    });
    let pace = used_pct
        .filter(|u| u.is_finite())
        .zip(elapsed_pct.filter(|&e| e >= 1.0))
        .map(|(used, elapsed)| used / elapsed);
    WindowPace {
        window_seconds,
        elapsed_pct,
        pace,
    }
}

/// One quota window. `used_pct` is `None` when the vendor did not say: unknown is never 0 or 100.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowQuota {
    pub window: QuotaWindow,
    /// Share of the window used, 0-100.
    pub used_pct: Option<f64>,
    /// Reset time, Unix epoch milliseconds.
    pub resets_at_ms: Option<i64>,
    /// The vendor turned this window off for the plan.
    pub disabled: bool,
    /// Requests included in the window (Copilot premium requests).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entitlement: Option<u64>,
    /// Requests left in the window (Copilot premium requests).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<i64>,
    /// Whether usage past the entitlement is allowed (Copilot).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overage_permitted: Option<bool>,
}

impl WindowQuota {
    pub fn unknown(window: QuotaWindow) -> Self {
        Self {
            window,
            used_pct: None,
            resets_at_ms: None,
            disabled: false,
            entitlement: None,
            remaining: None,
            overage_permitted: None,
        }
    }

    pub fn left_pct(&self) -> Option<f64> {
        self.used_pct.map(|used| 100.0 - used)
    }

    pub fn pace_at(&self, now_ms: i64) -> WindowPace {
        let window_seconds = match self.window {
            QuotaWindow::Monthly => monthly_window_seconds(self.resets_at_ms),
            window => window.window_seconds(),
        };
        compute_window_pace(window_seconds, self.used_pct, self.resets_at_ms, now_ms)
    }
}

/// Quota for one harness and group, as of `fetched_at_ms`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaSnapshot {
    pub harness: Harness,
    /// Quota pool within the harness (an agy model group, a Copilot quota kind).
    pub group: String,
    pub windows: Vec<WindowQuota>,
    /// When the vendor data was fetched, Unix epoch milliseconds.
    pub fetched_at_ms: Option<i64>,
    /// Where the data came from (a file or a vendor command).
    pub source: String,
    /// The last fetch failed or the data is older than [`STALE_AFTER_INTERVALS`] intervals.
    pub stale: bool,
    /// Last fetch error, if any.
    pub error: Option<String>,
    /// Subscription plan name when the vendor reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
}

impl QuotaSnapshot {
    /// All windows unknown; shown when a provider has produced nothing yet.
    pub fn unknown(harness: Harness, group: &str, source: &str) -> Self {
        Self {
            harness,
            group: group.to_owned(),
            windows: vec![
                WindowQuota::unknown(QuotaWindow::FiveHour),
                WindowQuota::unknown(QuotaWindow::Weekly),
            ],
            fetched_at_ms: None,
            source: source.to_owned(),
            stale: false,
            error: None,
            plan: None,
        }
    }
}

/// Result of asking a vendor CLI to refresh its quota.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchOutcome {
    Done,
    Failed(String),
}

/// One quota source. `read` is cheap and never spawns; `fetch` runs the vendor CLI.
pub trait QuotaProvider: Send + Sync {
    fn harness(&self) -> Harness;
    /// Snapshots currently available locally. Empty when there is none yet.
    fn read(&self, roots: &Roots) -> Result<Vec<QuotaSnapshot>, String>;
    /// Run the vendor command that refreshes the quota, under the rules of ADR 0004.
    fn fetch(&self, runner: &dyn CommandRunner) -> FetchOutcome;
    /// Placeholder shown when nothing is known yet.
    fn placeholder(&self) -> QuotaSnapshot;
    /// Optional local fallback or fresher-signal override applied after reading cached/fetched
    /// snapshots (e.g. OpenCode's offline 429 rows in `opencode.db`).
    fn apply_local(
        &self,
        _roots: &Roots,
        _snaps: &mut Vec<QuotaSnapshot>,
        _now_ms: i64,
    ) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
pub struct QuotaConfig {
    pub interval: Duration,
    /// With `offline`, no process is spawned and only local files are read.
    pub offline: bool,
}

impl Default for QuotaConfig {
    fn default() -> Self {
        Self {
            interval: DEFAULT_INTERVAL,
            offline: false,
        }
    }
}

pub struct QuotaEngine {
    roots: Roots,
    config: QuotaConfig,
    providers: Vec<Box<dyn QuotaProvider>>,
    runner: Arc<dyn CommandRunner>,
}

impl QuotaEngine {
    pub fn new(
        roots: Roots,
        config: QuotaConfig,
        providers: Vec<Box<dyn QuotaProvider>>,
        runner: Arc<dyn CommandRunner>,
    ) -> Self {
        Self {
            roots,
            config,
            providers,
            runner,
        }
    }

    /// Every provider toktop ships, spawning the real CLIs.
    pub fn with_default_providers(roots: Roots, config: QuotaConfig) -> Self {
        let copilot = copilot::CopilotQuota::from_roots(&roots);
        let opencode = opencode::OpencodeQuota::from_roots(&roots);
        Self::new(
            roots,
            config,
            vec![
                Box::new(claude::ClaudeQuota::default()),
                Box::new(agy::AgyQuota::default()),
                Box::new(opencode),
                Box::new(copilot),
            ],
            Arc::new(SystemRunner),
        )
    }

    pub fn config(&self) -> QuotaConfig {
        self.config
    }

    /// Current snapshots from local files and toktop's cache. Never spawns.
    pub fn snapshots(&self, now_ms: i64) -> Vec<QuotaSnapshot> {
        let store = Store::load(&self.roots.quota_cache_path());
        self.providers
            .iter()
            .flat_map(|p| self.resolve(p.as_ref(), store.entry(p.harness()), now_ms))
            .collect()
    }

    /// Fetch what is due (never with `offline`), then return the current snapshots.
    /// Blocks for up to [`FETCH_TIMEOUT`] per provider that needs a fetch. A provider another
    /// instance is already fetching is served from the cache.
    pub fn refresh(&self, now_ms: i64) -> Vec<QuotaSnapshot> {
        let path = self.roots.quota_cache_path();
        self.providers
            .iter()
            .flat_map(|provider| {
                let entry = self.refresh_entry(provider.as_ref(), &path, now_ms);
                self.resolve(provider.as_ref(), Some(&entry), now_ms)
            })
            .collect()
    }

    fn refresh_entry(&self, provider: &dyn QuotaProvider, path: &Path, now_ms: i64) -> StoreEntry {
        let entry = Store::load(path)
            .entry(provider.harness())
            .cloned()
            .unwrap_or_default();
        if !self.fetch_due(provider, &entry, now_ms) {
            return self.keep_local(provider, path);
        }
        let fetching = path.with_extension(format!("{}.lock", provider.harness().name()));
        match store::try_lock(&fetching) {
            Ok(Some(_lock)) => self.fetch_locked(provider, path, now_ms),
            Ok(None) => self.keep_local(provider, path),
            Err(err) => StoreEntry {
                error: Some(format!("cannot lock the quota cache: {err}")),
                ..entry
            },
        }
    }

    /// Cache what the harness's local files say, without touching the last attempt.
    fn keep_local(&self, provider: &dyn QuotaProvider, path: &Path) -> StoreEntry {
        Store::update(path, |store| {
            let mut entry = store.entry(provider.harness()).cloned().unwrap_or_default();
            let (snapshots, _) = self.read_current(provider, &entry);
            if !snapshots.is_empty() {
                entry.snapshots = snapshots;
                store.set(provider.harness(), entry.clone());
            }
            entry
        })
    }

    /// Fetch while holding the harness's fetch lock. The attempt is saved before the vendor CLI
    /// starts, so a failed or killed fetch still waits a full interval.
    fn fetch_locked(&self, provider: &dyn QuotaProvider, path: &Path, now_ms: i64) -> StoreEntry {
        let claimed = Store::update(path, |store| {
            let mut entry = store.entry(provider.harness()).cloned().unwrap_or_default();
            // Another instance may have fetched since the first look.
            self.fetch_due(provider, &entry, now_ms).then(|| {
                entry.last_attempt_ms = Some(now_ms);
                store.set(provider.harness(), entry.clone());
                entry
            })
        });
        let Some(mut entry) = claimed else {
            return self.keep_local(provider, path);
        };
        entry.error = match provider.fetch(self.runner.as_ref()) {
            FetchOutcome::Failed(err) => Some(err),
            FetchOutcome::Done => None,
        };
        let (snapshots, _) = self.read_current(provider, &entry);
        let refreshed = snapshots
            .iter()
            .any(|s| s.fetched_at_ms.is_some_and(|t| t >= now_ms));
        if entry.error.is_none() && !refreshed {
            entry.error = Some("fetch did not refresh the quota data".to_owned());
        }
        if !snapshots.is_empty() {
            entry.snapshots = snapshots;
        }
        Store::update(path, |store| store.set(provider.harness(), entry.clone()));
        entry
    }

    fn fetch_due(&self, provider: &dyn QuotaProvider, entry: &StoreEntry, now_ms: i64) -> bool {
        if self.config.offline {
            return false;
        }
        let interval = self.config.interval.as_millis() as i64;
        let young = |t: Option<i64>| t.is_some_and(|t| now_ms - t < interval);
        let local = provider.read(&self.roots).unwrap_or_default();
        let newest_local = local.iter().filter_map(|s| s.fetched_at_ms).max();
        !young(entry.last_attempt_ms) && !young(newest_local)
    }

    /// Local data, falling back to the last good snapshot. The error is a read error, if any.
    fn read_current(
        &self,
        provider: &dyn QuotaProvider,
        entry: &StoreEntry,
    ) -> (Vec<QuotaSnapshot>, Option<String>) {
        match provider.read(&self.roots) {
            Ok(snaps) if !snaps.is_empty() => {
                let newest = |s: &[QuotaSnapshot]| s.iter().filter_map(|q| q.fetched_at_ms).max();
                if newest(&entry.snapshots) > newest(&snaps) {
                    (entry.snapshots.clone(), None)
                } else {
                    (snaps, None)
                }
            }
            Ok(_) => (entry.snapshots.clone(), None),
            Err(err) => (entry.snapshots.clone(), Some(err)),
        }
    }

    fn resolve(
        &self,
        provider: &dyn QuotaProvider,
        entry: Option<&StoreEntry>,
        now_ms: i64,
    ) -> Vec<QuotaSnapshot> {
        let default = StoreEntry::default();
        let entry = entry.unwrap_or(&default);
        let (mut snaps, read_err) = self.read_current(provider, entry);
        let mut error = entry.error.clone().or(read_err);
        let newest = snaps.iter().filter_map(|s| s.fetched_at_ms).max();
        if let (Some(attempt), Some(newest)) = (entry.last_attempt_ms, newest) {
            if newest > attempt {
                error = None;
            }
        }
        if let Err(err) = provider.apply_local(&self.roots, &mut snaps, now_ms) {
            if error.is_none() {
                error = Some(err);
            }
        }
        if snaps.is_empty() {
            let mut placeholder = provider.placeholder();
            if error.is_none() && self.config.offline {
                error = Some("no cached quota; run without --offline to fetch".to_owned());
            }
            placeholder.error = error;
            return vec![placeholder];
        }
        let max_age = self.config.interval.as_millis() as i64 * i64::from(STALE_AFTER_INTERVALS);
        for snap in &mut snaps {
            snap.error = error.clone();
            snap.stale = error.is_some()
                || snap
                    .fetched_at_ms
                    .map_or(true, |t| now_ms.saturating_sub(t) > max_age);
        }
        snaps
    }
}

/// Runs [`QuotaEngine::refresh`] on a background thread so the UI thread never waits on a fetch.
pub struct Refresher {
    latest: Arc<Mutex<Vec<QuotaSnapshot>>>,
    stop: mpsc::Sender<()>,
}

impl Refresher {
    /// Publish what is available locally right away, then keep refreshing in the background.
    pub fn spawn(engine: QuotaEngine) -> Self {
        let latest = Arc::new(Mutex::new(engine.snapshots(crate::usage::now_ms())));
        let (stop, stopped) = mpsc::channel::<()>();
        let shared = Arc::clone(&latest);
        let tick = (engine.config.interval / 10)
            .max(Duration::from_secs(1))
            .min(engine.config.interval);
        thread::spawn(move || loop {
            let snaps = engine.refresh(crate::usage::now_ms());
            if let Ok(mut guard) = shared.lock() {
                *guard = snaps;
            }
            match stopped.recv_timeout(tick) {
                Err(RecvTimeoutError::Timeout) => {}
                _ => break,
            }
        });
        Self { latest, stop }
    }

    /// The newest snapshots; never blocks on a fetch.
    pub fn latest(&self) -> Vec<QuotaSnapshot> {
        self.latest.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl Drop for Refresher {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(actual: Option<f64>, expected: f64) {
        let value = actual.expect("expected Some(f64)");
        assert!(
            (value - expected).abs() < 1e-6,
            "got {value}, expected {expected}"
        );
    }

    #[test]
    fn window_seconds_matches_contract() {
        assert_eq!(QuotaWindow::FiveHour.window_seconds(), Some(18_000));
        assert_eq!(QuotaWindow::Weekly.window_seconds(), Some(604_800));
        assert_eq!(QuotaWindow::Monthly.window_seconds(), None);
    }

    #[test]
    fn monthly_window_seconds_follow_calendar_boundaries() {
        let months = [
            ("2026-03-01T00:00:00Z", 28),
            ("2024-03-01T00:00:00Z", 29),
            ("2026-05-01T00:00:00Z", 30),
            ("2026-08-01T00:00:00Z", 31),
        ];
        for (reset, days) in months {
            let reset_ms = crate::usage::parse_timestamp_ms(reset).unwrap();
            assert_eq!(
                monthly_window_seconds(Some(reset_ms)),
                Some(days * 24 * 60 * 60)
            );
        }
        assert_eq!(monthly_window_seconds(None), None);
    }

    #[test]
    fn pace_normal_five_hour_and_weekly() {
        let now = 1_700_000_000_000_i64;
        let five_reset = now + 9_000_000;
        let five = compute_window_pace(Some(18_000), Some(60.0), Some(five_reset), now);
        assert_eq!(five.window_seconds, Some(18_000));
        approx(five.elapsed_pct, 50.0);
        approx(five.pace, 1.2);

        let weekly_remaining_ms = ((1.0_f64 - 0.71) * 604_800.0 * 1000.0).round() as i64;
        let weekly = compute_window_pace(
            Some(604_800),
            Some(74.0),
            Some(now + weekly_remaining_ms),
            now,
        );
        assert_eq!(weekly.window_seconds, Some(604_800));
        approx(weekly.elapsed_pct, 71.0);
        assert!((weekly.pace.unwrap() - (74.0 / 71.0)).abs() < 1e-4);
    }

    #[test]
    fn pace_clamps_elapsed_pct_at_zero_and_hundred() {
        let now = 1_700_000_000_000_i64;
        let far_future = compute_window_pace(Some(18_000), Some(20.0), Some(now + 36_000_000), now);
        approx(far_future.elapsed_pct, 0.0);
        assert_eq!(far_future.pace, None);

        let passed = compute_window_pace(Some(18_000), Some(45.0), Some(now - 60_000), now);
        approx(passed.elapsed_pct, 100.0);
        approx(passed.pace, 0.45);
    }

    #[test]
    fn pace_is_null_when_elapsed_under_one_and_present_at_one() {
        let now = 1_700_000_000_000_i64;
        let under_one = compute_window_pace(Some(18_000), Some(5.0), Some(now + 17_900_000), now);
        assert!(under_one.elapsed_pct.unwrap() < 1.0);
        assert_eq!(under_one.pace, None);

        let at_one = compute_window_pace(Some(18_000), Some(5.0), Some(now + 17_820_000), now);
        approx(at_one.elapsed_pct, 1.0);
        approx(at_one.pace, 5.0);
    }

    #[test]
    fn pace_handles_missing_resets_used_and_unknown_window() {
        let now = 1_700_000_000_000_i64;
        let no_reset = compute_window_pace(Some(18_000), Some(50.0), None, now);
        assert_eq!(no_reset.window_seconds, Some(18_000));
        assert_eq!(no_reset.elapsed_pct, None);
        assert_eq!(no_reset.pace, None);

        let no_used = compute_window_pace(Some(18_000), None, Some(now + 9_000_000), now);
        assert_eq!(no_used.window_seconds, Some(18_000));
        approx(no_used.elapsed_pct, 50.0);
        assert_eq!(no_used.pace, None);

        let unknown_window = compute_window_pace(None, Some(50.0), Some(now + 9_000_000), now);
        assert_eq!(unknown_window.window_seconds, None);
        assert_eq!(unknown_window.elapsed_pct, None);
        assert_eq!(unknown_window.pace, None);

        let zero_window = compute_window_pace(Some(0), Some(50.0), Some(now + 9_000_000), now);
        assert_eq!(zero_window.window_seconds, None);
        assert_eq!(zero_window.elapsed_pct, None);
        assert_eq!(zero_window.pace, None);
    }
}

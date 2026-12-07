//! Quota left per harness, group and window (ADR 0004).
//!
//! [`QuotaSnapshot`] is the shared contract: providers (Claude Code here, agy and OpenCode in
//! their own stories) implement [`QuotaProvider`]; the CLI, the dashboard and the status line read
//! snapshots from a [`QuotaEngine`] or a background [`Refresher`].

pub mod agy;
pub mod claude;
pub mod opencode;
mod report;
pub mod runner;
mod store;

use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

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
}

impl QuotaWindow {
    pub fn label(self) -> &'static str {
        match self {
            QuotaWindow::FiveHour => "5h",
            QuotaWindow::Weekly => "weekly",
        }
    }
}

/// One quota window. `used_pct` is `None` when the vendor did not say: unknown is never 0 or 100.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowQuota {
    pub window: QuotaWindow,
    pub used_pct: Option<f64>,
    pub resets_at_ms: Option<i64>,
    pub disabled: bool,
}

impl WindowQuota {
    pub fn unknown(window: QuotaWindow) -> Self {
        Self {
            window,
            used_pct: None,
            resets_at_ms: None,
            disabled: false,
        }
    }

    pub fn left_pct(&self) -> Option<f64> {
        self.used_pct.map(|used| 100.0 - used)
    }
}

/// Quota for one harness and group, as of `fetched_at_ms`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaSnapshot {
    pub harness: Harness,
    pub group: String,
    pub windows: Vec<WindowQuota>,
    pub fetched_at_ms: Option<i64>,
    pub source: String,
    pub stale: bool,
    pub error: Option<String>,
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
        Self::new(
            roots,
            config,
            vec![
                Box::new(claude::ClaudeQuota::default()),
                Box::new(agy::AgyQuota::default()),
                Box::new(opencode::OpencodeQuota::default()),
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
    /// Blocks for up to [`FETCH_TIMEOUT`] per provider that needs a fetch.
    pub fn refresh(&self, now_ms: i64) -> Vec<QuotaSnapshot> {
        let path = self.roots.quota_cache_path();
        let mut out = Vec::new();
        for provider in &self.providers {
            let mut store = Store::load(&path);
            let mut entry = store.entry(provider.harness()).cloned().unwrap_or_default();
            let mut fetch_note = None;
            if self.fetch_due(provider.as_ref(), &entry, now_ms) {
                entry.last_attempt_ms = Some(now_ms);
                store.set(provider.harness(), entry.clone());
                let _ = store.save(&path);
                entry.error = match provider.fetch(self.runner.as_ref()) {
                    FetchOutcome::Failed(err) => Some(err),
                    FetchOutcome::Done => None,
                };
                fetch_note = Some(now_ms);
            }
            let current = self.read_current(provider.as_ref(), &entry);
            if let (Some(attempt), None) = (fetch_note, &entry.error) {
                let refreshed = current
                    .0
                    .iter()
                    .any(|s| s.fetched_at_ms.is_some_and(|t| t >= attempt));
                if !refreshed {
                    entry.error = Some("fetch did not refresh the quota data".to_owned());
                }
            }
            if !current.0.is_empty() {
                entry.snapshots = current.0;
            }
            if fetch_note.is_some() || store.entry(provider.harness()) != Some(&entry) {
                store.set(provider.harness(), entry.clone());
                let _ = store.save(&path);
            }
            out.extend(self.resolve(provider.as_ref(), Some(&entry), now_ms));
        }
        out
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

//! Background refresh scheduling and per-harness failure isolation for the TUI.

use std::collections::HashSet;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::cache::{self, CacheStats, UsageCache};
use crate::fleet::{FleetPaths, RoutePreview, RouteSettings};
use crate::quota::{CommandRunner, SystemRunner};
use crate::sources::{self, CollectedSource, Harness, Roots, Status};
use crate::usage::now_ms;

/// Default dashboard refresh interval in seconds.
pub const DEFAULT_REFRESH_SECS: u64 = 2;

/// Outcome of refreshing a single harness.
#[derive(Debug, Clone)]
pub struct HarnessRefresh {
    pub harness: Harness,
    pub result: Result<CollectedSource, String>,
}

pub const CACHE_SAVE_INTERVAL: Duration = Duration::from_secs(60);

pub struct LiveCache {
    roots: Roots,
    path: PathBuf,
    cache: UsageCache,
    save_every: Duration,
    last_save_attempt: Option<Instant>,
    writes: u64,
}

impl LiveCache {
    pub fn open(roots: Roots, save_every: Duration) -> Self {
        let path = cache::cache_path(&roots);
        let (cache, _) = UsageCache::load(&path);
        let last_save_attempt = (!cache.is_dirty()).then(Instant::now);
        Self {
            roots,
            path,
            cache,
            save_every,
            last_save_attempt,
            writes: 0,
        }
    }

    pub fn refresh(&mut self, now: Instant) -> (Vec<HarnessRefresh>, CacheStats) {
        let mut stats = CacheStats::default();
        let results = Harness::ALL
            .iter()
            .map(|&harness| HarnessRefresh {
                harness,
                result: collect_harness_isolated(&self.roots, harness, &mut self.cache, &mut stats),
            })
            .collect();
        let due = self.last_save_attempt.map_or(true, |saved| {
            now.saturating_duration_since(saved) >= self.save_every
        });
        if due && self.cache.is_dirty() {
            self.save(now);
        }
        (results, stats)
    }

    pub fn flush(&mut self) {
        if self.cache.is_dirty() {
            self.save(Instant::now());
        }
    }

    pub fn writes(&self) -> u64 {
        self.writes
    }

    fn save(&mut self, now: Instant) {
        self.last_save_attempt = Some(now);
        if self.cache.save_if_dirty(&self.path).is_ok() {
            self.writes += 1;
        }
    }
}

pub fn collect_all(roots: &Roots) -> Vec<HarnessRefresh> {
    let mut live = LiveCache::open(roots.clone(), CACHE_SAVE_INTERVAL);
    let (results, _) = live.refresh(Instant::now());
    live.flush();
    results
}

/// Collect usage for one harness, isolating panics and unreadable sources as errors.
pub fn collect_harness(roots: &Roots, harness: Harness) -> Result<CollectedSource, String> {
    let cache_file = cache::cache_path(roots);
    let (mut usage_cache, _) = UsageCache::load(&cache_file);
    let result =
        collect_harness_isolated(roots, harness, &mut usage_cache, &mut CacheStats::default());
    let _ = usage_cache.save_if_dirty(&cache_file);
    result
}

fn collect_harness_isolated(
    roots: &Roots,
    harness: Harness,
    usage_cache: &mut UsageCache,
    total: &mut CacheStats,
) -> Result<CollectedSource, String> {
    let mut scratch = UsageCache::default();
    match harness {
        Harness::ClaudeCode => scratch.claude_files = usage_cache.claude_files.clone(),
        Harness::Agy => scratch.agy_files = usage_cache.agy_files.clone(),
        Harness::Opencode => {
            scratch.opencode_dbs = usage_cache.opencode_dbs.clone();
            scratch.opencode_legacy_files = usage_cache.opencode_legacy_files.clone();
        }
        Harness::Copilot => scratch.copilot_dbs = usage_cache.copilot_dbs.clone(),
    }

    let outcome = catch_unwind(AssertUnwindSafe(|| {
        let collected = sources::collect_harness_cached(roots, harness, &mut scratch, total);
        if collected.status == Status::Found
            && collected.events.is_empty()
            && collected.warnings > 0
        {
            return Err(format!(
                "failed to read {} ({} warnings)",
                harness.name(),
                collected.warnings
            ));
        }
        Ok((collected, scratch))
    }));

    match outcome {
        Ok(Ok((collected, updated))) => {
            if updated.is_dirty() {
                match harness {
                    Harness::ClaudeCode => usage_cache.claude_files = updated.claude_files,
                    Harness::Agy => usage_cache.agy_files = updated.agy_files,
                    Harness::Opencode => {
                        usage_cache.opencode_dbs = updated.opencode_dbs;
                        usage_cache.opencode_legacy_files = updated.opencode_legacy_files;
                    }
                    Harness::Copilot => usage_cache.copilot_dbs = updated.copilot_dbs,
                }
                usage_cache.mark_dirty();
            }
            Ok(collected)
        }
        Ok(Err(reason)) => Err(reason),
        Err(_) => Err(format!("{} collection panicked", harness.name())),
    }
}

/// Merge a batch of per-harness refresh results into `collected` and `stale`.
///
/// Harnesses that succeeded replace their previous snapshot and clear their stale marker.
/// Harnesses that failed keep their previous snapshot (if any) and are marked stale.
pub fn apply_refresh(
    collected: &mut Option<Vec<CollectedSource>>,
    stale: &mut HashSet<Harness>,
    results: Vec<HarnessRefresh>,
) {
    let mut previous = collected.take().unwrap_or_default();
    let mut by_harness: Vec<(Harness, CollectedSource)> = previous
        .drain(..)
        .map(|source| (source.harness, source))
        .collect();

    for update in results {
        match update.result {
            Ok(fresh) => {
                stale.remove(&update.harness);
                upsert_source(&mut by_harness, fresh);
            }
            Err(reason) => {
                stale.insert(update.harness);
                if !by_harness.iter().any(|(h, _)| *h == update.harness) {
                    by_harness.push((
                        update.harness,
                        CollectedSource {
                            harness: update.harness,
                            status: Status::Found,
                            paths: Vec::new(),
                            events: Vec::new(),
                            warnings: 1,
                            hint: Some(reason),
                        },
                    ));
                }
            }
        }
    }

    let mut ordered = Vec::with_capacity(by_harness.len());
    for harness in Harness::ALL {
        if let Some(pos) = by_harness.iter().position(|(h, _)| *h == harness) {
            ordered.push(by_harness.remove(pos).1);
        }
    }
    ordered.extend(by_harness.into_iter().map(|(_, source)| source));
    *collected = Some(ordered);
}

fn upsert_source(entries: &mut Vec<(Harness, CollectedSource)>, source: CollectedSource) {
    if let Some((_, existing)) = entries.iter_mut().find(|(h, _)| *h == source.harness) {
        *existing = source;
    } else {
        entries.push((source.harness, source));
    }
}

type CollectFn = Arc<dyn Fn() -> Vec<HarnessRefresh> + Send + Sync>;

/// Runs per-harness collection off the UI thread on a fixed interval, one pass at a time.
pub struct Collector {
    interval: Duration,
    collect_fn: CollectFn,
    running: Option<JoinHandle<Vec<HarnessRefresh>>>,
    last_completed: Option<Instant>,
    started_initial: bool,
    live: SharedCache,
}

type SharedCache = Arc<Mutex<Option<LiveCache>>>;

impl Collector {
    pub fn new(roots: Roots, interval: Duration) -> Self {
        let live = SharedCache::default();
        let shared = Arc::clone(&live);
        let mut collector = Self::with_fn(interval, move || {
            shared
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_or_insert_with(|| LiveCache::open(roots.clone(), CACHE_SAVE_INTERVAL))
                .refresh(Instant::now())
                .0
        });
        collector.live = live;
        collector
    }

    pub fn with_fn<F>(interval: Duration, collect_fn: F) -> Self
    where
        F: Fn() -> Vec<HarnessRefresh> + Send + Sync + 'static,
    {
        Self {
            interval,
            collect_fn: Arc::new(collect_fn),
            running: None,
            last_completed: None,
            started_initial: false,
            live: SharedCache::default(),
        }
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    pub fn start(&mut self) {
        if self.running.is_some() {
            return;
        }
        self.started_initial = true;
        let collect_fn = Arc::clone(&self.collect_fn);
        self.running = Some(thread::spawn(move || collect_fn()));
    }

    /// Start a refresh if none is running and either this is the first pass or `interval`
    /// has elapsed since the previous pass finished. Returns `true` when a pass was started.
    pub fn start_if_due(&mut self, now: Instant) -> bool {
        if self.running.is_some() {
            return false;
        }
        let due = !self.started_initial
            || self
                .last_completed
                .is_some_and(|t| now.saturating_duration_since(t) >= self.interval);
        if due {
            self.start();
            true
        } else {
            false
        }
    }

    /// Return finished refresh results if the background thread has completed.
    pub fn poll_finished(&mut self, now: Instant) -> Option<Vec<HarnessRefresh>> {
        if !self.running.as_ref()?.is_finished() {
            return None;
        }
        let handle = self.running.take()?;
        self.last_completed = Some(now);
        handle.join().ok()
    }
}

impl Drop for Collector {
    fn drop(&mut self) {
        let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cache) = live.as_mut() {
            cache.flush();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RouteSignal {
    Refresh,
    Stop,
}

struct RouteJob {
    roots: Roots,
    fleet_paths: FleetPaths,
    offline: bool,
    interval: Duration,
    timeout: Duration,
    runner: Arc<dyn CommandRunner>,
    latest: Arc<Mutex<Option<RoutePreview>>>,
    collected: Arc<Mutex<Option<Vec<CollectedSource>>>>,
}

pub struct RouteRefresher {
    latest: Arc<Mutex<Option<RoutePreview>>>,
    collected: Arc<Mutex<Option<Vec<CollectedSource>>>>,
    tx: mpsc::Sender<RouteSignal>,
}

impl RouteRefresher {
    pub fn spawn(
        roots: Roots,
        fleet_paths: FleetPaths,
        offline: bool,
        settings: RouteSettings,
    ) -> Self {
        Self::spawn_with_runner(
            roots,
            fleet_paths,
            offline,
            settings.refresh_interval,
            settings.timeout,
            Arc::new(SystemRunner),
        )
    }

    pub fn spawn_with_runner(
        roots: Roots,
        fleet_paths: FleetPaths,
        offline: bool,
        interval: Duration,
        timeout: Duration,
        runner: Arc<dyn CommandRunner>,
    ) -> Self {
        let latest = Arc::new(Mutex::new(None));
        let collected = Arc::new(Mutex::new(None));
        let (tx, rx) = mpsc::channel();
        let job = RouteJob {
            roots,
            fleet_paths,
            offline,
            interval,
            timeout,
            runner,
            latest: Arc::clone(&latest),
            collected: Arc::clone(&collected),
        };
        thread::spawn(move || run_route_loop(job, rx));
        Self {
            latest,
            collected,
            tx,
        }
    }

    pub fn latest(&self) -> Option<RoutePreview> {
        self.latest.lock().ok().and_then(|g| g.clone())
    }

    pub fn set_collected(&self, collected: Option<Vec<CollectedSource>>) {
        if let Ok(mut guard) = self.collected.lock() {
            *guard = collected;
        }
    }

    pub fn trigger(&self) {
        let _ = self.tx.send(RouteSignal::Refresh);
    }
}

impl Drop for RouteRefresher {
    fn drop(&mut self) {
        let _ = self.tx.send(RouteSignal::Stop);
    }
}

fn run_route_loop(job: RouteJob, rx: mpsc::Receiver<RouteSignal>) {
    loop {
        refresh_route_once(&job);
        if !wait_for_next_route_tick(&rx, job.interval) {
            break;
        }
    }
}

fn refresh_route_once(job: &RouteJob) {
    let snapshot = job.collected.lock().ok().and_then(|g| g.clone());
    let preview = RoutePreview::resolve(
        &job.roots,
        &job.fleet_paths,
        snapshot.as_deref(),
        now_ms(),
        job.runner.as_ref(),
        job.timeout,
        job.offline,
    );
    if let Ok(mut guard) = job.latest.lock() {
        *guard = Some(preview);
    }
}

fn wait_for_next_route_tick(rx: &mpsc::Receiver<RouteSignal>, interval: Duration) -> bool {
    match rx.recv_timeout(interval) {
        Ok(RouteSignal::Stop) | Err(RecvTimeoutError::Disconnected) => false,
        Err(RecvTimeoutError::Timeout) => true,
        Ok(RouteSignal::Refresh) => !drain_contains_stop(rx),
    }
}

fn drain_contains_stop(rx: &mpsc::Receiver<RouteSignal>) -> bool {
    rx.try_iter().any(|sig| sig == RouteSignal::Stop)
}

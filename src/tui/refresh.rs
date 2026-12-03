//! Background refresh scheduling and per-harness failure isolation for the TUI.

use std::collections::HashSet;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::cache::{self, CacheStats, UsageCache};
use crate::sources::{self, CollectedSource, Harness, Roots, Status};

/// Default dashboard refresh interval in seconds.
pub const DEFAULT_REFRESH_SECS: u64 = 2;

/// Outcome of refreshing a single harness.
#[derive(Debug, Clone)]
pub struct HarnessRefresh {
    pub harness: Harness,
    pub result: Result<CollectedSource, String>,
}

/// Collect usage for every harness independently so one failure cannot stop the others.
pub fn collect_all(roots: &Roots) -> Vec<HarnessRefresh> {
    let cache_file = cache::cache_path(roots);
    let (mut usage_cache, _) = UsageCache::load(&cache_file);
    let results = Harness::ALL
        .iter()
        .map(|&harness| HarnessRefresh {
            harness,
            result: collect_harness_isolated(roots, harness, &mut usage_cache),
        })
        .collect();
    let _ = usage_cache.save_if_dirty(&cache_file);
    results
}

/// Collect usage for one harness, isolating panics and unreadable sources as errors.
pub fn collect_harness(roots: &Roots, harness: Harness) -> Result<CollectedSource, String> {
    let cache_file = cache::cache_path(roots);
    let (mut usage_cache, _) = UsageCache::load(&cache_file);
    let result = collect_harness_isolated(roots, harness, &mut usage_cache);
    let _ = usage_cache.save_if_dirty(&cache_file);
    result
}

fn collect_harness_isolated(
    roots: &Roots,
    harness: Harness,
    usage_cache: &mut UsageCache,
) -> Result<CollectedSource, String> {
    let mut scratch = UsageCache::default();
    match harness {
        Harness::ClaudeCode => scratch.claude_files = usage_cache.claude_files.clone(),
        Harness::Agy => scratch.agy_files = usage_cache.agy_files.clone(),
        Harness::Opencode => {
            scratch.opencode_dbs = usage_cache.opencode_dbs.clone();
            scratch.opencode_legacy_files = usage_cache.opencode_legacy_files.clone();
        }
    }

    let outcome = catch_unwind(AssertUnwindSafe(|| {
        let mut stats = CacheStats::default();
        let collected = sources::collect_harness_cached(roots, harness, &mut scratch, &mut stats);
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
}

impl Collector {
    pub fn new(roots: Roots, interval: Duration) -> Self {
        Self::with_fn(interval, move || collect_all(&roots))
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

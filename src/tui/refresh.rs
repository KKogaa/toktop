//! Background refresh scheduling and per-harness failure isolation for the TUI.

use std::collections::HashSet;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::sources::{agy, claude, opencode, CollectedSource, Harness, Roots, Status};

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
    Harness::ALL
        .iter()
        .map(|&harness| HarnessRefresh {
            harness,
            result: collect_harness(roots, harness),
        })
        .collect()
}

/// Collect usage for one harness, isolating panics and unreadable sources as errors.
pub fn collect_harness(roots: &Roots, harness: Harness) -> Result<CollectedSource, String> {
    let outcome = catch_unwind(AssertUnwindSafe(|| collect_harness_inner(roots, harness)));
    match outcome {
        Ok(result) => result,
        Err(_) => Err(format!("{} collection panicked", harness.name())),
    }
}

fn collect_harness_inner(roots: &Roots, harness: Harness) -> Result<CollectedSource, String> {
    let paths: Vec<PathBuf> = roots
        .candidates(harness)
        .into_iter()
        .filter(|p| p.exists())
        .collect();
    if paths.is_empty() {
        return Ok(CollectedSource {
            harness,
            status: Status::NotFound,
            paths,
            events: Vec::new(),
            warnings: 0,
            hint: None,
        });
    }

    let mut collected = CollectedSource {
        harness,
        status: Status::Found,
        paths,
        events: Vec::new(),
        warnings: 0,
        hint: None,
    };

    match harness {
        Harness::ClaudeCode => {
            let result = claude::collect(&collected.paths[0]);
            collected.warnings = result.warnings;
            collected.events = result.events;
        }
        Harness::Agy => {
            let result = agy::collect_all(&collected.paths);
            collected.warnings = result.warnings;
            collected.events = result.events;
        }
        Harness::Opencode => {
            let result = opencode::collect_all(&collected.paths);
            collected.warnings = result.warnings;
            if let Some(hint) = result.unsupported_schema {
                collected.status = Status::UnsupportedSchema;
                collected.hint = Some(hint);
            } else {
                collected.events = result.events;
            }
        }
    }

    if collected.status == Status::Found && collected.events.is_empty() && collected.warnings > 0 {
        return Err(format!(
            "failed to read {} ({} warnings)",
            harness.name(),
            collected.warnings
        ));
    }

    Ok(collected)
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

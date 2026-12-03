//! Data sources: one module per harness, each turning local logs into `UsageEvent`s.

use std::path::PathBuf;

use serde::Serialize;

pub mod agy;
pub mod claude;
pub mod opencode;

use crate::cache::{self, CacheStats, UsageCache};
use crate::usage::{filter_window, total_by_model, UsageEvent, UsageTotals, Window};

/// Which coding-agent harness produced a usage event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Harness {
    ClaudeCode,
    Agy,
    Opencode,
}

impl Harness {
    pub const ALL: [Harness; 3] = [Harness::ClaudeCode, Harness::Agy, Harness::Opencode];

    pub fn name(self) -> &'static str {
        match self {
            Harness::ClaudeCode => "claude-code",
            Harness::Agy => "agy",
            Harness::Opencode => "opencode",
        }
    }
}

/// Token totals for one model, as reported in the summary.
#[derive(Debug, Clone, Serialize)]
pub struct ModelUsage {
    pub model: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

/// Whether a harness's local data was found on this machine, and what it holds.
#[derive(Debug, Clone, Serialize)]
pub struct SourceStatus {
    pub harness: Harness,
    pub status: Status,
    pub paths: Vec<PathBuf>,
    pub usage: Vec<ModelUsage>,
    /// Sum of `usage` across models; zero when the harness is not found.
    pub totals: UsageTotals,
    /// Malformed lines and input read failures.
    pub warnings: u64,
    /// Hint shown when a source cannot be read (for example, an unsupported schema).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Raw usage events and metadata collected from one harness in a single pass.
#[derive(Debug, Clone)]
pub struct CollectedSource {
    pub harness: Harness,
    pub status: Status,
    pub paths: Vec<PathBuf>,
    pub events: Vec<UsageEvent>,
    pub warnings: u64,
    pub hint: Option<String>,
}

impl CollectedSource {
    /// Build a `SourceStatus` aggregating only the events inside `window`.
    pub fn status_for_window(&self, window: Window, now_ms: i64) -> SourceStatus {
        let mut totals = UsageTotals::default();
        let usage = if self.status == Status::Found {
            let filtered = filter_window(&self.events, window, now_ms);
            filtered.iter().for_each(|event| totals.add_event(event));
            usage_by_model(&filtered)
        } else {
            Vec::new()
        };
        SourceStatus {
            harness: self.harness,
            status: self.status,
            paths: self.paths.clone(),
            usage,
            totals,
            warnings: self.warnings,
            hint: self.hint.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Found,
    NotFound,
    UnsupportedSchema,
}

/// Paths toktop reads, rooted at a home directory so tests can point at fixtures.
#[derive(Debug, Clone)]
pub struct Roots {
    pub home: PathBuf,
}

impl Roots {
    pub fn from_env() -> anyhow::Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| anyhow::anyhow!("HOME is not set"))?;
        Ok(Self { home })
    }

    pub fn candidates(&self, harness: Harness) -> Vec<PathBuf> {
        match harness {
            Harness::ClaudeCode => claude::roots(&self.home),
            Harness::Agy => agy::roots(&self.home),
            Harness::Opencode => opencode::roots(&self.home),
        }
    }
}

/// Detect which harnesses have local data under `roots`.
pub fn detect(roots: &Roots) -> Vec<SourceStatus> {
    Harness::ALL
        .iter()
        .map(|&harness| {
            let paths: Vec<PathBuf> = roots
                .candidates(harness)
                .into_iter()
                .filter(|p| p.exists())
                .collect();
            let status = if paths.is_empty() {
                Status::NotFound
            } else {
                Status::Found
            };
            SourceStatus {
                harness,
                status,
                paths,
                usage: Vec::new(),
                totals: UsageTotals::default(),
                warnings: 0,
                hint: None,
            }
        })
        .collect()
}

/// Detect sources and collect raw usage events once per harness, using the
/// incremental on-disk cache under `$XDG_CACHE_HOME` (or `<home>/.cache`).
pub fn collect(roots: &Roots) -> Vec<CollectedSource> {
    collect_with_stats(roots).0
}

/// [`collect`], also returning cache reuse / incremental-parse statistics.
pub fn collect_with_stats(roots: &Roots) -> (Vec<CollectedSource>, CacheStats) {
    let cache_file = cache::cache_path(roots);
    let (mut usage_cache, rebuilt) = UsageCache::load(&cache_file);
    let mut stats = CacheStats {
        rebuilt,
        ..CacheStats::default()
    };

    let collected = detect(roots)
        .into_iter()
        .map(|source| {
            let mut collected = CollectedSource {
                harness: source.harness,
                status: source.status,
                paths: source.paths,
                events: Vec::new(),
                warnings: 0,
                hint: None,
            };
            if collected.status != Status::Found {
                match collected.harness {
                    Harness::ClaudeCode => {
                        if !usage_cache.claude_files.is_empty() {
                            usage_cache.claude_files.clear();
                            usage_cache.mark_dirty();
                        }
                    }
                    Harness::Agy => {
                        if !usage_cache.agy_files.is_empty() {
                            usage_cache.agy_files.clear();
                            usage_cache.mark_dirty();
                        }
                    }
                    Harness::Opencode => {
                        if !usage_cache.opencode_dbs.is_empty()
                            || !usage_cache.opencode_legacy_files.is_empty()
                        {
                            usage_cache.opencode_dbs.clear();
                            usage_cache.opencode_legacy_files.clear();
                            usage_cache.mark_dirty();
                        }
                    }
                }
                return collected;
            }
            match collected.harness {
                Harness::ClaudeCode => {
                    let result =
                        claude::collect_cached(&collected.paths[0], &mut usage_cache, &mut stats);
                    collected.warnings = result.warnings;
                    collected.events = result.events;
                }
                Harness::Agy => {
                    let result =
                        agy::collect_all_cached(&collected.paths, &mut usage_cache, &mut stats);
                    collected.warnings = result.warnings;
                    collected.events = result.events;
                }
                Harness::Opencode => {
                    let result = opencode::collect_all_cached(
                        &collected.paths,
                        &mut usage_cache,
                        &mut stats,
                    );
                    collected.warnings = result.warnings;
                    if let Some(hint) = result.unsupported_schema {
                        collected.status = Status::UnsupportedSchema;
                        collected.hint = Some(hint);
                    } else {
                        collected.events = result.events;
                    }
                }
            }
            collected
        })
        .collect();

    let _ = usage_cache.save_if_dirty(&cache_file);
    (collected, stats)
}

/// Per-model token totals for `events`, sorted by model id.
pub fn usage_by_model(events: &[UsageEvent]) -> Vec<ModelUsage> {
    total_by_model(events)
        .into_iter()
        .map(|(model, totals)| ModelUsage {
            model,
            input: totals.input,
            output: totals.output,
            cache_read: totals.cache_read,
            cache_write: totals.cache_write,
        })
        .collect()
}

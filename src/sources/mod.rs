//! Data sources: one module per harness, each turning local logs into `UsageEvent`s.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub mod agy;
pub mod claude;
pub mod copilot;
pub mod opencode;

use crate::cache::{self, CacheFields, CacheStats, UsageCache};
use crate::pricing::Prices;
use crate::usage::{filter_window, total_by_model, UsageEvent, UsageTotals, Window};

/// Which coding-agent harness produced a usage event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Harness {
    ClaudeCode,
    Agy,
    Opencode,
    Copilot,
}

impl Harness {
    pub const ALL: [Harness; 4] = [
        Harness::ClaudeCode,
        Harness::Agy,
        Harness::Opencode,
        Harness::Copilot,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Harness::ClaudeCode => "claude-code",
            Harness::Agy => "agy",
            Harness::Opencode => "opencode",
            Harness::Copilot => "copilot",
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
    pub cost_usd: Option<f64>,
    pub cache_hit_ratio: Option<f64>,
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
        self.status_for_window_inner(window, now_ms, None)
    }

    /// Build a `SourceStatus` aggregating events inside `window`, with per-model `cost_usd`.
    pub fn status_for_window_with_prices(
        &self,
        window: Window,
        now_ms: i64,
        prices: &Prices,
    ) -> SourceStatus {
        self.status_for_window_inner(window, now_ms, Some(prices))
    }

    fn status_for_window_inner(
        &self,
        window: Window,
        now_ms: i64,
        prices: Option<&Prices>,
    ) -> SourceStatus {
        let mut totals = UsageTotals::default();
        let usage = if self.status == Status::Found {
            let filtered = filter_window(&self.events, window, now_ms);
            filtered.iter().for_each(|event| totals.add_event(event));
            usage_by_model_inner(&filtered, prices, CacheFields::of(self.harness).read)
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

    /// Claude Code's state file, whose `cachedUsageUtilization` holds the quota.
    pub fn claude_json(&self) -> PathBuf {
        self.home.join(".claude.json")
    }

    /// toktop's own quota snapshot cache, next to the usage cache.
    pub fn quota_cache_path(&self) -> PathBuf {
        cache::cache_path(self).with_file_name("quota.json")
    }

    /// toktop's own available-models cache, next to the usage cache.
    pub fn models_cache_path(&self) -> PathBuf {
        cache::cache_path(self).with_file_name("models.json")
    }

    pub fn candidates(&self, harness: Harness) -> Vec<PathBuf> {
        match harness {
            Harness::ClaudeCode => claude::roots(&self.home),
            Harness::Agy => agy::roots(&self.home),
            Harness::Opencode => opencode::roots(&self.home),
            Harness::Copilot => copilot::roots(&self.home),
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

    let collected = Harness::ALL
        .iter()
        .map(|&harness| collect_harness_cached(roots, harness, &mut usage_cache, &mut stats))
        .collect();

    let _ = usage_cache.save_if_dirty(&cache_file);
    (collected, stats)
}

/// Detect and collect usage events for one harness using `usage_cache`.
pub(crate) fn collect_harness_cached(
    roots: &Roots,
    harness: Harness,
    usage_cache: &mut UsageCache,
    stats: &mut CacheStats,
) -> CollectedSource {
    let paths: Vec<PathBuf> = roots
        .candidates(harness)
        .into_iter()
        .filter(|p| p.exists())
        .collect();
    if paths.is_empty() {
        match harness {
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
            Harness::Copilot => {
                if !usage_cache.copilot_dbs.is_empty() {
                    usage_cache.copilot_dbs.clear();
                    usage_cache.mark_dirty();
                }
            }
        }
        return CollectedSource {
            harness,
            status: Status::NotFound,
            paths,
            events: Vec::new(),
            warnings: 0,
            hint: None,
        };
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
            let result = claude::collect_cached(&collected.paths[0], usage_cache, stats);
            collected.warnings = result.warnings;
            collected.events = result.events;
        }
        Harness::Agy => {
            let result = agy::collect_all_cached(&collected.paths, usage_cache, stats);
            collected.warnings = result.warnings;
            collected.events = result.events;
        }
        Harness::Opencode => {
            let result = opencode::collect_all_cached(&collected.paths, usage_cache, stats);
            collected.warnings = result.warnings;
            if let Some(hint) = result.unsupported_schema {
                collected.status = Status::UnsupportedSchema;
                collected.hint = Some(hint);
            } else {
                collected.events = result.events;
            }
        }
        Harness::Copilot => {
            let result = copilot::collect_all_cached(&collected.paths, usage_cache, stats);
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
}

/// Per-model token totals for `events`, sorted by model id.
pub fn usage_by_model(events: &[UsageEvent]) -> Vec<ModelUsage> {
    usage_by_model_inner(events, None, true)
}

/// Per-model token totals, estimated cost, and cache hit ratio for `events`, sorted by model id.
pub fn usage_by_model_with_prices(
    events: &[UsageEvent],
    prices: &Prices,
    report_cache_read: bool,
) -> Vec<ModelUsage> {
    usage_by_model_inner(events, Some(prices), report_cache_read)
}

fn usage_by_model_inner(
    events: &[UsageEvent],
    prices: Option<&Prices>,
    report_cache_read: bool,
) -> Vec<ModelUsage> {
    total_by_model(events)
        .into_iter()
        .map(|(model, totals)| {
            let cost_usd =
                prices.and_then(|p| p.price(&model).map(|price| price.cost_usd(&totals)));
            let cache_hit_ratio = report_cache_read
                .then(|| cache::hit_ratio(&totals))
                .flatten();
            ModelUsage {
                model,
                input: totals.input,
                output: totals.output,
                cache_read: totals.cache_read,
                cache_write: totals.cache_write,
                cost_usd,
                cache_hit_ratio,
            }
        })
        .collect()
}

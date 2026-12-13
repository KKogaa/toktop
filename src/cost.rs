use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, SecondsFormat};
use serde::Serialize;

use crate::pricing::Prices;
use crate::sources::{self, CollectedSource, Harness, Roots, Status};
use crate::usage::{event_in_window, parse_timestamp_ms, UsageEvent, UsageTotals, Window};
use crate::JSON_SCHEMA_VERSION;

pub const DEFAULT_WINDOW: Window = Window::D30;

/// Usage and estimated cost for one cwd, harness, model and subagent.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CostEntry {
    /// Canonical working directory (symlinks resolved).
    pub cwd: String,
    pub harness: Harness,
    pub model: String,
    /// Subagent name for subagent usage; `None` for the main agent.
    pub subagent: Option<String>,
    pub sessions: usize,
    /// First and last event, RFC3339 UTC.
    pub first_at: String,
    pub last_at: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// `None` when the model has no known price.
    pub cost_usd: Option<f64>,
}

impl CostEntry {
    pub fn total_tokens(&self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
    }
}

/// The `toktop cost --json` document.
#[derive(Debug, Clone, Serialize)]
pub struct CostReport {
    pub schema_version: u32,
    /// RFC3339 UTC.
    pub generated_at: String,
    pub window: Window,
    pub entries: Vec<CostEntry>,
}

pub fn cost_at(
    roots: &Roots,
    window: Option<Window>,
    cwds: &[PathBuf],
    prices: &Prices,
    now_ms: i64,
) -> CostReport {
    let collected = sources::collect(roots);
    build_report(&collected, window, cwds, prices, now_ms)
}

pub fn build_report(
    collected: &[CollectedSource],
    window: Option<Window>,
    cwds: &[PathBuf],
    prices: &Prices,
    now_ms: i64,
) -> CostReport {
    let window = window.unwrap_or(DEFAULT_WINDOW);
    let filters: Vec<PathBuf> = cwds.iter().map(|p| canonicalize_path(p)).collect();
    let mut canonical_cache: HashMap<String, PathBuf> = HashMap::new();
    let mut grouped: BTreeMap<GroupKey, CostAcc> = BTreeMap::new();

    let events = collected
        .iter()
        .filter(|src| src.status == Status::Found)
        .flat_map(|src| src.events.iter())
        .filter(|event| event_in_window(event, window, now_ms));

    for event in events {
        let Some(raw_cwd) = event
            .cwd
            .as_deref()
            .filter(|c| !c.is_empty() && Path::new(c).is_absolute())
        else {
            continue;
        };
        let resolved = canonical_cache
            .entry(raw_cwd.to_owned())
            .or_insert_with(|| canonicalize_path(Path::new(raw_cwd)));
        let Some(target_cwd) = resolve_target_cwd(resolved, &filters) else {
            continue;
        };
        let key = GroupKey {
            cwd: target_cwd,
            harness_rank: harness_rank(event.harness),
            subagent: event.subagent.clone(),
            model: event.model.clone(),
        };
        grouped
            .entry(key)
            .or_insert_with(|| CostAcc::new(event.harness))
            .add_event(event);
    }

    let entries = grouped
        .into_iter()
        .map(|(key, acc)| acc.into_entry(key, prices))
        .collect();

    CostReport {
        schema_version: JSON_SCHEMA_VERSION,
        generated_at: format_iso_utc(now_ms),
        window,
        entries,
    }
}

pub fn canonicalize_path(raw: &Path) -> PathBuf {
    let abs = make_absolute(raw);
    if let Ok(real) = fs::canonicalize(&abs) {
        return real;
    }
    if let Some((real_ancestor, tail)) = abs.ancestors().find_map(|anc| {
        let real = fs::canonicalize(anc).ok()?;
        let tail = abs.strip_prefix(anc).ok()?;
        Some((real, tail))
    }) {
        return normalize_lexical(&real_ancestor.join(tail));
    }
    normalize_lexical(&abs)
}

fn make_absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        return path.to_path_buf();
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(
                    normalized.components().next_back(),
                    Some(Component::Normal(_))
                ) {
                    normalized.pop();
                } else if !normalized.is_absolute() {
                    normalized.push(component.as_os_str());
                }
            }
            Component::Normal(segment) => normalized.push(segment),
        }
    }
    normalized
}

fn resolve_target_cwd(event_cwd: &Path, filters: &[PathBuf]) -> Option<String> {
    if filters.is_empty() {
        return Some(event_cwd.to_string_lossy().into_owned());
    }
    filters
        .iter()
        .filter(|filter| event_cwd.starts_with(filter))
        .max_by_key(|filter| filter.components().count())
        .map(|matched| matched.to_string_lossy().into_owned())
}

fn harness_rank(harness: Harness) -> usize {
    Harness::ALL
        .iter()
        .position(|&h| h == harness)
        .unwrap_or(usize::MAX)
}

fn format_iso_utc(ms: i64) -> String {
    DateTime::from_timestamp_millis(ms)
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Secs, true))
        .unwrap_or_default()
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct GroupKey {
    cwd: String,
    harness_rank: usize,
    subagent: Option<String>,
    model: String,
}

struct CostAcc {
    harness: Harness,
    sessions: BTreeSet<String>,
    totals: UsageTotals,
    first_at: String,
    first_ms: Option<i64>,
    last_at: String,
    last_ms: Option<i64>,
}

impl CostAcc {
    fn new(harness: Harness) -> Self {
        Self {
            harness,
            sessions: BTreeSet::new(),
            totals: UsageTotals::default(),
            first_at: String::new(),
            first_ms: None,
            last_at: String::new(),
            last_ms: None,
        }
    }

    fn add_event(&mut self, event: &UsageEvent) {
        self.sessions.insert(event.session.clone());
        self.totals.add_event(event);
        self.record_timestamp(&event.timestamp);
    }

    fn record_timestamp(&mut self, timestamp: &str) {
        match parse_timestamp_ms(timestamp) {
            Some(ms) => {
                if self.first_ms.map_or(true, |cur| ms < cur) {
                    self.first_ms = Some(ms);
                    self.first_at = timestamp.to_owned();
                }
                if self.last_ms.map_or(true, |cur| ms >= cur) {
                    self.last_ms = Some(ms);
                    self.last_at = timestamp.to_owned();
                }
            }
            None => {
                if self.first_at.is_empty() && !timestamp.is_empty() {
                    self.first_at = timestamp.to_owned();
                }
                if self.last_ms.is_none() && !timestamp.is_empty() {
                    self.last_at = timestamp.to_owned();
                }
            }
        }
    }

    fn into_entry(self, key: GroupKey, prices: &Prices) -> CostEntry {
        let cost_usd = prices
            .price(&key.model)
            .map(|price| price.cost_usd(&self.totals));
        CostEntry {
            cwd: key.cwd,
            harness: self.harness,
            model: key.model,
            subagent: key.subagent,
            sessions: self.sessions.len(),
            first_at: self.first_at,
            last_at: self.last_at,
            input: self.totals.input,
            output: self.totals.output,
            cache_read: self.totals.cache_read,
            cache_write: self.totals.cache_write,
            cost_usd,
        }
    }
}

#[derive(Default)]
struct BlockTotals {
    tokens: u64,
    cost_usd: f64,
    has_priced: bool,
    has_unpriced: bool,
}

impl BlockTotals {
    fn add(&mut self, entry: &CostEntry) {
        self.tokens = self.tokens.saturating_add(entry.total_tokens());
        match entry.cost_usd {
            Some(usd) => {
                self.cost_usd += usd;
                self.has_priced = true;
            }
            None => {
                self.has_unpriced = true;
            }
        }
    }

    fn format_cost(&self) -> String {
        if !self.has_priced {
            return "n/a".to_owned();
        }
        if self.has_unpriced {
            format!("${:.2} *", self.cost_usd)
        } else {
            format!("${:.2}", self.cost_usd)
        }
    }
}

fn group_by_cwd(entries: &[CostEntry]) -> BTreeMap<&str, Vec<&CostEntry>> {
    let mut by_cwd: BTreeMap<&str, Vec<&CostEntry>> = BTreeMap::new();
    for entry in entries {
        by_cwd.entry(entry.cwd.as_str()).or_default().push(entry);
    }
    by_cwd
}

pub fn write_table(out: &mut impl Write, report: &CostReport) -> std::io::Result<()> {
    if report.entries.is_empty() {
        writeln!(out, "no usage in window {}", report.window)?;
        return Ok(());
    }

    let by_cwd = group_by_cwd(&report.entries);
    let mut grand = BlockTotals::default();
    let mut unpriced_models: BTreeSet<&str> = BTreeSet::new();

    for (index, (cwd, rows)) in by_cwd.iter().enumerate() {
        if index > 0 {
            writeln!(out)?;
        }
        write_cwd_block(out, cwd, rows, &mut grand, &mut unpriced_models)?;
    }

    writeln!(out)?;
    writeln!(
        out,
        "total ({})  tokens: {}  est. cost: {}",
        report.window,
        grand.tokens,
        grand.format_cost()
    )?;
    if !unpriced_models.is_empty() {
        let models: Vec<&str> = unpriced_models.into_iter().collect();
        writeln!(
            out,
            "note: API-equivalent estimate excludes models with no known price: {}",
            models.join(", ")
        )?;
    }
    Ok(())
}

fn write_cwd_block<'a>(
    out: &mut impl Write,
    cwd: &str,
    rows: &[&'a CostEntry],
    grand: &mut BlockTotals,
    unpriced_models: &mut BTreeSet<&'a str>,
) -> std::io::Result<()> {
    writeln!(out, "{cwd}")?;
    writeln!(
        out,
        "  {:<12}  {:<32}  {:<16}  {:>8}  {:>12}  {:>10}",
        "harness", "model", "subagent", "sessions", "tokens", "est. cost"
    )?;
    let mut block = BlockTotals::default();
    for entry in rows {
        let subagent = entry.subagent.as_deref().unwrap_or("-");
        let cost = entry
            .cost_usd
            .map_or_else(|| "n/a".to_owned(), |usd| format!("${usd:.2}"));
        if entry.cost_usd.is_none() {
            unpriced_models.insert(entry.model.as_str());
        }
        block.add(entry);
        grand.add(entry);
        writeln!(
            out,
            "  {:<12}  {:<32}  {:<16}  {:>8}  {:>12}  {:>10}",
            entry.harness.name(),
            entry.model,
            subagent,
            entry.sessions,
            entry.total_tokens(),
            cost
        )?;
    }
    writeln!(
        out,
        "  {:<12}  {:<32}  {:<16}  {:>8}  {:>12}  {:>10}",
        "subtotal",
        "",
        "",
        "",
        block.tokens,
        block.format_cost()
    )?;
    Ok(())
}

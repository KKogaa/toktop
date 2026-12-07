//! Available models per coding subscription (`toktop models`).
//!
//! Discovers models from vendor CLIs (`agy models`, `opencode models`) under ADR 0004's rules
//! (10 s timeout then kill, null stdin, `--offline` disables spawning, daily cache in
//! `models.json`), and enriches every model with fleet-route config (`fleet-models.json`) and
//! recent local usage. Harnesses without a list command (`claude-code`, `copilot`) show only
//! models configured in `fleet-models.json` and models seen in local usage.

pub mod parse;
pub mod report;
pub mod store;

use std::collections::BTreeMap;
use std::time::Duration;

use chrono::DateTime;
use serde::{Deserialize, Serialize};

use crate::fleet::{FleetModels, FleetPaths};
use crate::pricing::Prices;
use crate::quota::{CommandRunner, RunError, FETCH_TIMEOUT};
use crate::sources::{self, Harness, ModelUsage, Roots, Status};
use crate::usage::Window;
use crate::JSON_SCHEMA_VERSION;

use parse::{parse_agy_models, parse_opencode_models, DiscoveredModel, ParseResult};
use store::ModelStore;

/// Default cache lifetime for CLI model lists (24 hours).
pub const DEFAULT_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// Default window for recent usage shown beside each model.
pub const DEFAULT_USAGE_WINDOW: Window = Window::D7;

const OPENCODE_DEFAULT_PROVIDER: &str = "zai-coding-plan";
const OPENCODE_DEFAULT_PREFIX: &str = "zai-coding-plan/";

/// Where a model entry was learned from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelSource {
    Cli,
    FleetConfig,
    LocalUsage,
}

impl ModelSource {
    pub fn label(self) -> &'static str {
        match self {
            ModelSource::Cli => "cli",
            ModelSource::FleetConfig => "fleet-config",
            ModelSource::LocalUsage => "local-usage",
        }
    }
}

/// Recent local usage for one model in the selected window.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecentUsage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub total: u64,
    pub cost_usd: Option<f64>,
}

impl From<&ModelUsage> for RecentUsage {
    fn from(u: &ModelUsage) -> Self {
        Self {
            input: u.input,
            output: u.output,
            cache_read: u.cache_read,
            cache_write: u.cache_write,
            total: u
                .input
                .saturating_add(u.output)
                .saturating_add(u.cache_read)
                .saturating_add(u.cache_write),
            cost_usd: u.cost_usd,
        }
    }
}

/// One model row in a harness catalog.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CatalogEntry {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub sources: Vec<ModelSource>,
    pub allowed: bool,
    pub roles: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<RecentUsage>,
}

/// Available models for one harness/subscription.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HarnessCatalog {
    pub harness: String,
    pub subscription: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub list_command: Option<String>,
    /// RFC3339 UTC timestamp of the last successful CLI fetch, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<String>,
    /// Age of the cached CLI list in seconds, if fetched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub age_secs: Option<i64>,
    pub stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub models: Vec<CatalogEntry>,
}

/// Top-level `toktop models` report.
#[derive(Debug, Clone, Serialize)]
pub struct ModelsReport {
    pub schema_version: u32,
    pub offline: bool,
    pub window: Window,
    pub all_providers: bool,
    pub harnesses: Vec<HarnessCatalog>,
    pub warnings: Vec<String>,
}

/// Options controlling a `toktop models` run.
#[derive(Debug, Clone, Copy)]
pub struct ModelsConfig {
    pub offline: bool,
    pub refresh: bool,
    pub all_providers: bool,
    pub window: Window,
    pub max_age: Duration,
}

impl Default for ModelsConfig {
    fn default() -> Self {
        Self {
            offline: false,
            refresh: false,
            all_providers: false,
            window: DEFAULT_USAGE_WINDOW,
            max_age: DEFAULT_MAX_AGE,
        }
    }
}

/// Build the full models catalog across all coding subscriptions as of `now_ms`.
pub fn build_report(
    roots: &Roots,
    fleet_paths: &FleetPaths,
    prices: &Prices,
    config: ModelsConfig,
    runner: &dyn CommandRunner,
    now_ms: i64,
) -> ModelsReport {
    let mut warnings = Vec::new();
    let fleet = match FleetModels::load(&fleet_paths.models) {
        Ok(models) => models,
        Err(err) => {
            warnings.push(format!("fleet-models.json unavailable: {err}"));
            FleetModels::default()
        }
    };

    let collected = sources::collect(roots);
    let mut usage_by_harness: BTreeMap<&'static str, BTreeMap<String, RecentUsage>> =
        BTreeMap::new();
    for src in &collected {
        let status = src.status_for_window_with_prices(config.window, now_ms, prices);
        if status.status == Status::Found {
            let map = status
                .usage
                .iter()
                .map(|u| (u.model.clone(), RecentUsage::from(u)))
                .collect();
            usage_by_harness.insert(src.harness.name(), map);
        }
    }

    let cache_path = roots.models_cache_path();
    let mut store = ModelStore::load(&cache_path);

    let agy_catalog = build_cli_harness(
        CliSpec {
            harness: Harness::Agy.name(),
            subscription: "Antigravity",
            cache_key: "agy",
            program: "agy",
            args: &["models"],
            list_command: "agy models",
            parser: parse_agy_models,
            usage_prefix_filter: None,
        },
        &mut store,
        &cache_path,
        &fleet,
        usage_by_harness.get(Harness::Agy.name()),
        config,
        runner,
        now_ms,
        &mut warnings,
    );

    let (oc_sub, oc_key, oc_args, oc_cmd, oc_prefix): (&str, &str, &[&str], &str, Option<&str>) =
        if config.all_providers {
            (
                "OpenCode (all providers)",
                "opencode:all",
                &["models"],
                "opencode models",
                None,
            )
        } else {
            (
                "OpenCode (z.ai coding plan)",
                "opencode:zai-coding-plan",
                &["models", OPENCODE_DEFAULT_PROVIDER],
                "opencode models zai-coding-plan",
                Some(OPENCODE_DEFAULT_PREFIX),
            )
        };

    let opencode_catalog = build_cli_harness(
        CliSpec {
            harness: Harness::Opencode.name(),
            subscription: oc_sub,
            cache_key: oc_key,
            program: "opencode",
            args: oc_args,
            list_command: oc_cmd,
            parser: parse_opencode_models,
            usage_prefix_filter: oc_prefix,
        },
        &mut store,
        &cache_path,
        &fleet,
        usage_by_harness.get(Harness::Opencode.name()),
        config,
        runner,
        now_ms,
        &mut warnings,
    );

    let claude_catalog = build_passive_harness(
        Harness::ClaudeCode.name(),
        "Claude Code",
        &fleet,
        usage_by_harness.get(Harness::ClaudeCode.name()),
    );

    let copilot_catalog = build_passive_harness("copilot", "GitHub Copilot", &fleet, None);

    ModelsReport {
        schema_version: JSON_SCHEMA_VERSION,
        offline: config.offline,
        window: config.window,
        all_providers: config.all_providers,
        harnesses: vec![
            agy_catalog,
            opencode_catalog,
            claude_catalog,
            copilot_catalog,
        ],
        warnings,
    }
}

struct CliSpec<'a> {
    harness: &'a str,
    subscription: &'a str,
    cache_key: &'a str,
    program: &'a str,
    args: &'a [&'a str],
    list_command: &'a str,
    parser: fn(&str) -> ParseResult,
    usage_prefix_filter: Option<&'a str>,
}

#[allow(clippy::too_many_arguments)]
fn build_cli_harness(
    spec: CliSpec<'_>,
    store: &mut ModelStore,
    cache_path: &std::path::Path,
    fleet: &FleetModels,
    usage: Option<&BTreeMap<String, RecentUsage>>,
    config: ModelsConfig,
    runner: &dyn CommandRunner,
    now_ms: i64,
    warnings: &mut Vec<String>,
) -> HarnessCatalog {
    let max_age_ms = config.max_age.as_millis() as i64;
    let mut entry = store.entry(spec.cache_key).cloned().unwrap_or_default();

    let due = !config.offline
        && (config.refresh
            || entry
                .last_attempt_ms
                .map_or(true, |last| now_ms - last >= max_age_ms));

    if due {
        entry.last_attempt_ms = Some(now_ms);
        store.set(spec.cache_key, entry.clone());
        let _ = store.save(cache_path);

        match fetch_cli_models(spec.program, spec.args, spec.parser, runner) {
            Ok((models, malformed)) => {
                if malformed > 0 {
                    warnings.push(format!(
                        "{}: skipped {malformed} malformed line(s) from `{}`",
                        spec.harness, spec.list_command
                    ));
                }
                entry.models = models;
                entry.fetched_at_ms = Some(now_ms);
                entry.error = None;
            }
            Err(err) => {
                entry.error = Some(err);
            }
        }
        store.set(spec.cache_key, entry.clone());
        let _ = store.save(cache_path);
    }

    let stale = entry.error.is_some()
        || entry
            .fetched_at_ms
            .is_some_and(|t| now_ms - t >= max_age_ms);
    let age_secs = entry.fetched_at_ms.map(|t| (now_ms - t).max(0) / 1000);
    let models = merge_models(
        spec.harness,
        &entry.models,
        false,
        fleet,
        usage,
        spec.usage_prefix_filter,
    );

    HarnessCatalog {
        harness: spec.harness.to_owned(),
        subscription: spec.subscription.to_owned(),
        list_command: Some(spec.list_command.to_owned()),
        fetched_at: rfc3339(entry.fetched_at_ms),
        age_secs,
        stale,
        error: entry.error,
        models,
    }
}

fn build_passive_harness(
    harness: &str,
    subscription: &str,
    fleet: &FleetModels,
    usage: Option<&BTreeMap<String, RecentUsage>>,
) -> HarnessCatalog {
    let models = merge_models(harness, &[], true, fleet, usage, None);
    HarnessCatalog {
        harness: harness.to_owned(),
        subscription: subscription.to_owned(),
        list_command: None,
        fetched_at: None,
        age_secs: None,
        stale: false,
        error: None,
        models,
    }
}

fn fetch_cli_models(
    program: &str,
    args: &[&str],
    parser: fn(&str) -> ParseResult,
    runner: &dyn CommandRunner,
) -> Result<(Vec<DiscoveredModel>, usize), String> {
    let out = runner
        .run(program, args, FETCH_TIMEOUT)
        .map_err(|err| format_run_error(program, err))?;
    if out.status != Some(0) {
        let detail = first_line(&out.stderr)
            .or_else(|| first_line(&out.stdout))
            .unwrap_or("non-zero exit");
        return Err(format!("{program} exited {:?}: {detail}", out.status));
    }
    let parsed = parser(&out.stdout);
    if parsed.models.is_empty() {
        return Err(format!(
            "{program} returned no parseable models ({} malformed line(s))",
            parsed.malformed
        ));
    }
    Ok((parsed.models, parsed.malformed))
}

fn format_run_error(program: &str, err: RunError) -> String {
    match err {
        RunError::NotFound => format!("{program} not found on PATH"),
        RunError::Timeout(d) => format!("{program} timed out after {}s", d.as_secs()),
        RunError::Spawn(msg) => format!("failed to run {program}: {msg}"),
    }
}

fn first_line(s: &str) -> Option<&str> {
    s.lines().map(str::trim).find(|l| !l.is_empty())
}

fn rfc3339(ms: Option<i64>) -> Option<String> {
    DateTime::from_timestamp_millis(ms?)
        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

fn merge_models(
    harness: &str,
    cli_models: &[DiscoveredModel],
    include_allowed_literals: bool,
    fleet: &FleetModels,
    usage: Option<&BTreeMap<String, RecentUsage>>,
    usage_prefix_filter: Option<&str>,
) -> Vec<CatalogEntry> {
    let mut order: Vec<String> = Vec::new();
    let mut entries: BTreeMap<String, (Option<String>, Vec<ModelSource>)> = BTreeMap::new();

    let mut add = |id: String, display_name: Option<String>, source: ModelSource| {
        if let Some((existing_name, sources)) = entries.get_mut(&id) {
            if existing_name.is_none() && display_name.is_some() {
                *existing_name = display_name;
            }
            if !sources.contains(&source) {
                sources.push(source);
            }
        } else {
            order.push(id.clone());
            entries.insert(id, (display_name, vec![source]));
        }
    };

    for m in cli_models {
        add(m.id.clone(), m.display_name.clone(), ModelSource::Cli);
    }

    if include_allowed_literals {
        if let Some(allowed) = fleet.allowed.get(harness) {
            for pattern in allowed {
                if !pattern.contains('*') {
                    add(pattern.clone(), None, ModelSource::FleetConfig);
                }
            }
        }
    }

    for role in fleet.roles.values() {
        for cand in &role.candidates {
            if cand.harness == harness {
                add(cand.model.clone(), None, ModelSource::FleetConfig);
            }
        }
    }

    if let Some(usage_map) = usage {
        for model_id in usage_map.keys() {
            let matches_filter = usage_prefix_filter.map_or(true, |p| model_id.starts_with(p));
            if matches_filter {
                add(model_id.clone(), None, ModelSource::LocalUsage);
            }
        }
    }
    if let Some(usage_map) = usage {
        for model_id in usage_map.keys() {
            if let Some((_, sources)) = entries.get_mut(model_id) {
                if !sources.contains(&ModelSource::LocalUsage) {
                    sources.push(ModelSource::LocalUsage);
                }
            }
        }
    }

    let roles_by_model = roles_for_harness(fleet, harness);

    order
        .into_iter()
        .filter_map(|id| {
            let (display_name, mut sources) = entries.remove(&id)?;
            sources.sort();
            let roles = roles_by_model.get(&id).cloned().unwrap_or_default();
            let allowed = fleet.is_allowed(harness, &id);
            let pool = fleet.pool_of(harness, &id).map(str::to_owned);
            let recent = usage.and_then(|u| u.get(&id).cloned());
            Some(CatalogEntry {
                id,
                display_name,
                sources,
                allowed,
                roles,
                pool,
                usage: recent,
            })
        })
        .collect()
}

fn roles_for_harness(fleet: &FleetModels, harness: &str) -> BTreeMap<String, Vec<String>> {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (role_name, role_cfg) in &fleet.roles {
        for cand in &role_cfg.candidates {
            if cand.harness == harness {
                let roles = map.entry(cand.model.clone()).or_default();
                if !roles.contains(role_name) {
                    roles.push(role_name.clone());
                }
            }
        }
    }
    map
}

/// Format a human-readable age string from seconds (e.g. `just now`, `5m ago`, `3h ago`, `2d ago`).
pub fn format_age(age_secs: i64) -> String {
    let secs = age_secs.max(0);
    if secs < 60 {
        "just now".to_owned()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

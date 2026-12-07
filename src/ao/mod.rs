//! Agent Orchestrator (`ao`) sessions joined with local usage, agy model-switch logs,
//! and `fleet-models.json` pools/roles.

pub mod agy_log;
pub mod client;
pub mod refresh;
pub mod store;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::fleet::models::glob_match;
use crate::fleet::{FleetModels, FleetPaths};
use crate::pricing::Prices;
use crate::quota::runner::CommandRunner;
use crate::quota::{DEFAULT_INTERVAL, FETCH_TIMEOUT, STALE_AFTER_INTERVALS};
use crate::sources::{self, CollectedSource, Roots, Status};
use crate::usage::{event_in_window, UsageEvent, UsageTotals, Window};
use crate::JSON_SCHEMA_VERSION;

pub use client::{AgentConfig, AoPr, ProjectAgentConfigs};
pub use refresh::AoRefresher;
pub use store::{AoStore, CachedAoSession};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ValueSource {
    Log,
    Transcript,
    Config,
    FleetConfig,
}

impl ValueSource {
    pub fn as_str(self) -> &'static str {
        match self {
            ValueSource::Log => "log",
            ValueSource::Transcript => "transcript",
            ValueSource::Config => "config",
            ValueSource::FleetConfig => "fleet-config",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelObservation {
    pub model: String,
    pub model_source: ValueSource,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub effort_source: Option<ValueSource>,
}

impl ModelObservation {
    /// Compact display like `Gemini 4 Neon (medium, log)` or `claude-opus-5-5 (high, config)`.
    pub fn display_short(&self) -> String {
        match &self.effort {
            Some(effort) => format!("{} ({effort})", self.model),
            None => self.model.clone(),
        }
    }

    pub fn display_with_source(&self) -> String {
        match (&self.effort, self.effort_source) {
            (Some(effort), Some(es)) if es == self.model_source => {
                format!("{} ({effort}) [{}]", self.model, self.model_source.as_str())
            }
            (Some(effort), Some(es)) => format!(
                "{} [{}] (effort: {effort} [{}])",
                self.model,
                self.model_source.as_str(),
                es.as_str()
            ),
            (Some(effort), None) => {
                format!("{} ({effort}) [{}]", self.model, self.model_source.as_str())
            }
            (None, _) => format!("{} [{}]", self.model, self.model_source.as_str()),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AoFeature {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub issue: Option<u64>,
    #[serde(default)]
    pub prs: Vec<AoPr>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AoSession {
    pub id: String,
    pub project: Option<String>,
    pub status: String,
    pub last_activity: Option<String>,
    pub agent: Option<String>,
    pub harness: Option<String>,
    pub plan: Option<String>,
    pub models: Vec<ModelObservation>,
    pub feature: AoFeature,
    pub totals: UsageTotals,
    pub cost_usd: Option<f64>,
    pub is_terminated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AoReport {
    pub schema_version: u32,
    pub window: Window,
    pub fetched_at_ms: Option<i64>,
    pub stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub sessions: Vec<AoSession>,
}

impl AoReport {
    pub fn empty(window: Window) -> Self {
        Self {
            schema_version: JSON_SCHEMA_VERSION,
            window,
            fetched_at_ms: None,
            stale: false,
            error: None,
            sessions: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AoConfig {
    pub cache_path: PathBuf,
    pub offline: bool,
    pub timeout: Duration,
    pub interval: Duration,
}

impl AoConfig {
    pub fn from_roots(roots: &Roots, offline: bool) -> Self {
        Self {
            cache_path: default_cache_path(roots),
            offline,
            timeout: FETCH_TIMEOUT,
            interval: DEFAULT_INTERVAL,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AoOptions {
    pub project: Option<String>,
    pub include_terminated: bool,
    pub window: Window,
}

impl Default for AoOptions {
    fn default() -> Self {
        Self {
            project: None,
            include_terminated: false,
            window: Window::All,
        }
    }
}

/// Cache location: `$XDG_CACHE_HOME/toktop/ao.json`, fallback `<home>/.cache/toktop/ao.json`.
pub fn default_cache_path(roots: &Roots) -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| roots.home.join(".cache"));
    base.join("toktop").join("ao.json")
}

/// Fetch (unless `--offline`) `ao` sessions and join them with local usage, agy logs,
/// and `fleet-models.json`.
pub fn collect_report(
    roots: &Roots,
    fleet_paths: &FleetPaths,
    prices: &Prices,
    config: &AoConfig,
    runner: &dyn CommandRunner,
    opts: &AoOptions,
    now_ms: i64,
) -> AoReport {
    let store = refresh_store(config, runner, opts.include_terminated, now_ms);
    let collected = sources::collect(roots);
    report_from_store(
        &store,
        roots,
        fleet_paths,
        &collected,
        prices,
        config,
        opts,
        now_ms,
    )
}

/// Fetch fresh `ao` metadata when online, or read cached metadata when offline or on failure.
pub fn refresh_store(
    config: &AoConfig,
    runner: &dyn CommandRunner,
    include_terminated: bool,
    now_ms: i64,
) -> AoStore {
    let mut cached = AoStore::load(&config.cache_path);
    if config.offline {
        return cached;
    }

    let needs_terminated_upgrade = include_terminated && !cached.include_terminated;
    let interval_ms = config.interval.as_millis() as i64;
    let fresh_attempt = cached
        .last_attempt_ms
        .is_some_and(|t| now_ms.saturating_sub(t) < interval_ms);
    if fresh_attempt && !needs_terminated_upgrade {
        return cached;
    }

    match fetch_live_store(runner, config.timeout, include_terminated, now_ms) {
        Ok(fresh) => {
            let _ = fresh.save(&config.cache_path);
            fresh
        }
        Err(err) => {
            cached.last_attempt_ms = Some(now_ms);
            cached.error = Some(err);
            let _ = cached.save(&config.cache_path);
            cached
        }
    }
}

fn fetch_live_store(
    runner: &dyn CommandRunner,
    timeout: Duration,
    include_terminated: bool,
    now_ms: i64,
) -> Result<AoStore, String> {
    let raw_sessions = client::list_sessions(runner, timeout, include_terminated)?;
    let mut project_ids: BTreeSet<String> = BTreeSet::new();
    let mut sessions = Vec::with_capacity(raw_sessions.len());

    for raw in raw_sessions {
        let project = clean_opt(raw.project_id);
        if let Some(p) = &project {
            project_ids.insert(p.clone());
        }

        let detail = client::get_session(runner, timeout, &raw.id).ok().flatten();

        let role =
            clean_opt(raw.role).or_else(|| detail.as_ref().and_then(|d| clean_opt(d.role.clone())));
        let kind =
            clean_opt(raw.kind).or_else(|| detail.as_ref().and_then(|d| clean_opt(d.kind.clone())));
        let branch = clean_opt(raw.branch)
            .or_else(|| detail.as_ref().and_then(|d| clean_opt(d.branch.clone())));
        let prs = if !raw.prs.is_empty() {
            raw.prs
        } else {
            detail.as_ref().map(|d| d.prs.clone()).unwrap_or_default()
        };
        let mode = detail.and_then(|d| clean_opt(d.mode));

        let is_orch = is_orchestrator(role.as_deref(), kind.as_deref());
        let agent = if is_orch {
            Some("orchestrator".to_owned())
        } else {
            client::fetch_session_agent(runner, timeout, &raw.id)
                .ok()
                .flatten()
        };

        sessions.push(CachedAoSession {
            id: raw.id,
            project,
            role,
            kind,
            harness: clean_opt(raw.harness),
            display_name: clean_opt(raw.display_name),
            status: clean_opt(raw.status),
            branch,
            prs,
            is_terminated: raw.is_terminated,
            last_activity_at: clean_opt(raw.last_activity_at),
            created_at: clean_opt(raw.created_at),
            mode,
            agent,
        });
    }

    let mut project_configs: BTreeMap<String, ProjectAgentConfigs> = BTreeMap::new();
    for project_id in project_ids {
        if let Ok(cfg) = client::get_project_agent_configs(runner, timeout, &project_id) {
            project_configs.insert(project_id, cfg);
        }
    }

    Ok(AoStore::new_snapshot(
        now_ms,
        include_terminated,
        sessions,
        project_configs,
    ))
}

/// Build an [`AoReport`] by joining a cached/fresh [`AoStore`] with local usage events,
/// agy logs, and `fleet-models.json`. Pure with respect to `ao` (never spawns).
#[allow(clippy::too_many_arguments)]
pub fn report_from_store(
    store: &AoStore,
    roots: &Roots,
    fleet_paths: &FleetPaths,
    collected: &[CollectedSource],
    prices: &Prices,
    config: &AoConfig,
    opts: &AoOptions,
    now_ms: i64,
) -> AoReport {
    let fleet = FleetModels::load(&fleet_paths.models).ok();
    let stale_after_ms = config
        .interval
        .saturating_mul(STALE_AFTER_INTERVALS)
        .as_millis() as i64;
    let age_stale = store
        .fetched_at_ms
        .is_some_and(|t| now_ms.saturating_sub(t) > stale_after_ms);
    let stale = store.error.is_some() || age_stale;

    let filtered: Vec<&CachedAoSession> = store
        .sessions
        .iter()
        .filter(|s| opts.include_terminated || !s.is_terminated)
        .filter(|s| match &opts.project {
            Some(p) => s.project.as_deref() == Some(p.as_str()),
            None => true,
        })
        .collect();

    let agy_ids: BTreeSet<String> = filtered
        .iter()
        .filter(|s| {
            s.harness
                .as_deref()
                .is_some_and(|h| h.eq_ignore_ascii_case("agy"))
        })
        .map(|s| s.id.clone())
        .collect();
    let agy_models = agy_log::collect_agy_models(roots, &agy_ids);

    let mut events_by_session: BTreeMap<String, Vec<&UsageEvent>> = BTreeMap::new();
    for src in collected.iter().filter(|s| s.status == Status::Found) {
        for ev in &src.events {
            if !event_in_window(ev, opts.window, now_ms) {
                continue;
            }
            if let Some(session_id) = worktree_session_id(&ev.project) {
                events_by_session
                    .entry(session_id.to_owned())
                    .or_default()
                    .push(ev);
            }
        }
    }

    let sessions = filtered
        .into_iter()
        .map(|s| {
            let evs = events_by_session
                .get(&s.id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let mut totals = UsageTotals::default();
            let mut by_model: BTreeMap<String, UsageTotals> = BTreeMap::new();
            for ev in evs {
                totals.add_event(ev);
                by_model.entry(ev.model.clone()).or_default().add_event(ev);
            }
            let cost_usd = estimate_cost(&by_model, prices);
            let is_orch = is_orchestrator(s.role.as_deref(), s.kind.as_deref());
            let proj_cfg = s
                .project
                .as_deref()
                .and_then(|p| store.project_configs.get(p));

            let models = resolve_models(
                s,
                is_orch,
                agy_models.get(&s.id).map(Vec::as_slice),
                &by_model,
                proj_cfg,
                fleet.as_ref(),
            );
            let plan = resolve_plan(s.harness.as_deref(), &models, fleet.as_ref());
            let issue = s.branch.as_deref().and_then(parse_issue_from_branch);

            AoSession {
                id: s.id.clone(),
                project: s.project.clone(),
                status: s.status.clone().unwrap_or_else(|| "unknown".to_owned()),
                last_activity: s.last_activity_at.clone().or_else(|| s.created_at.clone()),
                agent: s.agent.clone(),
                harness: s.harness.clone(),
                plan,
                models,
                feature: AoFeature {
                    name: s.display_name.clone(),
                    branch: s.branch.clone(),
                    issue,
                    prs: s.prs.clone(),
                },
                totals,
                cost_usd,
                is_terminated: s.is_terminated,
            }
        })
        .collect();

    AoReport {
        schema_version: JSON_SCHEMA_VERSION,
        window: opts.window,
        fetched_at_ms: store.fetched_at_ms,
        stale,
        error: store.error.clone(),
        sessions,
    }
}

fn estimate_cost(by_model: &BTreeMap<String, UsageTotals>, prices: &Prices) -> Option<f64> {
    let mut sum = 0.0;
    let mut any_priced = false;
    for (model, totals) in by_model {
        if let Some(price) = prices.price(model) {
            sum += price.cost_usd(totals);
            any_priced = true;
        }
    }
    any_priced.then_some(sum)
}

fn clean_opt(val: Option<String>) -> Option<String> {
    val.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn is_orchestrator(role: Option<&str>, kind: Option<&str>) -> bool {
    role.is_some_and(|r| r.eq_ignore_ascii_case("orchestrator"))
        || kind.is_some_and(|k| k.eq_ignore_ascii_case("orchestrator"))
}

fn resolve_models(
    session: &CachedAoSession,
    is_orch: bool,
    agy_switches: Option<&[ModelObservation]>,
    transcript_models: &BTreeMap<String, UsageTotals>,
    proj_cfg: Option<&ProjectAgentConfigs>,
    fleet: Option<&FleetModels>,
) -> Vec<ModelObservation> {
    let harness = session.harness.as_deref();
    if harness.is_some_and(|h| h.eq_ignore_ascii_case("agy")) {
        if let Some(switches) = agy_switches.filter(|s| !s.is_empty()) {
            return switches.to_vec();
        }
    }

    let mut out = Vec::new();
    for model in transcript_models.keys() {
        let (effort, effort_source) = resolve_effort(
            is_orch,
            harness,
            session.agent.as_deref(),
            model,
            proj_cfg,
            fleet,
        );
        out.push(ModelObservation {
            model: model.clone(),
            model_source: ValueSource::Transcript,
            effort,
            effort_source,
        });
    }
    out
}

fn resolve_effort(
    is_orch: bool,
    harness: Option<&str>,
    agent: Option<&str>,
    model: &str,
    proj_cfg: Option<&ProjectAgentConfigs>,
    fleet: Option<&FleetModels>,
) -> (Option<String>, Option<ValueSource>) {
    if let Some(effort) = proj_cfg.and_then(|cfg| cfg.effort_for(is_orch, harness)) {
        return (Some(effort.to_ascii_lowercase()), Some(ValueSource::Config));
    }
    if let (Some(fleet), Some(harness)) = (fleet, harness) {
        let norm_model = normalize_model_for_glob(model);
        for role in fleet.roles.values() {
            if let Some(agent_name) = agent {
                if !role.agents.is_empty()
                    && !role
                        .agents
                        .iter()
                        .any(|a| a.eq_ignore_ascii_case(agent_name))
                {
                    continue;
                }
            }
            for cand in &role.candidates {
                if !cand.harness.eq_ignore_ascii_case(harness) {
                    continue;
                }
                let matches_model = glob_match(&cand.model, model)
                    || glob_match(&cand.model, &norm_model)
                    || cand.model.eq_ignore_ascii_case(model);
                if matches_model {
                    if let Some(effort) = cand
                        .effort
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        return (
                            Some(effort.to_ascii_lowercase()),
                            Some(ValueSource::FleetConfig),
                        );
                    }
                }
            }
        }
    }
    (None, None)
}

/// Map harness + models + `fleet-models.json` pools to a factual plan/pool label.
/// Never invents plan names: falls back to `<harness>` or `<harness> / <pool>`.
pub fn resolve_plan(
    harness: Option<&str>,
    models: &[ModelObservation],
    fleet: Option<&FleetModels>,
) -> Option<String> {
    let harness = harness?.trim();
    if harness.is_empty() {
        return None;
    }
    let mut pools: BTreeSet<String> = BTreeSet::new();
    for obs in models {
        let norm = normalize_model_for_glob(&obs.model);
        if let Some(pool) = fleet.and_then(|f| {
            f.pool_of(harness, &obs.model)
                .or_else(|| f.pool_of(harness, &norm))
        }) {
            pools.insert(pool.to_owned());
        } else if harness.eq_ignore_ascii_case("opencode")
            && obs.model.starts_with("zai-coding-plan/")
        {
            pools.insert("zai-coding-plan".to_owned());
        }
    }
    if pools.is_empty() {
        Some(harness.to_owned())
    } else {
        let joined = pools.into_iter().collect::<Vec<_>>().join(", ");
        Some(format!("{harness} / {joined}"))
    }
}

fn normalize_model_for_glob(model: &str) -> String {
    let mut out = String::with_capacity(model.len());
    let mut prev_dash = false;
    for ch in model.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_end_matches('-').to_owned()
}

/// Extract the `ao` session id from a worktree path or Claude project slug.
///
/// Recognizes:
/// - `.../.ao/data/worktrees/<project>/<session_id>` (and subdirectories)
/// - `...--ao-data-worktrees-<project>-<session_id>` (Claude slug fallback)
pub fn worktree_session_id(project_path: &str) -> Option<&str> {
    let parts: Vec<&str> = project_path.split('/').filter(|p| !p.is_empty()).collect();
    if let Some(window) = parts
        .windows(5)
        .find(|w| w[0] == ".ao" && w[1] == "data" && w[2] == "worktrees")
    {
        return Some(window[4]);
    }
    // Claude slug fallback: `-home-user--ao-data-worktrees-<project>-<session_id>`
    if let Some(pos) = project_path.find("--ao-data-worktrees-") {
        let rest = &project_path[pos + "--ao-data-worktrees-".len()..];
        // Session ids typically start with `<project>-`, even for hyphenated project names
        // (e.g. `my-app-my-app-12` -> `my-app-12`).
        for (idx, ch) in rest.char_indices() {
            if ch == '-' {
                let prefix = &rest[..idx];
                let after = &rest[idx + 1..];
                if !prefix.is_empty()
                    && after
                        .strip_prefix(prefix)
                        .is_some_and(|tail| tail.starts_with('-'))
                {
                    return Some(after);
                }
            }
        }
        if let Some((_, after)) = rest.split_once('-') {
            if !after.is_empty() {
                return Some(after);
            }
        }
    }
    None
}

/// Parse an issue number from a branch name like `feat/89-ao-sessions`, `fix/12-bug`,
/// or `chore/42-cleanup`. Returns `None` for `ao/ao-sessions/root` or `main`.
pub fn parse_issue_from_branch(branch: &str) -> Option<u64> {
    let after_slash = branch.split_once('/')?.1;
    let digits: String = after_slash
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        return None;
    }
    let rest = &after_slash[digits.len()..];
    if rest.is_empty() || rest.starts_with('-') || rest.starts_with('/') {
        digits.parse::<u64>().ok()
    } else {
        None
    }
}

/// Render `toktop ao` as a human-readable table.
pub fn write_table<W: Write>(w: &mut W, report: &AoReport, now_ms: i64) -> io::Result<()> {
    let mut header = format!("ao sessions (window: {})", report.window);
    if let Some(fetched) = report.fetched_at_ms {
        let age_secs = now_ms.saturating_sub(fetched).max(0) / 1000;
        let age = if age_secs < 60 {
            format!("{age_secs}s ago")
        } else if age_secs < 3600 {
            format!("{}m ago", age_secs / 60)
        } else {
            format!("{}h ago", age_secs / 3600)
        };
        header.push_str(&format!(" · as of {age}"));
    }
    if report.stale {
        header.push_str(" [stale]");
    }
    writeln!(w, "{header}")?;
    if let Some(err) = &report.error {
        writeln!(w, "warning: {err}")?;
    }
    if report.sessions.is_empty() {
        writeln!(w, "(no ao sessions found)")?;
        return Ok(());
    }

    let rows: Vec<[String; 9]> = report
        .sessions
        .iter()
        .map(|s| {
            let project = s.project.as_deref().unwrap_or("-").to_owned();
            let agent = s.agent.as_deref().unwrap_or("-").to_owned();
            let plan = s.plan.as_deref().unwrap_or("-").to_owned();
            let models = if s.models.is_empty() {
                "-".to_owned()
            } else {
                s.models
                    .iter()
                    .map(ModelObservation::display_with_source)
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let feature = format_feature_short(&s.feature);
            let tokens = if s.totals.total() == 0 {
                "-".to_owned()
            } else {
                format_tokens_short(s.totals.total())
            };
            let cost = s
                .cost_usd
                .map(|c| format!("${c:.2}"))
                .unwrap_or_else(|| "-".to_owned());
            [
                s.id.clone(),
                project,
                agent,
                plan,
                models,
                feature,
                s.status.clone(),
                tokens,
                cost,
            ]
        })
        .collect();

    let headers = [
        "SESSION", "PROJECT", "AGENT", "PLAN", "MODEL", "FEATURE", "STATUS", "TOKENS", "COST",
    ];
    let mut widths = headers.map(str::len);
    for row in &rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }

    writeln!(
        w,
        "{:<w0$}  {:<w1$}  {:<w2$}  {:<w3$}  {:<w4$}  {:<w5$}  {:<w6$}  {:>w7$}  {:>w8$}",
        headers[0],
        headers[1],
        headers[2],
        headers[3],
        headers[4],
        headers[5],
        headers[6],
        headers[7],
        headers[8],
        w0 = widths[0],
        w1 = widths[1],
        w2 = widths[2],
        w3 = widths[3],
        w4 = widths[4],
        w5 = widths[5],
        w6 = widths[6],
        w7 = widths[7],
        w8 = widths[8],
    )?;
    for row in &rows {
        writeln!(
            w,
            "{:<w0$}  {:<w1$}  {:<w2$}  {:<w3$}  {:<w4$}  {:<w5$}  {:<w6$}  {:>w7$}  {:>w8$}",
            row[0],
            row[1],
            row[2],
            row[3],
            row[4],
            row[5],
            row[6],
            row[7],
            row[8],
            w0 = widths[0],
            w1 = widths[1],
            w2 = widths[2],
            w3 = widths[3],
            w4 = widths[4],
            w5 = widths[5],
            w6 = widths[6],
            w7 = widths[7],
            w8 = widths[8],
        )?;
    }
    Ok(())
}

pub fn format_feature_short(feature: &AoFeature) -> String {
    let mut parts = Vec::new();
    if let Some(issue) = feature.issue {
        parts.push(format!("#{issue}"));
    }
    if let Some(name) = &feature.name {
        parts.push(name.clone());
    } else if let Some(branch) = &feature.branch {
        parts.push(branch.clone());
    }
    if !feature.prs.is_empty() {
        let prs = feature
            .prs
            .iter()
            .map(|pr| format!("PR #{}", pr.number))
            .collect::<Vec<_>>()
            .join(", ");
        parts.push(format!("[{prs}]"));
    }
    if parts.is_empty() {
        "-".to_owned()
    } else {
        parts.join(" ")
    }
}

fn format_tokens_short(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_issue_numbers_from_branch_names() {
        assert_eq!(parse_issue_from_branch("feat/89-ao-sessions"), Some(89));
        assert_eq!(parse_issue_from_branch("fix/12-crash"), Some(12));
        assert_eq!(parse_issue_from_branch("chore/7"), Some(7));
        assert_eq!(parse_issue_from_branch("ao/ao-sessions/root"), None);
        assert_eq!(parse_issue_from_branch("main"), None);
    }

    #[test]
    fn extracts_session_id_from_worktree_paths_and_slugs() {
        assert_eq!(
            worktree_session_id("/home/user/.ao/data/worktrees/toktop/toktop-75"),
            Some("toktop-75")
        );
        assert_eq!(
            worktree_session_id("/home/user/.ao/data/worktrees/toktop/toktop-75/src"),
            Some("toktop-75")
        );
        assert_eq!(
            worktree_session_id("-home-user--ao-data-worktrees-toktop-toktop-75"),
            Some("toktop-75")
        );
        assert_eq!(
            worktree_session_id("-home-user--ao-data-worktrees-my-app-my-app-12"),
            Some("my-app-12")
        );
        assert_eq!(worktree_session_id("/home/user/projects/toktop"), None);
    }

    #[test]
    fn resolves_plan_without_inventing_names() {
        let fleet: FleetModels = serde_json::from_str(
            r#"{
              "harnesses": {
                "agy": { "pools": { "gemini": ["gemini-*"], "claude": ["claude-*"] } }
              }
            }"#,
        )
        .unwrap();
        let obs = vec![ModelObservation {
            model: "Gemini 4 Neon".to_owned(),
            model_source: ValueSource::Log,
            effort: Some("medium".to_owned()),
            effort_source: Some(ValueSource::Log),
        }];
        assert_eq!(
            resolve_plan(Some("agy"), &obs, Some(&fleet)).as_deref(),
            Some("agy / gemini")
        );
        assert_eq!(
            resolve_plan(Some("agy"), &[], Some(&fleet)).as_deref(),
            Some("agy")
        );
        let oc = vec![ModelObservation {
            model: "zai-coding-plan/glm-5.3".to_owned(),
            model_source: ValueSource::Transcript,
            effort: None,
            effort_source: None,
        }];
        assert_eq!(
            resolve_plan(Some("opencode"), &oc, Some(&fleet)).as_deref(),
            Some("opencode / zai-coding-plan")
        );
        assert_eq!(
            resolve_plan(Some("copilot"), &[], Some(&fleet)).as_deref(),
            Some("copilot")
        );
        assert_eq!(resolve_plan(None, &[], Some(&fleet)), None);
    }
}

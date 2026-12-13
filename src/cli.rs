//! Command-line interface: `toktop` opens the dashboard, subcommands print reports.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use clap::{Parser, Subcommand};
use serde::Serialize;

use crate::cache::{hit_ratio, model_saved_usd, saved_usd, CacheFields};
use crate::fleet::{
    FleetPaths, Headroom, ModelHeadroomReport, RoleRouteReport, RouteCandidateReport, RoutePreview,
    RouteSettings, RouteSource,
};
use crate::models::{
    build_report as build_models_report, report::write_table as write_models_table, ModelsConfig,
    DEFAULT_USAGE_WINDOW,
};
use crate::pricing::{config_path, CostEstimate, Prices};
use crate::quota::{
    write_table as write_quota_table, CommandRunner, QuotaConfig, QuotaEngine, QuotaReport,
    Refresher, SystemRunner,
};
use crate::sources::{self, Harness, ModelUsage, Roots, SourceStatus, Status};
use crate::usage::{
    event_in_window, now_ms, usage_by_project_in_window_with_prices,
    usage_by_session_in_window_with_prices, ProjectUsage, SessionUsage, UsageEvent, UsageTotals,
    Window,
};
use crate::JSON_SCHEMA_VERSION;

#[derive(Debug, Parser)]
#[command(name = "toktop", version, about)]
pub struct Cli {
    /// Dashboard refresh interval in seconds.
    #[arg(
        long,
        default_value_t = crate::tui::DEFAULT_REFRESH_SECS,
        value_parser = parse_interval_secs
    )]
    pub interval: u64,
    /// Never start vendor CLIs (`claude`, `agy`, `zai-usage`, `opencode`); read local files and cache only.
    #[arg(long, global = true)]
    pub offline: bool,
    /// Seconds between quota fetches (also how long a fetched quota counts as fresh).
    #[arg(
        long,
        global = true,
        default_value_t = crate::quota::DEFAULT_INTERVAL.as_secs(),
        value_parser = parse_interval_secs
    )]
    pub quota_interval: u64,
    #[command(subcommand)]
    pub command: Option<Command>,
}

fn parse_interval_secs(raw: &str) -> Result<u64, String> {
    let secs: u64 = raw
        .parse()
        .map_err(|_| format!("invalid interval {raw:?}: expected a positive integer"))?;
    if secs == 0 {
        return Err("interval must be at least 1 second".to_owned());
    }
    Ok(secs)
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Print a usage report for every harness.
    Summary {
        /// Print machine-readable JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// Limit report to one time window (5h, 24h, 7d, 30d, all).
        #[arg(long)]
        window: Option<Window>,
    },
    /// Print token usage and estimated cost per project.
    Projects {
        /// Print machine-readable JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// Limit report to one time window (5h, 24h, 7d, 30d, all). Defaults to all.
        #[arg(long)]
        window: Option<Window>,
    },
    /// Print token usage and estimated cost per session of one project.
    Sessions {
        /// Project name, as listed by `toktop projects`.
        #[arg(long)]
        project: String,
        /// Print machine-readable JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// Limit report to one time window (5h, 24h, 7d, 30d, all). Defaults to all.
        #[arg(long)]
        window: Option<Window>,
    },
    /// Print quota left (% used, % left, reset time) per harness and window.
    Quota {
        /// Print machine-readable JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Print one line for a tmux status bar: quota left per harness and the 24h cost.
    /// Reads the quota cache and local logs only; never starts claude or agy.
    Status,
    /// Print which model fleet-route would pick for each role and its fallback chain.
    Route {
        /// Print machine-readable JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// List available models per coding subscription with fleet roles, pools and recent usage.
    Models {
        /// Print machine-readable JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// Include all configured OpenCode providers instead of only zai-coding-plan.
        #[arg(long)]
        all: bool,
        /// Force a fresh CLI query even if the 24h cache is still fresh (ignored with --offline).
        #[arg(long)]
        refresh: bool,
        /// Window for recent local usage shown beside each model (5h, 24h, 7d, 30d, all). Defaults to 7d.
        #[arg(long)]
        window: Option<Window>,
    },
    /// Print Agent Orchestrator (`ao`) sessions with agent, plan, model/effort, feature and cost.
    Ao {
        /// Filter to one ao project id.
        #[arg(long)]
        project: Option<String>,
        /// Include terminated ao sessions.
        #[arg(long)]
        include_terminated: bool,
        /// Print machine-readable JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// Limit token/cost attribution to one time window (5h, 24h, 7d, 30d, all). Defaults to all.
        #[arg(long)]
        window: Option<Window>,
    },
    /// Print token usage and estimated cost grouped by working directory, harness, model and subagent.
    Cost {
        /// Print machine-readable JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// Limit report to one time window (5h, 24h, 7d, 30d, all). Defaults to 30d.
        #[arg(long)]
        window: Option<Window>,
        /// Filter to one or more working directories (includes subfolders).
        #[arg(long = "cwd")]
        cwds: Vec<PathBuf>,
    },
}

#[derive(Debug, Serialize)]
pub struct ProjectsReport {
    pub schema_version: u32,
    pub window: Window,
    /// Source status for the window, including per-harness `warnings`.
    pub harnesses: Vec<SourceStatus>,
    pub projects: Vec<ProjectUsage>,
}

#[derive(Debug, Serialize)]
pub struct SessionsReport {
    pub schema_version: u32,
    pub window: Window,
    pub project: String,
    /// Source status for the window, including per-harness `warnings`.
    pub harnesses: Vec<SourceStatus>,
    pub sessions: Vec<SessionUsage>,
}

fn harness_statuses(
    collected: &[sources::CollectedSource],
    window: Window,
    now_ms: i64,
    prices: &Prices,
) -> Vec<SourceStatus> {
    collected
        .iter()
        .map(|src| src.status_for_window_with_prices(window, now_ms, prices))
        .collect()
}

/// Build the per-project report as of `now_ms`; the window defaults to `all`.
pub fn projects_at(
    roots: &Roots,
    window: Option<Window>,
    prices: &Prices,
    now_ms: i64,
) -> ProjectsReport {
    let collected = sources::collect(roots);
    let window = window.unwrap_or(Window::All);
    ProjectsReport {
        schema_version: JSON_SCHEMA_VERSION,
        window,
        harnesses: harness_statuses(&collected, window, now_ms, prices),
        projects: usage_by_project_in_window_with_prices(&collected, window, now_ms, prices),
    }
}

/// Build the per-session report for `project` as of `now_ms`; the window defaults to `all`.
/// Fails when the project has no usage in the window.
pub fn sessions_at(
    roots: &Roots,
    project: &str,
    window: Option<Window>,
    prices: &Prices,
    now_ms: i64,
) -> anyhow::Result<SessionsReport> {
    let collected = sources::collect(roots);
    let window = window.unwrap_or(Window::All);
    let sessions =
        usage_by_session_in_window_with_prices(&collected, window, now_ms, Some(project), prices);
    if sessions.is_empty() {
        anyhow::bail!("project {project:?} not found in window {window}");
    }
    Ok(SessionsReport {
        schema_version: JSON_SCHEMA_VERSION,
        window,
        project: project.to_owned(),
        harnesses: harness_statuses(&collected, window, now_ms, prices),
        sessions,
    })
}

/// Token totals for one time window across all harnesses.
#[derive(Debug, Clone, Serialize)]
pub struct WindowSummary {
    pub window: Window,
    pub totals: UsageTotals,
    /// Per-model totals inside this window, across all harnesses.
    pub usage: Vec<ModelUsage>,
}

#[derive(Debug, Serialize)]
pub struct Summary {
    pub schema_version: u32,
    /// Window that `harnesses` covers: the `--window` value, or `all` when none is given.
    pub window: Window,
    pub harnesses: Vec<SourceStatus>,
    pub windows: Vec<WindowSummary>,
    /// Per-model headroom and routing state from `fleet-models.json` and `fleet-route.json`,
    /// or `None` when `fleet-models.json` could not be read.
    pub headroom: Option<Vec<ModelHeadroomReport>>,
    /// Non-fatal errors encountered while reading fleet configuration or state.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RouteReportSource {
    FleetRoute,
    Estimate,
}

#[derive(Debug, Serialize)]
pub struct RouteReport {
    pub schema_version: u32,
    pub source: RouteReportSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Per-role routing decisions in canonical order, or `None` when `fleet-models.json`
    /// could not be read.
    pub roles: Option<Vec<RoleRouteReport>>,
    /// Non-fatal errors encountered while reading fleet configuration or state.
    pub warnings: Vec<String>,
}

/// Build the route preview report as of `now_ms`.
pub fn route_at(roots: &Roots, now_ms: i64) -> anyhow::Result<RouteReport> {
    let settings = RouteSettings::load(roots)?;
    Ok(route_with_runner(
        roots,
        now_ms,
        &FleetPaths::from_env(roots),
        &SystemRunner,
        settings.timeout,
        false,
    ))
}

pub fn route_with_fleet(roots: &Roots, now_ms: i64, fleet_paths: &FleetPaths) -> RouteReport {
    let collected = sources::collect(roots);
    let preview = RoutePreview::load(fleet_paths, Some(&collected), now_ms);
    route_from_preview(preview)
}

pub fn route_with_runner(
    roots: &Roots,
    now_ms: i64,
    fleet_paths: &FleetPaths,
    runner: &dyn CommandRunner,
    timeout: Duration,
    offline: bool,
) -> RouteReport {
    let collected = sources::collect(roots);
    let preview = RoutePreview::resolve(
        roots,
        fleet_paths,
        Some(&collected),
        now_ms,
        runner,
        timeout,
        offline,
    );
    route_from_preview(preview)
}

fn route_from_preview(preview: RoutePreview) -> RouteReport {
    let source = match preview.source {
        RouteSource::FleetRoute => RouteReportSource::FleetRoute,
        RouteSource::Estimate { .. } | RouteSource::Local => RouteReportSource::Estimate,
    };
    let note = preview.source.estimate_notice();
    let roles = preview.report();
    RouteReport {
        schema_version: JSON_SCHEMA_VERSION,
        source,
        note,
        roles,
        warnings: preview.notices,
    }
}

pub fn summary(roots: &Roots) -> Summary {
    summary_at(roots, None, now_ms())
}

/// Build the report as of `now_ms`, for one window or, with `None`, every window.
pub fn summary_at(roots: &Roots, window: Option<Window>, now_ms: i64) -> Summary {
    summary_with_fleet(roots, window, now_ms, &FleetPaths::from_env(roots))
}

/// Build the report as of `now_ms` using explicit fleet-route paths (for deterministic tests).
pub fn summary_with_fleet(
    roots: &Roots,
    window: Option<Window>,
    now_ms: i64,
    fleet_paths: &FleetPaths,
) -> Summary {
    summary_with_fleet_and_prices(roots, window, now_ms, fleet_paths, &Prices::builtin())
}

/// Build the report as of `now_ms` using explicit fleet-route paths and pricing table.
pub fn summary_with_fleet_and_prices(
    roots: &Roots,
    window: Option<Window>,
    now_ms: i64,
    fleet_paths: &FleetPaths,
    prices: &Prices,
) -> Summary {
    let collected = sources::collect(roots);
    let fleet = Headroom::load(fleet_paths, now_ms);
    let headroom = fleet.report(&collected, window, now_ms);
    let warnings = fleet.notices;
    let report_cache_read = CacheFields::across(&Harness::ALL).read;
    let selected: &[Window] = match &window {
        Some(w) => std::slice::from_ref(w),
        None => &Window::ALL,
    };
    let windows = selected
        .iter()
        .map(|&w| {
            let events: Vec<UsageEvent> = collected
                .iter()
                .flat_map(|src| &src.events)
                .filter(|event| event_in_window(event, w, now_ms))
                .cloned()
                .collect();
            let mut totals = UsageTotals::default();
            events.iter().for_each(|event| totals.add_event(event));
            WindowSummary {
                window: w,
                totals,
                usage: sources::usage_by_model_with_prices(&events, prices, report_cache_read),
            }
        })
        .collect();
    let harness_window = window.unwrap_or(Window::All);
    Summary {
        schema_version: JSON_SCHEMA_VERSION,
        window: harness_window,
        harnesses: harness_statuses(&collected, harness_window, now_ms, prices),
        windows,
        headroom,
        warnings,
    }
}

pub fn run(cli: Cli) -> anyhow::Result<()> {
    let roots = Roots::from_env()?;
    let quota_config = QuotaConfig {
        interval: Duration::from_secs(cli.quota_interval),
        offline: cli.offline,
    };
    match cli.command {
        None => {
            let quota = Refresher::spawn(QuotaEngine::with_default_providers(
                roots.clone(),
                quota_config,
            ));
            crate::tui::run(
                &roots,
                Duration::from_secs(cli.interval),
                Some(&quota),
                cli.offline,
            )
        }
        Some(Command::Quota { json }) => {
            let engine = QuotaEngine::with_default_providers(roots, quota_config);
            let now = now_ms();
            let snapshots = engine.refresh(now);
            let mut out = std::io::stdout().lock();
            if json {
                serde_json::to_writer_pretty(
                    &mut out,
                    &QuotaReport::at(&snapshots, cli.offline, now),
                )?;
                writeln!(out)?;
            } else {
                write_quota_table(&mut out, &snapshots, now)?;
            }
            Ok(())
        }
        Some(Command::Status) => {
            let now = now_ms();
            let (prices, _) = Prices::load_or_builtin(&config_path(&roots));
            let snapshots =
                QuotaEngine::with_default_providers(roots.clone(), quota_config).snapshots(now);
            let cost: f64 = sources::collect(&roots)
                .iter()
                .flat_map(|src| {
                    src.status_for_window_with_prices(Window::H24, now, &prices)
                        .usage
                })
                .filter_map(|m| m.cost_usd)
                .sum();
            writeln!(
                std::io::stdout().lock(),
                "{}",
                crate::status::line_at(&snapshots, cost, now)
            )?;
            Ok(())
        }
        Some(Command::Summary { json, window }) => {
            let (prices, notice) = Prices::load_or_builtin(&config_path(&roots));
            if let Some(notice) = notice {
                eprintln!("warning: {notice}");
            }
            let report = summary_with_fleet_and_prices(
                &roots,
                window,
                now_ms(),
                &FleetPaths::from_env(&roots),
                &prices,
            );
            let mut out = std::io::stdout().lock();
            if json {
                serde_json::to_writer_pretty(&mut out, &report)?;
                writeln!(out)?;
            } else {
                write_table(&mut out, &report, &prices)?;
            }
            Ok(())
        }
        Some(Command::Projects { json, window }) => {
            let (prices, notice) = Prices::load_or_builtin(&config_path(&roots));
            if let Some(notice) = notice {
                eprintln!("warning: {notice}");
            }
            let report = projects_at(&roots, window, &prices, now_ms());
            let mut out = std::io::stdout().lock();
            if json {
                serde_json::to_writer_pretty(&mut out, &report)?;
                writeln!(out)?;
            } else {
                let rows = report
                    .projects
                    .iter()
                    .map(|p| (p.project.as_str(), p.totals, p.cost_usd, &p.unpriced_models));
                write_usage_table(&mut out, "project", rows)?;
                write_warnings(&mut out, &report.harnesses)?;
            }
            Ok(())
        }
        Some(Command::Sessions {
            project,
            json,
            window,
        }) => {
            let (prices, notice) = Prices::load_or_builtin(&config_path(&roots));
            if let Some(notice) = notice {
                eprintln!("warning: {notice}");
            }
            let report = sessions_at(&roots, &project, window, &prices, now_ms())?;
            let mut out = std::io::stdout().lock();
            if json {
                serde_json::to_writer_pretty(&mut out, &report)?;
                writeln!(out)?;
            } else {
                let rows = report
                    .sessions
                    .iter()
                    .map(|s| (s.session.as_str(), s.totals, s.cost_usd, &s.unpriced_models));
                write_usage_table(&mut out, "session", rows)?;
                write_warnings(&mut out, &report.harnesses)?;
            }
            Ok(())
        }
        Some(Command::Route { json }) => {
            let settings = RouteSettings::load(&roots)?;
            let report = route_with_runner(
                &roots,
                now_ms(),
                &FleetPaths::from_env(&roots),
                &SystemRunner,
                settings.timeout,
                cli.offline,
            );
            let mut out = std::io::stdout().lock();
            if json {
                serde_json::to_writer_pretty(&mut out, &report)?;
                writeln!(out)?;
            } else {
                write_route_table(&mut out, &report)?;
            }
            Ok(())
        }
        Some(Command::Models {
            json,
            all,
            refresh,
            window,
        }) => {
            let (prices, notice) = Prices::load_or_builtin(&config_path(&roots));
            if let Some(notice) = notice {
                eprintln!("warning: {notice}");
            }
            let config = ModelsConfig {
                offline: cli.offline,
                refresh,
                all_providers: all,
                window: window.unwrap_or(DEFAULT_USAGE_WINDOW),
                ..ModelsConfig::default()
            };
            let runner = SystemRunner;
            let report = build_models_report(
                &roots,
                &FleetPaths::from_env(&roots),
                &prices,
                config,
                &runner,
                now_ms(),
            );
            let mut out = std::io::stdout().lock();
            if json {
                serde_json::to_writer_pretty(&mut out, &report)?;
                writeln!(out)?;
            } else {
                write_models_table(&mut out, &report)?;
            }
            Ok(())
        }
        Some(Command::Ao {
            project,
            include_terminated,
            json,
            window,
        }) => {
            let (prices, notice) = Prices::load_or_builtin(&config_path(&roots));
            if let Some(notice) = notice {
                eprintln!("warning: {notice}");
            }
            let now = now_ms();
            let config = crate::ao::AoConfig::from_roots(&roots, cli.offline);
            let opts = crate::ao::AoOptions {
                project,
                include_terminated,
                window: window.unwrap_or(Window::All),
            };
            let report = crate::ao::collect_report(
                &roots,
                &FleetPaths::from_env(&roots),
                &prices,
                &config,
                &crate::quota::runner::SystemRunner,
                &opts,
                now,
            );
            let mut out = std::io::stdout().lock();
            if json {
                serde_json::to_writer_pretty(&mut out, &report)?;
                writeln!(out)?;
            } else {
                crate::ao::write_table(&mut out, &report, now)?;
            }
            Ok(())
        }
        Some(Command::Cost { json, window, cwds }) => {
            let (prices, notice) = Prices::load_or_builtin(&config_path(&roots));
            if let Some(notice) = notice {
                eprintln!("warning: {notice}");
            }
            let report = crate::cost::cost_at(&roots, window, &cwds, &prices, now_ms());
            let mut out = std::io::stdout().lock();
            if json {
                serde_json::to_writer_pretty(&mut out, &report)?;
                writeln!(out)?;
            } else {
                crate::cost::write_table(&mut out, &report)?;
            }
            Ok(())
        }
    }
}

fn write_route_table(out: &mut impl Write, report: &RouteReport) -> std::io::Result<()> {
    if let Some(note) = &report.note {
        writeln!(out, "note: {note}")?;
    }
    if let Some(roles) = &report.roles {
        write_route_roles(out, roles)?;
    }
    for warning in &report.warnings {
        writeln!(out, "warning: {warning}")?;
    }
    Ok(())
}

fn write_route_roles(out: &mut impl Write, roles: &[RoleRouteReport]) -> std::io::Result<()> {
    if roles.is_empty() {
        return writeln!(out, "no roles configured in fleet-models.json");
    }
    writeln!(out, "{:<12}  {:<34}  fallback chain", "role", "picked")?;
    for role in roles {
        write_route_role(out, role)?;
    }
    Ok(())
}

fn format_role_pick(role: &RoleRouteReport) -> String {
    match (&role.harness, &role.model, &role.effort) {
        (Some(h), Some(m), Some(e)) => format!("{h} {m} ({e})"),
        (Some(h), Some(m), None) => format!("{h} {m}"),
        _ => "no eligible model".to_owned(),
    }
}

fn format_skipped_label(skipped: &crate::fleet::SkippedCandidateReport) -> String {
    match &skipped.effort {
        Some(effort) => format!("{} {} ({effort})", skipped.harness, skipped.model),
        None => format!("{} {}", skipped.harness, skipped.model),
    }
}

fn write_route_role_warnings(out: &mut impl Write, warnings: &[String]) -> std::io::Result<()> {
    for warning in warnings {
        writeln!(out, "  warning: {warning}")?;
    }
    Ok(())
}

fn write_route_role_skipped(
    out: &mut impl Write,
    skipped: &[crate::fleet::SkippedCandidateReport],
) -> std::io::Result<()> {
    for item in skipped {
        writeln!(
            out,
            "  skipped {}: {}",
            format_skipped_label(item),
            item.reason
        )?;
    }
    Ok(())
}

fn write_route_role(out: &mut impl Write, role: &RoleRouteReport) -> std::io::Result<()> {
    let picked = format_role_pick(role);
    let fallback = if role.fallback.is_empty() {
        "none".to_owned()
    } else {
        role.fallback
            .iter()
            .map(format_route_candidate)
            .collect::<Vec<_>>()
            .join(" -> ")
    };
    writeln!(out, "{:<12}  {:<34}  {fallback}", role.role, picked)?;
    if let Some(balanced) = &role.balanced {
        writeln!(out, "  balanced: {}", balanced.reason)?;
    }
    write_route_role_warnings(out, &role.warnings)?;
    write_route_role_skipped(out, &role.skipped)
}

fn format_route_candidate(cand: &RouteCandidateReport) -> String {
    let base = match &cand.effort {
        Some(effort) => format!("{} {} ({effort})", cand.harness, cand.model),
        None => format!("{} {}", cand.harness, cand.model),
    };
    if cand.eligible {
        base
    } else {
        format!("{base} [exhausted]")
    }
}

/// Table of tokens and estimated cost per project or session (`n/a` = no known price).
fn write_usage_table<'a>(
    out: &mut impl Write,
    label: &str,
    rows: impl Iterator<Item = (&'a str, UsageTotals, Option<f64>, &'a BTreeSet<String>)>,
) -> std::io::Result<()> {
    writeln!(
        out,
        "{label:<LABEL_WIDTH$}  {:>12}  {:>12}  {:>10}",
        "tokens", "output", "est. cost"
    )?;
    let mut unpriced = BTreeSet::new();
    for (name, totals, cost, missing) in rows {
        let cost = cost.map_or_else(|| "n/a".to_string(), format_usd);
        writeln!(
            out,
            "{name:<LABEL_WIDTH$}  {:>12}  {:>12}  {cost:>10}",
            totals.total(),
            totals.output
        )?;
        unpriced.extend(missing.iter().cloned());
    }
    if !unpriced.is_empty() {
        let models: Vec<&str> = unpriced.iter().map(String::as_str).collect();
        writeln!(
            out,
            "note: est. cost excludes models with no known price: {}",
            models.join(", ")
        )?;
    }
    Ok(())
}

fn write_warnings(out: &mut impl Write, harnesses: &[SourceStatus]) -> std::io::Result<()> {
    for h in harnesses.iter().filter(|h| h.warnings > 0) {
        writeln!(
            out,
            "{}: {} malformed or unreadable input warnings",
            h.harness.name(),
            h.warnings
        )?;
    }
    Ok(())
}

const LABEL_WIDTH: usize = 30;
const COLUMNS: [(&str, usize); 7] = [
    ("input", 12),
    ("output", 10),
    ("cache-r", 12),
    ("cache-w", 12),
    ("cache %", 7),
    ("est. cost", 10),
    ("saved", 10),
];

/// One table row: tokens plus estimates. Totals rows sum priced models only.
struct Row {
    totals: UsageTotals,
    fields: CacheFields,
    cost: Option<f64>,
    saved: Option<f64>,
    /// A totals row that leaves out models with no known price.
    excludes_unpriced: bool,
}

impl Row {
    fn model(u: &ModelUsage, fields: CacheFields, prices: &Prices) -> Self {
        let totals = model_totals(u);
        let price = prices.price(&u.model);
        Row {
            totals,
            fields,
            cost: price.map(|p| p.cost_usd(&totals)),
            saved: price.map(|p| saved_usd(&p, &totals)),
            excludes_unpriced: false,
        }
    }

    fn total(
        totals: UsageTotals,
        usage: &[ModelUsage],
        fields: CacheFields,
        prices: &Prices,
    ) -> Self {
        let mut estimate = CostEstimate::default();
        let mut saved = 0.0;
        for u in usage {
            let model = model_totals(u);
            estimate.add(prices, &u.model, &model);
            saved += model_saved_usd(prices, &u.model, &model).unwrap_or(0.0);
        }
        Row {
            totals,
            fields,
            cost: Some(estimate.usd),
            saved: Some(saved),
            excludes_unpriced: !estimate.unpriced.is_empty(),
        }
    }

    /// Cells in [`COLUMNS`] order. Cache cells a harness never reports are `n/a`.
    fn cells(&self) -> [String; 7] {
        let t = &self.totals;
        let na = || "n/a".to_string();
        let reads = self.fields.read;
        [
            t.input.to_string(),
            t.output.to_string(),
            if reads {
                t.cache_read.to_string()
            } else {
                na()
            },
            if self.fields.write {
                t.cache_write.to_string()
            } else {
                na()
            },
            match hit_ratio(t) {
                _ if !reads => na(),
                Some(ratio) => format!("{:.1}%", ratio * 100.0),
                None => "-".to_string(),
            },
            self.cost.map_or_else(na, format_usd),
            match self.saved {
                Some(usd) if reads => format_usd(usd),
                _ => na(),
            },
        ]
    }
}

fn write_row(out: &mut impl Write, label: &str, row: &Row) -> std::io::Result<()> {
    write!(out, "  {label:<0$}", LABEL_WIDTH - 2)?;
    for (cell, (_, width)) in row.cells().iter().zip(COLUMNS) {
        write!(out, "  {cell:>width$}")?;
    }
    if row.excludes_unpriced {
        write!(out, " *")?;
    }
    writeln!(out)
}

pub fn write_table(out: &mut impl Write, report: &Summary, prices: &Prices) -> std::io::Result<()> {
    let mut unpriced = BTreeSet::new();
    let mut cache_na = false;

    write!(out, "{:<LABEL_WIDTH$}", "window")?;
    for (title, width) in COLUMNS {
        write!(out, "  {title:>width$}")?;
    }
    writeln!(out)?;
    let all_harnesses = CacheFields::across(&Harness::ALL);
    for w in &report.windows {
        write_row(
            out,
            w.window.name(),
            &Row::total(w.totals, &w.usage, all_harnesses, prices),
        )?;
        unpriced.extend(
            w.usage
                .iter()
                .filter(|u| prices.price(&u.model).is_none())
                .map(|u| u.model.clone()),
        );
    }
    for h in &report.harnesses {
        let state = match h.status {
            Status::Found => "found",
            Status::NotFound => "not found",
            Status::UnsupportedSchema => "unsupported schema",
        };
        writeln!(out, "{:<12} {}", h.harness.name(), state)?;
        if let Some(hint) = &h.hint {
            writeln!(out, "  hint: {hint}")?;
        }
        let fields = CacheFields::of(h.harness);
        for u in &h.usage {
            if prices.price(&u.model).is_none() {
                unpriced.insert(u.model.clone());
            }
            write_row(out, &u.model, &Row::model(u, fields, prices))?;
        }
        if !h.usage.is_empty() {
            write_row(
                out,
                "total",
                &Row::total(h.totals, &h.usage, fields, prices),
            )?;
            cache_na |= !(fields.read && fields.write);
        }
        if h.warnings > 0 {
            writeln!(
                out,
                "  {} malformed or unreadable input warnings",
                h.warnings
            )?;
        }
    }
    if !unpriced.is_empty() {
        let models: Vec<&str> = unpriced.iter().map(String::as_str).collect();
        writeln!(
            out,
            "note: est. cost and saved are estimates from list prices (built-in, overridden by pricing.toml); n/a = no known price; * = total excludes: {}",
            models.join(", ")
        )?;
    }
    if cache_na {
        writeln!(
            out,
            "note: cache n/a = the harness does not report that field; cache % = cache-r / (input + cache-r)"
        )?;
    }
    Ok(())
}

fn model_totals(u: &ModelUsage) -> UsageTotals {
    UsageTotals {
        input: u.input,
        output: u.output,
        cache_read: u.cache_read,
        cache_write: u.cache_write,
    }
}

fn format_usd(usd: f64) -> String {
    format!("${usd:.2}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opus() -> ModelUsage {
        ModelUsage {
            model: "claude-opus-5-5".to_string(),
            input: 1_000_000,
            output: 0,
            cache_read: 3_000_000,
            cache_write: 0,
            cost_usd: None,
            cache_hit_ratio: None,
        }
    }

    #[test]
    fn harness_without_cache_fields_shows_na_not_zero_percent() {
        let none = CacheFields {
            read: false,
            write: false,
        };
        let cells = Row::model(&opus(), none, &Prices::builtin()).cells();
        assert_eq!(cells[2..], ["n/a", "n/a", "n/a", "$4.60", "n/a"]);
    }

    #[test]
    fn reported_cache_fields_show_ratio_and_savings() {
        let all = CacheFields {
            read: true,
            write: true,
        };
        let cells = Row::model(&opus(), all, &Prices::builtin()).cells();
        assert_eq!(cells[2..], ["3000000", "0", "75.0%", "$4.60", "$11.40"]);
    }
}

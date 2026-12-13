//! Route preview: which candidate `fleet-route` would pick for each role right now, and the
//! ordered fallback chain behind it. Mirrors `dotagents/bin/fleet-route`'s `choose()` logic
//! offline against `fleet-models.json`, `fleet-route.json` and collected output-token usage.

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

use crate::fleet::limits::OutputUsage;
use crate::fleet::models::{FleetModels, HarnessConfig, RoleCandidate, RoleConfig};
use crate::fleet::state::{Mark, RouteState, Until};
use crate::fleet::FleetPaths;
use crate::quota::{CommandOutput, CommandRunner, RunError};
use crate::sources::{CollectedSource, Roots};
use crate::usage::Window;

/// Canonical display order for the core fleet roles; any additional roles in `fleet-models.json`
/// follow in alphabetical order.
pub const PRIMARY_ROLES: &[&str] = &["plan", "implement", "review", "scout"];
pub const FLEET_ROUTE_ENV: &str = "TOKTOP_FLEET_ROUTE";
pub const ESTIMATE_LABEL: &str = "estimate (fleet-route unavailable)";
pub const DEFAULT_ROUTE_TIMEOUT: Duration = Duration::from_secs(15);

/// Windows checked against `harnesses.<h>.limits` in `fleet-route`.
const LIMIT_WINDOWS: [Window; 2] = [Window::H5, Window::D7];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum RouteSource {
    FleetRoute,
    Estimate {
        reason: String,
    },
    #[default]
    Local,
}

impl RouteSource {
    pub fn is_estimate(&self) -> bool {
        matches!(self, Self::Estimate { .. })
    }

    pub fn estimate_notice(&self) -> Option<String> {
        match self {
            Self::Estimate { reason } if !reason.is_empty() => {
                Some(format!("{ESTIMATE_LABEL}: {reason}"))
            }
            Self::Estimate { .. } => Some(ESTIMATE_LABEL.to_owned()),
            Self::FleetRoute | Self::Local => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BalancedRoute {
    pub from_harness: Option<String>,
    pub from_model: Option<String>,
    pub reason: String,
}

/// Routing state of one candidate in a role's ordered chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CandidateStatus {
    /// First eligible candidate; `fleet-route` would pick this one.
    Picked,
    /// Eligible fallback behind the picked candidate.
    Fallback,
    /// Not eligible right now; `reason` explains why.
    Skipped { reason: String },
}

/// One entry in a role's candidate chain after evaluating availability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteCandidate {
    pub harness: String,
    pub model: String,
    /// Effective effort (`fleet-route` strips effort for `copilot`).
    pub effort: Option<String>,
    pub status: CandidateStatus,
}

impl RouteCandidate {
    /// Human-readable label: `harness model` plus `(effort)` when present.
    pub fn label(&self) -> String {
        match &self.effort {
            Some(effort) => format!("{} {} ({effort})", self.harness, self.model),
            None => format!("{} {}", self.harness, self.model),
        }
    }
}

/// Evaluated routing decision and full candidate chain for one role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleRoute {
    pub role: String,
    pub agents: Vec<String>,
    pub candidates: Vec<RouteCandidate>,
    pub balanced: Option<BalancedRoute>,
    pub warnings: Vec<String>,
}

impl RoleRoute {
    /// The candidate `fleet-route` would pick, or `None` when every candidate is skipped.
    pub fn picked(&self) -> Option<&RouteCandidate> {
        self.candidates
            .iter()
            .find(|c| matches!(c.status, CandidateStatus::Picked))
    }

    /// Candidates before the picked one that were skipped (or all skipped candidates if none was picked).
    pub fn skipped_before_pick(&self) -> impl Iterator<Item = &RouteCandidate> {
        let stop = self
            .candidates
            .iter()
            .position(|c| matches!(c.status, CandidateStatus::Picked))
            .unwrap_or(self.candidates.len());
        self.candidates[..stop]
            .iter()
            .filter(|c| matches!(c.status, CandidateStatus::Skipped { .. }))
    }

    /// Eligible candidates bypassed by balancing plus candidates after the picked one in priority order.
    pub fn fallback_chain(&self) -> impl Iterator<Item = &RouteCandidate> {
        let pick_pos = self
            .candidates
            .iter()
            .position(|c| matches!(c.status, CandidateStatus::Picked));
        let (before_pick, after_pick) = match pick_pos {
            Some(idx) => (&self.candidates[..idx], &self.candidates[idx + 1..]),
            None => (&self.candidates[..0], &self.candidates[..0]),
        };
        before_pick
            .iter()
            .filter(|c| matches!(c.status, CandidateStatus::Fallback))
            .chain(after_pick.iter())
    }

    /// `true` when no candidate is eligible for this role.
    pub fn has_no_eligible(&self) -> bool {
        self.picked().is_none()
    }
}

/// Route preview across every role configured in `fleet-models.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoutePreview {
    pub roles: Vec<RoleRoute>,
    pub notices: Vec<String>,
    pub models_loaded: bool,
    pub source: RouteSource,
}

impl RoutePreview {
    /// Read `fleet-models.json` and `fleet-route.json` fresh from disk and evaluate every role
    /// at `now_ms`. When `collected` is `Some`, 5h and 7d output-token usage is also checked
    /// against each harness's calibrated limits.
    pub fn load(paths: &FleetPaths, collected: Option<&[CollectedSource]>, now_ms: i64) -> Self {
        let mut notices = Vec::new();
        let (models, models_loaded) = match FleetModels::load(&paths.models) {
            Ok(m) => (m, true),
            Err(e) => {
                notices.push(format!("{e:#}; no routes to show"));
                (FleetModels::default(), false)
            }
        };
        let load = RouteState::load(&paths.state);
        notices.extend(load.notice);
        let usage_5h = collected.map(|c| OutputUsage::from_collected(c, Window::H5, now_ms));
        let usage_7d = collected.map(|c| OutputUsage::from_collected(c, Window::D7, now_ms));
        let roles = preview_routes(
            &models,
            &load.state,
            usage_5h.as_ref(),
            usage_7d.as_ref(),
            now_ms,
        );
        Self {
            roles,
            notices,
            models_loaded,
            source: RouteSource::Local,
        }
    }

    pub fn resolve(
        roots: &Roots,
        paths: &FleetPaths,
        collected: Option<&[CollectedSource]>,
        now_ms: i64,
        runner: &dyn CommandRunner,
        timeout: Duration,
        offline: bool,
    ) -> Self {
        let models = match FleetModels::load(&paths.models) {
            Ok(m) => m,
            Err(e) => {
                return Self {
                    roles: Vec::new(),
                    notices: vec![format!("{e:#}; no routes to show")],
                    models_loaded: false,
                    source: RouteSource::Local,
                };
            }
        };
        resolve_with_models(
            roots, &models, paths, collected, now_ms, runner, timeout, offline,
        )
    }

    /// Look up one role's evaluated route by name.
    pub fn role(&self, name: &str) -> Option<&RoleRoute> {
        self.roles.iter().find(|r| r.role == name)
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_with_models(
    roots: &Roots,
    models: &FleetModels,
    paths: &FleetPaths,
    collected: Option<&[CollectedSource]>,
    now_ms: i64,
    runner: &dyn CommandRunner,
    timeout: Duration,
    offline: bool,
) -> RoutePreview {
    let role_names = ordered_role_names(models);
    if role_names.is_empty() {
        return RoutePreview {
            roles: Vec::new(),
            notices: Vec::new(),
            models_loaded: true,
            source: RouteSource::FleetRoute,
        };
    }
    let Some(binary) = resolve_fleet_route_binary(
        roots,
        std::env::var_os(FLEET_ROUTE_ENV),
        std::env::var_os("PATH"),
    ) else {
        return fallback_estimate(paths, collected, now_ms, "fleet-route not found");
    };
    let offline_env = offline && std::env::var_os("FLEET_ROUTE_TOKTOP").is_none();
    let env: &[(&str, &str)] = if offline_env {
        &[("FLEET_ROUTE_TOKTOP", "offline")]
    } else {
        &[]
    };
    match pick_all_roles(&binary, models, &role_names, env, runner, timeout) {
        Ok(roles) => RoutePreview {
            roles,
            notices: Vec::new(),
            models_loaded: true,
            source: RouteSource::FleetRoute,
        },
        Err(reason) => fallback_estimate(paths, collected, now_ms, &reason),
    }
}

pub fn resolve_fleet_route_binary(
    roots: &Roots,
    env_override: Option<OsString>,
    path_env: Option<OsString>,
) -> Option<String> {
    if let Some(program) = env_override.filter(|v| !v.is_empty()) {
        return Some(program.to_string_lossy().into_owned());
    }
    if let Some(paths) = path_env {
        if let Some(found) = std::env::split_paths(&paths)
            .map(|dir| dir.join("fleet-route"))
            .find(|candidate| is_executable_file(candidate))
        {
            return Some(found.to_string_lossy().into_owned());
        }
    }
    let fallback = roots.home.join(".aiglobal/bin/fleet-route");
    is_executable_file(&fallback).then(|| fallback.to_string_lossy().into_owned())
}

fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
}

fn fallback_estimate(
    paths: &FleetPaths,
    collected: Option<&[CollectedSource]>,
    now_ms: i64,
    reason: &str,
) -> RoutePreview {
    let mut preview = RoutePreview::load(paths, collected, now_ms);
    preview.source = RouteSource::Estimate {
        reason: reason.to_owned(),
    };
    preview
}

fn ordered_role_names(models: &FleetModels) -> Vec<&str> {
    let mut ordered: Vec<&str> = PRIMARY_ROLES
        .iter()
        .copied()
        .filter(|name| models.roles.contains_key(*name))
        .collect();
    for name in models.roles.keys() {
        if !PRIMARY_ROLES.contains(&name.as_str()) {
            ordered.push(name.as_str());
        }
    }
    ordered
}

#[derive(Debug, Deserialize)]
struct FleetRoutePickJson {
    #[serde(default)]
    available: Option<bool>,
    #[serde(default)]
    harness: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    warnings: Vec<String>,
    #[serde(default)]
    balanced: Option<FleetRouteBalancedJson>,
    #[serde(default)]
    skipped: Vec<FleetRouteSkippedJson>,
}

#[derive(Debug, Deserialize)]
struct FleetRouteBalancedJson {
    #[serde(default)]
    from: Option<FleetRouteBalancedFromJson>,
    reason: String,
}

#[derive(Debug, Deserialize)]
struct FleetRouteBalancedFromJson {
    #[serde(default)]
    harness: Option<String>,
    #[serde(default)]
    model: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FleetRouteSkippedJson {
    harness: String,
    model: String,
    #[serde(default)]
    effort: Option<String>,
    skipped: String,
}

fn pick_all_roles(
    binary: &str,
    models: &FleetModels,
    role_names: &[&str],
    env: &[(&str, &str)],
    runner: &dyn CommandRunner,
    timeout: Duration,
) -> Result<Vec<RoleRoute>, String> {
    let Some((first_name, rest_names)) = role_names.split_first() else {
        return Ok(Vec::new());
    };
    let first = pick_one_role(
        binary,
        first_name,
        &models.roles[*first_name],
        env,
        runner,
        timeout,
    )?;
    if rest_names.is_empty() {
        return Ok(vec![first]);
    }
    let rest_results: Vec<Result<RoleRoute, String>> = std::thread::scope(|scope| {
        let handles: Vec<_> = rest_names
            .iter()
            .map(|&name| {
                let role_cfg = &models.roles[name];
                scope.spawn(move || pick_one_role(binary, name, role_cfg, env, runner, timeout))
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| Err("fleet-route worker panicked".to_owned()))
            })
            .collect()
    });
    let mut routes = Vec::with_capacity(role_names.len());
    routes.push(first);
    for result in rest_results {
        routes.push(result?);
    }
    Ok(routes)
}

fn pick_one_role(
    binary: &str,
    role: &str,
    role_cfg: &RoleConfig,
    env: &[(&str, &str)],
    runner: &dyn CommandRunner,
    timeout: Duration,
) -> Result<RoleRoute, String> {
    let args = ["pick", role, "--json", "--no-sync"];
    let output = runner
        .run_with_env(binary, &args, env, timeout)
        .map_err(format_run_error)?;
    let parsed = parse_pick_output(&output)?;
    Ok(role_route_from_pick(role, role_cfg, parsed))
}

fn format_run_error(err: RunError) -> String {
    match err {
        RunError::NotFound => "fleet-route not found".to_owned(),
        RunError::Timeout(t) => format!("fleet-route timed out after {}s", t.as_secs()),
        RunError::Spawn(msg) => format!("cannot run fleet-route: {msg}"),
    }
}

fn parse_pick_output(output: &CommandOutput) -> Result<FleetRoutePickJson, String> {
    match output.status {
        Some(0) | Some(3) => {}
        Some(code) => {
            let detail = output.stderr.lines().next().unwrap_or("").trim();
            if detail.is_empty() {
                return Err(format!("fleet-route exited with status {code}"));
            }
            return Err(format!("fleet-route exited with status {code}: {detail}"));
        }
        None => return Err("fleet-route was killed by a signal".to_owned()),
    }
    let parsed: FleetRoutePickJson = serde_json::from_str(&output.stdout)
        .map_err(|err| format!("invalid fleet-route JSON: {err}"))?;
    let is_unavailable = parsed.available == Some(false);
    if output.status == Some(0)
        && !is_unavailable
        && (parsed.harness.is_none() || parsed.model.is_none())
    {
        return Err("fleet-route pick JSON missing harness or model".to_owned());
    }
    Ok(parsed)
}

fn role_route_from_pick(role: &str, role_cfg: &RoleConfig, pick: FleetRoutePickJson) -> RoleRoute {
    let balanced = pick.balanced.map(|b| BalancedRoute {
        from_harness: b.from.as_ref().and_then(|f| f.harness.clone()),
        from_model: b.from.as_ref().and_then(|f| f.model.clone()),
        reason: b.reason,
    });
    let unavailable = pick.available == Some(false);
    let candidates = match (unavailable, pick.harness, pick.model) {
        (false, Some(harness), Some(model)) => merge_picked_candidates(
            &role_cfg.candidates,
            harness,
            model,
            pick.effort,
            pick.skipped,
        ),
        _ => pick.skipped.into_iter().map(skipped_candidate).collect(),
    };
    RoleRoute {
        role: role.to_owned(),
        agents: role_cfg.agents.clone(),
        candidates,
        balanced,
        warnings: pick.warnings,
    }
}

fn skipped_candidate(item: FleetRouteSkippedJson) -> RouteCandidate {
    RouteCandidate {
        harness: item.harness,
        model: item.model,
        effort: item.effort,
        status: CandidateStatus::Skipped {
            reason: item.skipped,
        },
    }
}

fn merge_picked_candidates(
    configured: &[RoleCandidate],
    pick_harness: String,
    pick_model: String,
    pick_effort: Option<String>,
    mut remaining_skipped: Vec<FleetRouteSkippedJson>,
) -> Vec<RouteCandidate> {
    let mut matched_pick = false;
    let mut candidates = Vec::with_capacity(configured.len() + 1);
    for cand in configured {
        let eff = effective_effort(cand);
        let is_pick = !matched_pick
            && cand.harness == pick_harness
            && cand.model == pick_model
            && (pick_effort.is_none() || eff == pick_effort);
        if is_pick {
            matched_pick = true;
            candidates.push(RouteCandidate {
                harness: pick_harness.clone(),
                model: pick_model.clone(),
                effort: pick_effort.clone(),
                status: CandidateStatus::Picked,
            });
        } else if let Some(skipped) = take_matching_skipped(&mut remaining_skipped, cand, &eff) {
            candidates.push(skipped_candidate(skipped));
        } else {
            candidates.push(RouteCandidate {
                harness: cand.harness.clone(),
                model: cand.model.clone(),
                effort: eff,
                status: CandidateStatus::Fallback,
            });
        }
    }
    let mut extra_skipped: Vec<RouteCandidate> = remaining_skipped
        .into_iter()
        .map(skipped_candidate)
        .collect();
    if !extra_skipped.is_empty() {
        extra_skipped.append(&mut candidates);
        candidates = extra_skipped;
    }
    if !matched_pick {
        let insert_at = candidates
            .iter()
            .position(|c| !matches!(c.status, CandidateStatus::Skipped { .. }))
            .unwrap_or(candidates.len());
        candidates.insert(
            insert_at,
            RouteCandidate {
                harness: pick_harness,
                model: pick_model,
                effort: pick_effort,
                status: CandidateStatus::Picked,
            },
        );
    }
    candidates
}

fn take_matching_skipped(
    skipped: &mut Vec<FleetRouteSkippedJson>,
    cand: &RoleCandidate,
    eff: &Option<String>,
) -> Option<FleetRouteSkippedJson> {
    let pos = skipped
        .iter()
        .position(|s| s.harness == cand.harness && s.model == cand.model && s.effort == *eff)
        .or_else(|| {
            skipped
                .iter()
                .position(|s| s.harness == cand.harness && s.model == cand.model)
        })?;
    Some(skipped.remove(pos))
}

/// Evaluate every role in `models` against `state` and optional 5h/7d output usage at `now_ms`.
pub fn preview_routes(
    models: &FleetModels,
    state: &RouteState,
    usage_5h: Option<&OutputUsage>,
    usage_7d: Option<&OutputUsage>,
    now_ms: i64,
) -> Vec<RoleRoute> {
    ordered_role_names(models)
        .into_iter()
        .map(|name| {
            let role_cfg = &models.roles[name];
            let mut picked_one = false;
            let candidates = role_cfg
                .candidates
                .iter()
                .map(|cand| {
                    let status = match skip_reason(models, state, cand, usage_5h, usage_7d, now_ms)
                    {
                        Some(reason) => CandidateStatus::Skipped { reason },
                        None if !picked_one => {
                            picked_one = true;
                            CandidateStatus::Picked
                        }
                        None => CandidateStatus::Fallback,
                    };
                    RouteCandidate {
                        harness: cand.harness.clone(),
                        model: cand.model.clone(),
                        effort: effective_effort(cand),
                        status,
                    }
                })
                .collect();
            RoleRoute {
                role: name.to_owned(),
                agents: role_cfg.agents.clone(),
                candidates,
                balanced: None,
                warnings: Vec::new(),
            }
        })
        .collect()
}

fn effective_effort(cand: &RoleCandidate) -> Option<String> {
    if cand.harness == "copilot" {
        None
    } else {
        cand.effort.clone()
    }
}

fn skip_reason(
    models: &FleetModels,
    state: &RouteState,
    cand: &RoleCandidate,
    usage_5h: Option<&OutputUsage>,
    usage_7d: Option<&OutputUsage>,
    now_ms: i64,
) -> Option<String> {
    let Some(harness_cfg) = models.harnesses.get(&cand.harness) else {
        return Some("unknown harness".to_owned());
    };
    if !models.allowed.is_empty() && !models.is_allowed(&cand.harness, &cand.model) {
        return Some("not in allowed".to_owned());
    }

    let mut harness_reasons = Vec::new();
    if let Some(mark) = state
        .marks
        .get(&cand.harness)
        .filter(|m| m.is_active(now_ms))
    {
        harness_reasons.push(describe_mark(mark));
    }
    collect_limit_reasons(
        &cand.harness,
        harness_cfg,
        usage_5h,
        usage_7d,
        &mut harness_reasons,
    );
    if !harness_reasons.is_empty() {
        return Some(harness_reasons.join("; "));
    }

    if let Some(pool) = models.pool_of(&cand.harness, &cand.model) {
        let pool_key = format!("{}:{pool}", cand.harness);
        if let Some(mark) = state.marks.get(&pool_key).filter(|m| m.is_active(now_ms)) {
            return Some(format!("{pool} pool {}", describe_mark(mark)));
        }
    }

    None
}

fn collect_limit_reasons(
    harness: &str,
    cfg: &HarnessConfig,
    usage_5h: Option<&OutputUsage>,
    usage_7d: Option<&OutputUsage>,
    reasons: &mut Vec<String>,
) {
    let threshold = cfg.threshold();
    for window in LIMIT_WINDOWS {
        let usage = match window {
            Window::H5 => usage_5h,
            Window::D7 => usage_7d,
            _ => None,
        };
        let Some(usage) = usage else {
            continue;
        };
        let Some(limit) = cfg.limit(window) else {
            continue;
        };
        let used = usage.harness(harness);
        let ratio = used as f64 / limit as f64;
        if ratio >= threshold {
            let pct = (ratio * 100.0).round() as u64;
            reasons.push(format!("{window} output at {pct}% of its limit"));
        }
    }
}

fn describe_mark(mark: &Mark) -> String {
    let when = match &mark.until {
        Until::Unknown | Until::Missing => match &mark.at {
            Some(at) => format!(
                "reset time unknown, marked {at}; clear with `fleet-route mark <harness> ok` once it works"
            ),
            None => "reset time unknown; clear with `fleet-route mark <harness> ok` once it works"
                .to_owned(),
        },
        Until::At(until) => format!("until {until}"),
    };
    match &mark.reason {
        Some(reason) if !reason.is_empty() => format!("marked exhausted ({when}) ({reason})"),
        _ => format!("marked exhausted ({when})"),
    }
}

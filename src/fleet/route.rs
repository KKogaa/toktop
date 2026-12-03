//! Route preview: which candidate `fleet-route` would pick for each role right now, and the
//! ordered fallback chain behind it. Mirrors `dotagents/bin/fleet-route`'s `choose()` logic
//! offline against `fleet-models.json`, `fleet-route.json` and collected output-token usage.

use crate::fleet::limits::OutputUsage;
use crate::fleet::models::{FleetModels, HarnessConfig, RoleCandidate};
use crate::fleet::state::{Mark, RouteState, Until};
use crate::fleet::FleetPaths;
use crate::sources::CollectedSource;
use crate::usage::Window;

/// Canonical display order for the core fleet roles; any additional roles in `fleet-models.json`
/// follow in alphabetical order.
pub const PRIMARY_ROLES: &[&str] = &["plan", "implement", "review", "scout"];

/// Windows checked against `harnesses.<h>.limits` in `fleet-route`.
const LIMIT_WINDOWS: [Window; 2] = [Window::H5, Window::D7];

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
}

impl RoleRoute {
    /// The candidate `fleet-route` would pick, or `None` when every candidate is skipped.
    pub fn picked(&self) -> Option<&RouteCandidate> {
        self.candidates
            .iter()
            .find(|c| matches!(c.status, CandidateStatus::Picked))
    }

    /// Candidates before the picked one that were skipped (or all candidates if none was picked).
    pub fn skipped_before_pick(&self) -> impl Iterator<Item = &RouteCandidate> {
        let stop = self
            .candidates
            .iter()
            .position(|c| matches!(c.status, CandidateStatus::Picked))
            .unwrap_or(self.candidates.len());
        self.candidates[..stop].iter()
    }

    /// Candidates after the picked one in priority order (empty when no candidate was picked).
    pub fn fallback_chain(&self) -> impl Iterator<Item = &RouteCandidate> {
        let start = self
            .candidates
            .iter()
            .position(|c| matches!(c.status, CandidateStatus::Picked))
            .map_or(self.candidates.len(), |i| i + 1);
        self.candidates[start..].iter()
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
        }
    }

    /// Look up one role's evaluated route by name.
    pub fn role(&self, name: &str) -> Option<&RoleRoute> {
        self.roles.iter().find(|r| r.role == name)
    }
}

/// Evaluate every role in `models` against `state` and optional 5h/7d output usage at `now_ms`.
pub fn preview_routes(
    models: &FleetModels,
    state: &RouteState,
    usage_5h: Option<&OutputUsage>,
    usage_7d: Option<&OutputUsage>,
    now_ms: i64,
) -> Vec<RoleRoute> {
    let mut ordered_names: Vec<&str> = PRIMARY_ROLES
        .iter()
        .copied()
        .filter(|name| models.roles.contains_key(*name))
        .collect();
    for name in models.roles.keys() {
        if !PRIMARY_ROLES.contains(&name.as_str()) {
            ordered_names.push(name.as_str());
        }
    }

    ordered_names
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

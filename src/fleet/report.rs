//! Serializable fleet reports for `toktop summary --json` and `toktop route --json`.

use serde::Serialize;

use super::{
    Availability, CandidateStatus, Headroom, Meter, OutputUsage, RoleRoute, RouteCandidate,
    RoutePreview, Until,
};
use crate::sources::CollectedSource;
use crate::usage::Window;

/// Whether fleet-route will route to a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelState {
    Ok,
    Exhausted,
}

/// Serializable headroom and routing state for one allowed model from `fleet-models.json`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModelHeadroomReport {
    pub harness: String,
    pub model: String,
    pub window: Window,
    pub used: u64,
    pub limit: Option<u64>,
    pub percent: Option<f64>,
    pub warning: bool,
    pub state: ModelState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mark_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marked_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl Headroom {
    /// Build per-model headroom rows for JSON output, or `None` when `fleet-models.json` could
    /// not be read.
    ///
    /// When `window` is `Some(w)`, every model is measured in `w`. When `window` is `None`, each
    /// harness uses its tightest configured limit window (highest `used / limit` ratio, ties broken
    /// by shortest window), falling back to `Window::All` when the harness has no limits.
    pub fn report(
        &self,
        collected: &[CollectedSource],
        window: Option<Window>,
        now_ms: i64,
    ) -> Option<Vec<ModelHeadroomReport>> {
        if !self.models_loaded {
            return None;
        }
        let usages: Vec<(Window, OutputUsage)> = match window {
            Some(w) => vec![(w, OutputUsage::from_collected(collected, w, now_ms))],
            None => Window::ALL
                .iter()
                .map(|&w| (w, OutputUsage::from_collected(collected, w, now_ms)))
                .collect(),
        };

        let entries = self
            .models
            .iter()
            .map(|m| {
                let (w, usage) = match window {
                    Some(_) => (&usages[0].0, &usages[0].1),
                    None => self.pick_window(&m.harness, &usages),
                };
                let used = usage.model(&m.harness, &m.model);
                let meter = self.meter(&m.harness, used, *w);
                let (limit, warning) = match meter {
                    Meter::NoLimit { .. } => (None, false),
                    Meter::Limited { limit, warning, .. } => (Some(limit), warning),
                };
                let percent = meter.ratio().map(|r| r * 100.0);
                let (state, mark_key, marked_at, until, reason) = match &m.availability {
                    Availability::Ok => (ModelState::Ok, None, None, None, None),
                    Availability::Exhausted { key, mark } => {
                        let until = match &mark.until {
                            Until::At(t) => Some(t.clone()),
                            Until::Unknown | Until::Missing => None,
                        };
                        (
                            ModelState::Exhausted,
                            Some(key.clone()),
                            mark.at.clone(),
                            until,
                            mark.reason.clone(),
                        )
                    }
                };
                ModelHeadroomReport {
                    harness: m.harness.clone(),
                    model: m.model.clone(),
                    window: *w,
                    used,
                    limit,
                    percent,
                    warning,
                    state,
                    mark_key,
                    marked_at,
                    until,
                    reason,
                }
            })
            .collect();

        Some(entries)
    }

    fn pick_window<'a>(
        &self,
        harness: &str,
        usages: &'a [(Window, OutputUsage)],
    ) -> (&'a Window, &'a OutputUsage) {
        let mut best: Option<(f64, &'a Window, &'a OutputUsage)> = None;
        for (w, usage) in usages {
            let meter = self.meter(harness, usage.harness(harness), *w);
            if let Some(ratio) = meter.ratio() {
                if best.map_or(true, |(best_ratio, _, _)| ratio > best_ratio) {
                    best = Some((ratio, w, usage));
                }
            }
        }
        best.map(|(_, w, usage)| (w, usage)).unwrap_or_else(|| {
            usages
                .last()
                .map(|(w, u)| (w, u))
                .expect("usages is non-empty")
        })
    }
}

/// One candidate in a role's fallback chain (after the picked candidate).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RouteCandidateReport {
    pub harness: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub eligible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One candidate skipped before the picked candidate (or when no candidate is eligible).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkippedCandidateReport {
    pub harness: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BalancedFromReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BalancedReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<BalancedFromReport>,
    pub reason: String,
}

/// Serializable routing decision and fallback chain for one role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoleRouteReport {
    pub role: String,
    pub agents: Vec<String>,
    pub harness: Option<String>,
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balanced: Option<BalancedReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub fallback: Vec<RouteCandidateReport>,
    pub skipped: Vec<SkippedCandidateReport>,
}

impl RoutePreview {
    /// Build per-role route rows for JSON output, or `None` when `fleet-models.json` could not
    /// be read.
    pub fn report(&self) -> Option<Vec<RoleRouteReport>> {
        if !self.models_loaded {
            return None;
        }
        Some(self.roles.iter().map(RoleRouteReport::from_route).collect())
    }
}

impl RoleRouteReport {
    fn from_route(route: &RoleRoute) -> Self {
        let (harness, model, effort, reason) = match route.picked() {
            Some(picked) => (
                Some(picked.harness.clone()),
                Some(picked.model.clone()),
                picked.effort.clone(),
                None,
            ),
            None => (None, None, None, Some(no_eligible_reason(route))),
        };

        let balanced = route.balanced.as_ref().map(|b| {
            let from =
                (b.from_harness.is_some() || b.from_model.is_some()).then(|| BalancedFromReport {
                    harness: b.from_harness.clone(),
                    model: b.from_model.clone(),
                });
            BalancedReport {
                from,
                reason: b.reason.clone(),
            }
        });

        let fallback = route
            .fallback_chain()
            .map(RouteCandidateReport::from_candidate)
            .collect();

        let skipped = route
            .skipped_before_pick()
            .filter_map(SkippedCandidateReport::from_candidate)
            .collect();

        Self {
            role: route.role.clone(),
            agents: route.agents.clone(),
            harness,
            model,
            effort,
            reason,
            balanced,
            warnings: route.warnings.clone(),
            fallback,
            skipped,
        }
    }
}

impl RouteCandidateReport {
    fn from_candidate(cand: &RouteCandidate) -> Self {
        let (eligible, reason) = match &cand.status {
            CandidateStatus::Picked | CandidateStatus::Fallback => (true, None),
            CandidateStatus::Skipped { reason } => (false, Some(reason.clone())),
        };
        Self {
            harness: cand.harness.clone(),
            model: cand.model.clone(),
            effort: cand.effort.clone(),
            eligible,
            reason,
        }
    }
}

impl SkippedCandidateReport {
    fn from_candidate(cand: &RouteCandidate) -> Option<Self> {
        let CandidateStatus::Skipped { reason } = &cand.status else {
            return None;
        };
        Some(Self {
            harness: cand.harness.clone(),
            model: cand.model.clone(),
            effort: cand.effort.clone(),
            reason: reason.clone(),
        })
    }
}

fn no_eligible_reason(route: &RoleRoute) -> String {
    if route.candidates.is_empty() {
        return "no candidates configured".to_owned();
    }
    let details: Vec<String> = route
        .candidates
        .iter()
        .map(|c| match &c.status {
            CandidateStatus::Skipped { reason } => format!("{}: {reason}", c.label()),
            _ => c.label(),
        })
        .collect();
    format!("no eligible model: {}", details.join("; "))
}

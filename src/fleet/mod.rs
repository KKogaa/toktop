//! fleet-route integration: which models the router considers exhausted and how close each
//! harness is to its limits (ADR 0003).
//! Read-only: changes go through `fleet-route mark`, never through toktop.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

pub mod limits;
pub mod mark;
pub mod models;
pub mod report;
pub mod route;
mod route_config;
pub mod state;

pub use limits::{Calibration, Meter, OutputUsage, DRIFT_THRESHOLD_PCT};
pub use mark::{MarkCommand, MarkError, MarkRunner, MarkState, SystemMarkRunner};
pub use models::{
    FleetModels, HarnessConfig, RoleCandidate, RoleConfig, WindowLimit, DEFAULT_THRESHOLD,
};
pub use report::{
    BalancedFromReport, BalancedReport, ModelHeadroomReport, ModelState, RoleRouteReport,
    RouteCandidateReport, SkippedCandidateReport,
};
pub use route::{
    resolve_fleet_route_binary, BalancedRoute, CandidateStatus, RoleRoute, RouteCandidate,
    RoutePreview, RouteSource, ESTIMATE_LABEL, FLEET_ROUTE_ENV, PRIMARY_ROLES,
};
pub(crate) use route_config::resolve_config_path;
pub use route_config::RouteSettings;
pub use state::{Mark, RouteState, Until};

use crate::sources::Roots;
use crate::usage::Window;

/// Where fleet-route's two files live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FleetPaths {
    pub models: PathBuf,
    pub state: PathBuf,
}

impl FleetPaths {
    /// Resolve from the process environment (`$TOKTOP_FLEET_MODELS`, `$XDG_STATE_HOME`).
    pub fn from_env(roots: &Roots) -> Self {
        Self::resolve(
            roots,
            std::env::var_os("TOKTOP_FLEET_MODELS"),
            std::env::var_os("XDG_STATE_HOME"),
        )
    }

    /// Resolve against `roots.home`, with explicit overrides for the two env variables.
    pub fn resolve(
        roots: &Roots,
        fleet_models: Option<OsString>,
        xdg_state_home: Option<OsString>,
    ) -> Self {
        let non_empty = |v: Option<OsString>| v.filter(|v| !v.is_empty()).map(PathBuf::from);
        let models = non_empty(fleet_models)
            .unwrap_or_else(|| roots.home.join(".aiglobal/fleet-models.json"));
        let state = non_empty(xdg_state_home)
            .unwrap_or_else(|| roots.home.join(".local/state"))
            .join("dotagents/fleet-route.json");
        Self { models, state }
    }
}

/// Whether fleet-route will route to a model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    Ok,
    /// Blocked by the active mark stored under `key` (`opencode` or `agy:gemini`).
    Exhausted {
        key: String,
        mark: Mark,
    },
}

/// One allowed model (as written in fleet-models.json, possibly a glob) and its state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelHeadroom {
    pub harness: String,
    pub model: String,
    pub availability: Availability,
}

/// Everything the headroom view shows, read fresh from disk.
#[derive(Debug, Clone, Default)]
pub struct Headroom {
    pub models: Vec<ModelHeadroom>,
    /// Per-harness limits and threshold from fleet-models.json.
    pub harnesses: BTreeMap<String, HarnessConfig>,
    /// One-line problems reading either file.
    pub notices: Vec<String>,
    /// `true` when `fleet-models.json` was read and parsed; `false` when it was missing or invalid.
    pub models_loaded: bool,
}

impl Headroom {
    /// Read both files and work out each allowed model's state at `now_ms`.
    pub fn load(paths: &FleetPaths, now_ms: i64) -> Self {
        let mut notices = Vec::new();
        let (models, models_loaded) = match FleetModels::load(&paths.models) {
            Ok(m) => (m, true),
            Err(e) => {
                notices.push(format!("{e:#}; no models to show"));
                (FleetModels::default(), false)
            }
        };
        let load = RouteState::load(&paths.state);
        notices.extend(load.notice);
        Self {
            models: headroom(&models, &load.state, now_ms),
            harnesses: models.harnesses,
            notices,
            models_loaded,
        }
    }

    /// `used` output tokens on `harness` against its limit for `window`.
    pub fn meter(&self, harness: &str, used: u64, window: Window) -> Meter {
        let config = self.harnesses.get(harness);
        Meter::new(
            used,
            config.and_then(|c| c.limit(window)),
            config.map_or(DEFAULT_THRESHOLD, HarnessConfig::threshold),
        )
    }

    /// `measured` output tokens on `harness`/`model` against its calibration for `window`.
    pub fn calibration(
        &self,
        harness: &str,
        model: &str,
        measured: u64,
        window: Window,
    ) -> Calibration {
        let calibrated = self
            .harnesses
            .get(harness)
            .and_then(|c| c.calibration(model, window));
        Calibration::new(measured, calibrated)
    }

    /// The `fleet-route mark` command that flips `model` between exhausted and ok.
    /// Clearing an active mark targets the exact mark key blocking `model`; marking an ok model
    /// exhausted targets `<harness>:<pool>` when it belongs to a pool, otherwise `<harness>`.
    pub fn toggle_command(&self, model: &ModelHeadroom) -> MarkCommand {
        match &model.availability {
            Availability::Exhausted { key, .. } => MarkCommand {
                target: key.clone(),
                state: MarkState::Ok,
            },
            Availability::Ok => {
                let target = self
                    .harnesses
                    .get(&model.harness)
                    .and_then(|h| h.pool_of(&model.model))
                    .map_or_else(
                        || model.harness.clone(),
                        |pool| format!("{}:{pool}", model.harness),
                    );
                MarkCommand {
                    target,
                    state: MarkState::Exhausted,
                }
            }
        }
    }
}

/// Each allowed model's availability. A harness mark covers all its models; a pool mark
/// covers only the models in that pool. The harness mark wins when both are active.
pub fn headroom(models: &FleetModels, state: &RouteState, now_ms: i64) -> Vec<ModelHeadroom> {
    let active = |key: &str| {
        state
            .marks
            .get(key)
            .filter(|m| m.is_active(now_ms))
            .map(|m| Availability::Exhausted {
                key: key.to_owned(),
                mark: m.clone(),
            })
    };
    models
        .allowed
        .iter()
        .flat_map(|(harness, globs)| globs.iter().map(move |model| (harness, model)))
        .map(|(harness, model)| {
            let availability = active(harness)
                .or_else(|| {
                    let pool = models.pool_of(harness, model)?;
                    active(&format!("{harness}:{pool}"))
                })
                .unwrap_or(Availability::Ok);
            ModelHeadroom {
                harness: harness.clone(),
                model: model.clone(),
                availability,
            }
        })
        .collect()
}

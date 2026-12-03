//! Usage against fleet-models.json limits: output tokens per harness and model in a window.

use std::collections::BTreeMap;

use super::models::glob_match;
use crate::sources::CollectedSource;
use crate::usage::{event_in_window, Window};

/// Percent difference above which measured vs calibrated usage is flagged as drift.
pub const DRIFT_THRESHOLD_PCT: u64 = 20;

/// Comparison of toktop's measured output tokens against fleet-route's calibration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Calibration {
    Uncalibrated {
        measured: u64,
    },
    Calibrated {
        measured: u64,
        calibrated: u64,
        diff_pct: f64,
        drift: bool,
    },
}

impl Calibration {
    pub fn new(measured: u64, calibrated: Option<u64>) -> Self {
        match calibrated.filter(|&c| c > 0) {
            None => Calibration::Uncalibrated { measured },
            Some(calibrated) => {
                let diff_pct = (measured as f64 - calibrated as f64) / calibrated as f64 * 100.0;
                let drift = u128::from(measured.abs_diff(calibrated)) * 100
                    > u128::from(calibrated) * u128::from(DRIFT_THRESHOLD_PCT);
                Calibration::Calibrated {
                    measured,
                    calibrated,
                    diff_pct,
                    drift,
                }
            }
        }
    }
}

/// Usage in one window, measured against a limit when one is defined.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Meter {
    NoLimit {
        used: u64,
    },
    Limited {
        used: u64,
        limit: u64,
        warning: bool,
    },
}

impl Meter {
    /// A warning when `used` reaches `threshold` of `limit`, as fleet-route decides it.
    pub fn new(used: u64, limit: Option<u64>, threshold: f64) -> Self {
        match limit.filter(|&l| l > 0) {
            None => Meter::NoLimit { used },
            Some(limit) => Meter::Limited {
                used,
                limit,
                warning: used as f64 >= threshold * limit as f64,
            },
        }
    }

    pub fn used(&self) -> u64 {
        match *self {
            Meter::NoLimit { used } | Meter::Limited { used, .. } => used,
        }
    }

    /// `used / limit`, uncapped, or `None` without a limit.
    pub fn ratio(&self) -> Option<f64> {
        match *self {
            Meter::NoLimit { .. } => None,
            Meter::Limited { used, limit, .. } => Some(used as f64 / limit as f64),
        }
    }
}

/// Output tokens per harness name and concrete model id, for one window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutputUsage(BTreeMap<String, BTreeMap<String, u64>>);

impl OutputUsage {
    pub fn from_collected(collected: &[CollectedSource], window: Window, now_ms: i64) -> Self {
        let mut by_harness: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
        for source in collected {
            let models = by_harness
                .entry(source.harness.name().to_owned())
                .or_default();
            for event in source
                .events
                .iter()
                .filter(|e| event_in_window(e, window, now_ms))
            {
                *models.entry(event.model.clone()).or_default() += event.output;
            }
        }
        Self(by_harness)
    }

    /// Output of every model id on `harness` that matches `pattern`: a fleet-route glob, or a
    /// short alias (no `*` or `-`) matching a whole segment of the id (`opus` matches
    /// `claude-opus-5-5`, `flash` matches `gemini-3-flash`).
    pub fn model(&self, harness: &str, pattern: &str) -> u64 {
        let alias = !pattern.contains(['*', '-']);
        self.0.get(harness).map_or(0, |models| {
            models
                .iter()
                .filter(|(id, _)| {
                    glob_match(pattern, id)
                        || (alias && id.split(['-', '/']).any(|part| part == pattern))
                })
                .map(|(_, n)| n)
                .sum()
        })
    }

    /// Output of every model on `harness`: what its shared cap counts.
    pub fn harness(&self, harness: &str) -> u64 {
        self.0
            .get(harness)
            .map_or(0, |models| models.values().sum())
    }
}

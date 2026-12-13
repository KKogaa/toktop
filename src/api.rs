//! Stable, data-only library API for crates that embed toktop's numbers.
//!
//! Nothing here depends on clap, ratatui or crossterm, so it builds with
//! `default-features = false`. The `toktop` CLI uses these same functions, so the data matches
//! `toktop quota --json` and `toktop cost --json`.
//!
//! Stability: fields of the returned types, both the `--json` documents and the quota snapshots,
//! are only removed, renamed or repurposed together with [`JSON_SCHEMA_VERSION`]; new optional
//! fields may be added, so read these types rather than building or exhaustively matching them.
//!
//! ```no_run
//! use toktop::api::{self, QuotaConfig, Roots};
//!
//! let roots = Roots::from_env()?;
//! let now = api::now_ms();
//! let snapshots = api::quota_cached(&roots, QuotaConfig::default(), now);
//! for (snap, w) in snapshots.iter().flat_map(|s| s.windows.iter().map(move |w| (s, w))) {
//!     let pace = w.pace_at(now);
//!     println!("{:?} {} {}: {:?}% used, pace {:?}", snap.harness, snap.group, w.window.label(), w.used_pct, pace.pace);
//! }
//! # Ok::<(), anyhow::Error>(())
//! ```

use std::path::PathBuf;

use crate::pricing::{config_path, Prices};
use crate::quota::QuotaEngine;

pub use crate::cost::{CostEntry, CostReport, DEFAULT_WINDOW as DEFAULT_COST_WINDOW};
pub use crate::quota::{
    QuotaConfig, QuotaReport, QuotaRow, QuotaSnapshot, QuotaWindow, WindowPace, WindowQuota,
    FETCH_TIMEOUT,
};
pub use crate::sources::{Harness, Roots};
pub use crate::usage::{now_ms, Window};
pub use crate::JSON_SCHEMA_VERSION;

/// Quota snapshots from local vendor files and toktop's cache. Never spawns a process.
pub fn quota_cached(roots: &Roots, config: QuotaConfig, now_ms: i64) -> Vec<QuotaSnapshot> {
    QuotaEngine::with_default_providers(roots.clone(), config).snapshots(now_ms)
}

/// Fetch the quotas that are due, then return the current snapshots.
///
/// May spawn the vendor CLIs (`claude`, `agy`, `zai-usage`) and the Copilot fetch, each killed
/// after [`FETCH_TIMEOUT`]; results are cached and fetched at most once per `config.interval`.
/// With `config.offline` it never spawns and behaves like [`quota_cached`] plus cache upkeep.
/// Blocks, so call it off the UI thread.
pub fn quota_refresh(roots: &Roots, config: QuotaConfig, now_ms: i64) -> Vec<QuotaSnapshot> {
    QuotaEngine::with_default_providers(roots.clone(), config).refresh(now_ms)
}

/// The `toktop quota --json` document: one flat row per harness, group and window.
pub fn quota_report(snapshots: &[QuotaSnapshot], offline: bool, now_ms: i64) -> QuotaReport {
    QuotaReport::at(snapshots, offline, now_ms)
}

/// The `toktop cost --json` document: usage and estimated cost per cwd, harness, model and
/// subagent in `window` (default [`DEFAULT_COST_WINDOW`]).
///
/// `cwds` keeps only those directories and their subfolders; empty keeps every cwd. Prices come
/// from the user's `pricing.toml` when it parses, else the built-in table; the second value is
/// the warning to show in that case.
pub fn cost(
    roots: &Roots,
    window: Option<Window>,
    cwds: &[PathBuf],
    now_ms: i64,
) -> (CostReport, Option<String>) {
    let (prices, notice) = Prices::load_or_builtin(&config_path(roots));
    (
        crate::cost::cost_at(roots, window, cwds, &prices, now_ms),
        notice,
    )
}

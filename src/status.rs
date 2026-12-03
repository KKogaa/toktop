//! `toktop status`: one plain-text line for a tmux status bar. Reads the quota cache and local
//! logs only; it never starts `claude` or `agy` (ADR 0004, rule 1) and never prints escape codes.

use crate::fleet::DEFAULT_THRESHOLD;
use crate::quota::QuotaSnapshot;
use crate::sources::Harness;

const SEPARATOR: &str = " · ";

fn label(harness: Harness) -> &'static str {
    match harness {
        Harness::ClaudeCode => "claude",
        Harness::Agy => "agy",
        Harness::Opencode => "opencode",
    }
}

/// `71%`, with `!` from the warning threshold and `!!` when exhausted. A stale snapshot is
/// prefixed with `~` so an old number is never read as current.
fn entry(name: &str, left: f64, stale: bool) -> String {
    let used = 100.0 - left;
    let mark = if used >= 100.0 {
        " !!"
    } else if used >= DEFAULT_THRESHOLD * 100.0 {
        " !"
    } else {
        ""
    };
    let approx = if stale { "~" } else { "" };
    format!("{name} {approx}{left:.0}%{mark}")
}

/// Tightest known window of one snapshot, as % left.
fn tightest_left(snap: &QuotaSnapshot) -> Option<f64> {
    snap.windows
        .iter()
        .filter(|w| !w.disabled)
        .filter_map(|w| w.left_pct())
        .map(|left| left.clamp(0.0, 100.0))
        .min_by(f64::total_cmp)
}

/// Quota part: one entry per harness (per group when a harness reports several), unknown ones
/// left out, or `quota: n/a` when nothing is known.
pub fn quota_part(snapshots: &[QuotaSnapshot]) -> String {
    let entries: Vec<String> = snapshots
        .iter()
        .filter_map(|snap| {
            let left = tightest_left(snap)?;
            let siblings = snapshots
                .iter()
                .filter(|s| s.harness == snap.harness)
                .count();
            let name = if siblings > 1 {
                format!("{}/{}", label(snap.harness), snap.group)
            } else {
                label(snap.harness).to_owned()
            };
            Some(entry(&name, left, snap.stale))
        })
        .collect();
    if entries.is_empty() {
        "quota: n/a".to_owned()
    } else {
        entries.join(SEPARATOR)
    }
}

/// The whole line, without a trailing newline.
pub fn line(snapshots: &[QuotaSnapshot], cost_24h_usd: f64) -> String {
    format!("{}{SEPARATOR}${cost_24h_usd:.2}", quota_part(snapshots))
}

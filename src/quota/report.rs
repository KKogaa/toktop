//! `toktop quota` output: a JSON report and a short text table.

use std::io::Write;

use chrono::{DateTime, Local, TimeZone};
use serde::Serialize;

use super::{QuotaSnapshot, QuotaWindow};
use crate::sources::Harness;
use crate::JSON_SCHEMA_VERSION;

/// One entry per harness, group and window.
#[derive(Debug, Serialize)]
pub struct QuotaRow {
    pub harness: Harness,
    pub group: String,
    pub window: QuotaWindow,
    pub used_pct: Option<f64>,
    pub left_pct: Option<f64>,
    /// RFC3339, UTC.
    pub resets_at: Option<String>,
    /// RFC3339, UTC.
    pub fetched_at: Option<String>,
    pub window_seconds: Option<u64>,
    pub elapsed_pct: Option<f64>,
    pub pace: Option<f64>,
    pub disabled: bool,
    pub stale: bool,
    pub error: Option<String>,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entitlement: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overage_permitted: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct QuotaReport {
    pub schema_version: u32,
    pub offline: bool,
    pub quotas: Vec<QuotaRow>,
}

fn rfc3339(ms: Option<i64>) -> Option<String> {
    DateTime::from_timestamp_millis(ms?)
        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

impl QuotaReport {
    pub fn new(snapshots: &[QuotaSnapshot], offline: bool) -> Self {
        Self::at(snapshots, offline, crate::usage::now_ms())
    }

    pub fn at(snapshots: &[QuotaSnapshot], offline: bool, now_ms: i64) -> Self {
        let quotas = snapshots
            .iter()
            .flat_map(|snap| {
                snap.windows.iter().map(|w| {
                    let timing = w.pace_at(now_ms);
                    QuotaRow {
                        harness: snap.harness,
                        group: snap.group.clone(),
                        window: w.window,
                        used_pct: w.used_pct,
                        left_pct: w.left_pct(),
                        resets_at: rfc3339(w.resets_at_ms),
                        fetched_at: rfc3339(snap.fetched_at_ms),
                        window_seconds: timing.window_seconds,
                        elapsed_pct: timing.elapsed_pct,
                        pace: timing.pace,
                        disabled: w.disabled,
                        stale: snap.stale,
                        error: snap.error.clone(),
                        source: snap.source.clone(),
                        plan: snap.plan.clone(),
                        entitlement: w.entitlement,
                        remaining: w.remaining,
                        overage_permitted: w.overage_permitted,
                    }
                })
            })
            .collect();
        Self {
            schema_version: JSON_SCHEMA_VERSION,
            offline,
            quotas,
        }
    }
}

fn harness_label(harness: Harness) -> &'static str {
    match harness {
        Harness::ClaudeCode => "Claude Code",
        Harness::Agy => "agy",
        Harness::Opencode => "OpenCode",
        Harness::Copilot => "GitHub Copilot",
    }
}

fn local(ms: i64) -> Option<DateTime<Local>> {
    Local.timestamp_millis_opt(ms).single()
}

fn clock(ms: i64, now_ms: i64) -> String {
    match (local(ms), local(now_ms)) {
        (Some(t), Some(now)) if t.date_naive() == now.date_naive() => t.format("%H:%M").to_string(),
        (Some(t), _) => t.format("%a %d %b %H:%M").to_string(),
        _ => "?".to_owned(),
    }
}

fn span(ms: i64) -> String {
    let mins = (ms.max(0) + 59_999) / 60_000;
    match (mins / 1440, mins / 60 % 24, mins % 60) {
        (0, 0, m) => format!("{m}m"),
        (0, h, m) => format!("{h}h {m:02}m"),
        (d, h, _) => format!("{d}d {h}h"),
    }
}

fn pct(value: Option<f64>) -> String {
    value.map_or_else(|| "?".to_owned(), |v| format!("{v:.0}%"))
}

/// OpenCode has no percentage: a window is either exhausted until a time or has no data.
fn rate_limit_state(w: &super::WindowQuota, now_ms: i64) -> String {
    match w
        .resets_at_ms
        .filter(|t| w.used_pct.is_some() && *t > now_ms)
    {
        Some(t) => format!(
            "exhausted until {} (in {})",
            clock(t, now_ms),
            span(t - now_ms)
        ),
        None => "no quota data".to_owned(),
    }
}

fn format_pace_note(w: &super::WindowQuota, now_ms: i64) -> String {
    if w.disabled || w.used_pct.is_none() || !w.resets_at_ms.is_some_and(|t| t > now_ms) {
        return String::new();
    }
    let timing = w.pace_at(now_ms);
    match (timing.elapsed_pct, timing.pace) {
        (Some(elapsed), Some(pace)) => {
            format!(" · {elapsed:.0}% of window gone, pace {pace:.2}")
        }
        (Some(elapsed), None) => format!(" · {elapsed:.0}% of window gone"),
        _ => String::new(),
    }
}

fn format_header(snap: &QuotaSnapshot) -> String {
    match &snap.plan {
        Some(plan) => format!("{} ({plan})  {}", harness_label(snap.harness), snap.group),
        None => format!("{} ({})", harness_label(snap.harness), snap.group),
    }
}

fn format_counts(w: &super::WindowQuota) -> String {
    match (w.remaining, w.entitlement) {
        (Some(rem), Some(ent)) => format!(" ({rem}/{ent})"),
        _ => String::new(),
    }
}

fn window_state(w: &super::WindowQuota) -> &'static str {
    match (w.disabled, w.used_pct, w.resets_at_ms) {
        (true, _, _) => "  disabled",
        (false, Some(_), None) => "  no reset time",
        _ => "",
    }
}

fn format_resets(resets_at_ms: Option<i64>, now_ms: i64) -> String {
    resets_at_ms.map_or_else(String::new, |t| {
        let when = if t > now_ms {
            format!("in {}", span(t - now_ms))
        } else {
            "passed".to_owned()
        };
        format!("  resets {} ({when})", clock(t, now_ms))
    })
}

fn write_window(
    out: &mut impl Write,
    snap: &QuotaSnapshot,
    w: &super::WindowQuota,
    now_ms: i64,
) -> std::io::Result<()> {
    if snap.source == super::opencode::SOURCE {
        return writeln!(
            out,
            "  {:<7}{}",
            w.window.label(),
            rate_limit_state(w, now_ms)
        );
    }
    let counts = format_counts(w);
    let resets = format_resets(w.resets_at_ms, now_ms);
    let pace_note = format_pace_note(w, now_ms);
    let state = window_state(w);
    writeln!(
        out,
        "  {:<7}{:>5} used {:>5} left{counts}{resets}{pace_note}{state}",
        w.window.label(),
        pct(w.used_pct),
        pct(w.left_pct()),
    )
}

fn write_snapshot(out: &mut impl Write, snap: &QuotaSnapshot, now_ms: i64) -> std::io::Result<()> {
    let as_of = snap.fetched_at_ms.map_or_else(
        || "never fetched".to_owned(),
        |t| format!("as of {} ({} ago)", clock(t, now_ms), span(now_ms - t)),
    );
    let stale = if snap.stale { "  STALE" } else { "" };
    writeln!(out, "{}  {as_of}{stale}", format_header(snap))?;
    if snap.windows.is_empty() && snap.error.is_none() {
        writeln!(out, "  unlimited")?;
    }
    for w in &snap.windows {
        write_window(out, snap, w, now_ms)?;
    }
    if let Some(err) = &snap.error {
        writeln!(out, "  ! {err}")?;
    }
    Ok(())
}

/// Text table: one block per harness and group, one line per window, times in local time.
pub fn write_table(
    out: &mut impl Write,
    snapshots: &[QuotaSnapshot],
    now_ms: i64,
) -> std::io::Result<()> {
    for snap in snapshots {
        write_snapshot(out, snap, now_ms)?;
    }
    Ok(())
}

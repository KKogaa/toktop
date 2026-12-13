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

/// Text table: one block per harness and group, one line per window, times in local time.
pub fn write_table(
    out: &mut impl Write,
    snapshots: &[QuotaSnapshot],
    now_ms: i64,
) -> std::io::Result<()> {
    for snap in snapshots {
        let as_of = snap.fetched_at_ms.map_or_else(
            || "never fetched".to_owned(),
            |t| format!("as of {} ({} ago)", clock(t, now_ms), span(now_ms - t)),
        );
        let stale = if snap.stale { "  STALE" } else { "" };
        writeln!(
            out,
            "{} ({})  {as_of}{stale}",
            harness_label(snap.harness),
            snap.group
        )?;
        for w in &snap.windows {
            if snap.source == super::opencode::SOURCE {
                writeln!(
                    out,
                    "  {:<7}{}",
                    w.window.label(),
                    rate_limit_state(w, now_ms)
                )?;
                continue;
            }
            let state = match (w.disabled, w.used_pct, w.resets_at_ms) {
                (true, _, _) => "  disabled",
                (false, Some(_), None) => "  no reset time",
                _ => "",
            };
            let resets = w.resets_at_ms.map_or_else(String::new, |t| {
                let when = if t > now_ms {
                    format!("in {}", span(t - now_ms))
                } else {
                    "passed".to_owned()
                };
                format!("  resets {} ({when})", clock(t, now_ms))
            });
            let pace_note = format_pace_note(w, now_ms);
            writeln!(
                out,
                "  {:<7}{:>5} used {:>5} left{resets}{pace_note}{state}",
                w.window.label(),
                pct(w.used_pct),
                pct(w.left_pct()),
            )?;
        }
        if let Some(err) = &snap.error {
            writeln!(out, "  ! {err}")?;
        }
    }
    Ok(())
}

//! Home: the quota cockpit. One gauge row per harness, group and quota window, a cost/cache
//! strip for the selected time window, and the route pick per role.

use chrono::{FixedOffset, TimeZone};
use ratatui::prelude::*;
use ratatui::widgets::{Paragraph, Wrap};

use super::chrome::{self, Key};
use super::exhausted::ExhaustedState;
use super::overview;
use super::theme::{self, Tone};
use super::widgets::{gauge_line, pace_display_width, GaugeRow};
use crate::cache::{hit_ratio, CacheFields};
use crate::fleet::{RoutePreview, DEFAULT_THRESHOLD, PRIMARY_ROLES};
use crate::pricing::{config_path, CostEstimate, Prices};
use crate::quota::{QuotaSnapshot, QuotaWindow, WindowQuota};
use crate::sources::{CollectedSource, Harness, Roots, Status};
use crate::usage::{UsageTotals, Window};

const MAX_LABEL: usize = 16;
const GAP: &str = "  ";

/// Everything the home view reads, so tests can render it without a terminal loop.
pub struct HomeInput<'a> {
    pub window: Window,
    pub quota: &'a [QuotaSnapshot],
    pub offline: bool,
    pub collected: Option<&'a [CollectedSource]>,
    pub route: Option<&'a RoutePreview>,
    pub roots: &'a Roots,
    pub now_ms: i64,
    /// Offset of the local time zone from UTC, for `as of HH:MM`.
    pub utc_offset_secs: i32,
    /// 0%-left suggestion, its confirmation prompt and the last `fleet-route mark` result.
    pub exhausted: &'a ExhaustedState,
    /// Highlighted gauge row; Enter opens its harness in the models view.
    pub selected: usize,
}

/// Footer keys; the least useful go first when the terminal narrows.
fn keys() -> Vec<Key> {
    let mut keys = vec![Key::new("j/k", "select", 2), Key::new("Enter", "models", 2)];
    keys.extend(super::keymap_keys());
    keys
}

/// Number of gauge rows: one per quota window of every snapshot.
pub fn gauge_count(quota: &[QuotaSnapshot]) -> usize {
    quota.iter().map(|s| s.windows.len()).sum()
}

/// The harness whose gauge row is number `index`.
pub fn harness_at(quota: &[QuotaSnapshot], index: usize) -> Option<Harness> {
    quota
        .iter()
        .flat_map(|s| s.windows.iter().map(move |_| s.harness))
        .nth(index)
}

/// Quota state of one window: warn from the default threshold, exhausted at 100% used.
pub fn window_tone(w: &WindowQuota) -> Tone {
    match w.used_pct {
        None => Tone::Muted,
        Some(used) if used >= 100.0 => Tone::Exhausted,
        Some(used) if used >= DEFAULT_THRESHOLD * 100.0 => Tone::Warn,
        Some(_) => Tone::Ok,
    }
}

/// `2h13m`, `3d4h`, `41m`; whole minutes, rounded up.
pub fn format_span(ms: i64) -> String {
    let mins = (ms.max(0) + 59_999) / 60_000;
    match (mins / 1440, mins / 60 % 24, mins % 60) {
        (0, 0, m) => format!("{m}m"),
        (0, h, m) => format!("{h}h{m:02}m"),
        (d, h, _) => format!("{d}d{h}h"),
    }
}

/// `HH:MM` in the given UTC offset.
pub fn format_clock(ms: i64, utc_offset_secs: i32) -> String {
    let offset =
        FixedOffset::east_opt(utc_offset_secs).unwrap_or(FixedOffset::east_opt(0).unwrap());
    match offset.timestamp_millis_opt(ms).single() {
        Some(t) => t.format("%H:%M").to_string(),
        None => "?".to_owned(),
    }
}

fn harness_label(harness: Harness) -> &'static str {
    match harness {
        Harness::ClaudeCode => "claude",
        Harness::Agy => "agy",
        Harness::Opencode => "opencode",
        Harness::Copilot => "copilot",
    }
}

fn window_label(window: QuotaWindow) -> &'static str {
    match window {
        QuotaWindow::FiveHour => "5h",
        QuotaWindow::Weekly => "week",
        QuotaWindow::Monthly => "month",
    }
}

/// One gauge row, already formatted, plus whether it belongs to a stale snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct HomeGauge {
    pub harness: Harness,
    pub label: String,
    pub percent_left: Option<f64>,
    pub pace: Option<f64>,
    pub resets_in: Option<String>,
    pub tone: Tone,
    pub as_of: Option<String>,
}

/// Gauge rows and the note lines under them (one per stale or failed snapshot).
pub fn gauges(
    quota: &[QuotaSnapshot],
    now_ms: i64,
    utc_offset_secs: i32,
) -> (Vec<HomeGauge>, Vec<(usize, String)>) {
    let mut rows = Vec::new();
    let mut notes = Vec::new();
    for snap in quota {
        let name = if snap.group.is_empty()
            || snap.group == "default"
            || snap.group == "all"
            || snap.group == crate::quota::copilot::CopilotQuotaGroup::PremiumRequests.label()
        {
            harness_label(snap.harness).to_owned()
        } else {
            format!("{} {}", harness_label(snap.harness), snap.group)
        };
        let as_of = snap.fetched_at_ms.map(|t| format_clock(t, utc_offset_secs));
        for w in &snap.windows {
            let mut tone = window_tone(w);
            if snap.stale && tone != Tone::Muted {
                tone = Tone::Stale;
            }
            let resets_in = w
                .resets_at_ms
                .filter(|t| *t > now_ms)
                .map(|t| format_span(t - now_ms));
            let pace = (!w.disabled && w.resets_at_ms.is_some_and(|t| t > now_ms))
                .then(|| w.pace_at(now_ms).pace)
                .flatten();
            rows.push(HomeGauge {
                harness: snap.harness,
                label: format!("{name} {}", window_label(w.window)),
                percent_left: w.left_pct(),
                pace,
                resets_in,
                tone,
                as_of: as_of.clone(),
            });
        }
        if snap.source == crate::quota::opencode::SOURCE {
            let until = snap
                .windows
                .iter()
                .filter(|w| w.used_pct.is_some())
                .filter_map(|w| w.resets_at_ms.filter(|t| *t > now_ms))
                .max();
            if let Some(t) = until {
                let at = format_clock(t, utc_offset_secs);
                notes.push((rows.len(), format!("{name}: exhausted until {at}")));
            }
        }
        if snap.stale || snap.error.is_some() {
            let when = as_of
                .as_deref()
                .map_or_else(|| "never fetched".to_owned(), |t| format!("as of {t}"));
            let why = match &snap.error {
                Some(err) => format!("failed: {err}"),
                None => "stale".to_owned(),
            };
            notes.push((rows.len(), format!("{name}: {when}, {why}")));
        }
    }
    (rows, notes)
}

/// True when no snapshot has a single known percentage.
pub fn has_no_quota(quota: &[QuotaSnapshot]) -> bool {
    quota
        .iter()
        .all(|s| s.windows.iter().all(|w| w.used_pct.is_none()))
}

/// Cost, cache and token totals for one window across every harness.
#[derive(Debug, Clone, PartialEq)]
pub struct Strip {
    pub totals: UsageTotals,
    /// `None` when every model is unpriced.
    pub cost: Option<f64>,
    pub excludes_unpriced: bool,
    pub cache_pct: Option<f64>,
}

pub fn strip(
    collected: &[CollectedSource],
    window: Window,
    now_ms: i64,
    prices: &Prices,
) -> Option<Strip> {
    let mut totals = UsageTotals::default();
    let mut estimate = CostEstimate::default();
    let mut priced = 0usize;
    let mut any = false;
    for source in collected {
        let status = source.status_for_window(window, now_ms);
        if status.status != Status::Found || status.usage.is_empty() {
            continue;
        }
        any = true;
        totals.add_totals(&status.totals);
        for u in &status.usage {
            let model_totals = UsageTotals {
                input: u.input,
                output: u.output,
                cache_read: u.cache_read,
                cache_write: u.cache_write,
            };
            if estimate.add(prices, &u.model, &model_totals).is_some() {
                priced += 1;
            }
        }
    }
    any.then(|| Strip {
        totals,
        cost: (priced > 0).then_some(estimate.usd),
        excludes_unpriced: priced > 0 && !estimate.unpriced.is_empty(),
        cache_pct: CacheFields::across(&Harness::ALL)
            .read
            .then(|| hit_ratio(&totals))
            .flatten()
            .map(|r| r * 100.0),
    })
}

fn strip_items(strip: &Strip) -> Vec<String> {
    let cost = match strip.cost {
        None => "n/a".to_owned(),
        Some(usd) if strip.excludes_unpriced => format!("${usd:.2}*"),
        Some(usd) => format!("${usd:.2}"),
    };
    let cache = strip
        .cache_pct
        .map_or_else(|| "n/a".to_owned(), |p| format!("{p:.0}%"));
    vec![
        format!("cost {cost}"),
        format!("cache {cache}"),
        format!("out {}", overview::format_tokens(strip.totals.output)),
        format!("in {}", overview::format_tokens(strip.totals.input)),
    ]
}

/// Group `items` into lines of at most `width` columns after a `lead_width` prefix, never
/// splitting an item. Returns the indices of the items on each line (at least one line).
fn flow(lead_width: usize, items: &[String], width: usize) -> Vec<Vec<usize>> {
    let mut lines: Vec<Vec<usize>> = vec![Vec::new()];
    let mut used = lead_width;
    for (i, item) in items.iter().enumerate() {
        let len = item.chars().count();
        let line = lines.last_mut().expect("at least one line");
        let extra = if line.is_empty() {
            len
        } else {
            GAP.len() + len
        };
        if !line.is_empty() && used + extra > width {
            lines.push(vec![i]);
            used = lead_width + len;
        } else {
            line.push(i);
            used += extra;
        }
    }
    lines
}

/// `lead` on the first line, blanks of the same width after, then the items of each line.
fn flow_lines(lead: &str, items: &[(String, Style)], width: usize) -> Vec<Line<'static>> {
    let texts: Vec<String> = items.iter().map(|(t, _)| t.clone()).collect();
    let lead_width = lead.chars().count();
    flow(lead_width, &texts, width)
        .into_iter()
        .enumerate()
        .map(|(row, idx)| {
            let first = if row == 0 {
                Span::styled(lead.to_owned(), theme::style(Tone::Muted))
            } else {
                Span::raw(" ".repeat(lead_width))
            };
            let mut spans = vec![first];
            for (n, i) in idx.into_iter().enumerate() {
                if n > 0 {
                    spans.push(Span::raw(GAP));
                }
                spans.push(Span::styled(items[i].0.clone(), items[i].1));
            }
            Line::from(spans)
        })
        .collect()
}

/// Compact route items: `plan gemini-4-neon-high`, one per primary role.
pub fn route_items(route: &RoutePreview) -> Vec<(String, Tone)> {
    PRIMARY_ROLES
        .iter()
        .filter_map(|role| route.role(role))
        .map(|r| match r.picked() {
            Some(c) => (format!("{} {}", r.role, c.model), Tone::Ok),
            None => (format!("{} none", r.role), Tone::Exhausted),
        })
        .collect()
}

fn muted(text: impl Into<String>) -> Line<'static> {
    Line::from(Span::styled(text.into(), theme::style(Tone::Muted)))
}

/// Empty state: which sources were tried and how to get quota.
pub fn empty_state(input: &HomeInput) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from("Nothing to show yet.")];
    lines.push(Line::default());
    lines.push(Line::from(
        "Quota: asked claude and agy for /usage and /quota.",
    ));
    if input.offline {
        lines.push(Line::from(
            "Offline: run toktop without --offline to fetch quota.",
        ));
    } else {
        lines.push(Line::from("Log in to claude and agy, then wait a moment."));
    }
    lines.push(Line::default());
    if let Some(collected) = input.collected {
        lines.extend(
            overview::empty_state(collected, input.roots)
                .into_iter()
                .map(Line::from),
        );
    } else {
        lines.push(muted("collecting usage..."));
    }
    lines
}

/// Lines of the whole home body for `width` x `height`.
pub fn body_lines(input: &HomeInput, width: u16, height: u16) -> Vec<Line<'static>> {
    let width = usize::from(width.max(1));
    let height = usize::from(height);
    let loaded_empty = input.collected.is_some_and(overview::has_no_data);
    if has_no_quota(input.quota) && loaded_empty {
        return empty_state(input);
    }

    let (rows, notes) = gauges(input.quota, input.now_ms, input.utc_offset_secs);
    let label_width = rows
        .iter()
        .map(|r| r.label.chars().count())
        .max()
        .unwrap_or(0)
        .min(MAX_LABEL);
    let pace_width = rows
        .iter()
        .map(|row| pace_display_width(row.pace))
        .max()
        .unwrap_or(0);
    let mut lines: Vec<Line<'static>> = Vec::new();
    if rows.is_empty() {
        lines.push(muted(
            "no quota yet; run without --offline and log in to claude / agy",
        ));
    }
    let mark_line = input.exhausted.line(width);
    let mark_after = input.exhausted.suggestion.as_ref().map_or(rows.len(), |s| {
        input.quota[..=s.snapshot]
            .iter()
            .map(|q| q.windows.len())
            .sum()
    });
    let selected = input.selected.min(rows.len().saturating_sub(1));
    for (i, row) in rows.iter().enumerate() {
        let gutter = if i == selected {
            Span::styled("> ", theme::style(Tone::Selected))
        } else {
            Span::raw("  ")
        };
        let gauge = gauge_line(
            &GaugeRow {
                label: &row.label,
                percent_left: row.percent_left,
                pace: row.pace,
                resets_in: row.resets_in.as_deref(),
                tone: row.tone,
                as_of: row.as_of.as_deref(),
            },
            width.saturating_sub(2),
            label_width,
            pace_width,
        );
        lines.push(Line::from(
            std::iter::once(gutter)
                .chain(gauge.spans)
                .collect::<Vec<_>>(),
        ));
        for (_, note) in notes.iter().filter(|(after, _)| *after == i + 1) {
            let text = format!("  {} {note}", Tone::Stale.symbol());
            lines.push(Line::from(Span::styled(
                clip(&text, width),
                theme::style(Tone::Stale),
            )));
        }
        if i + 1 == mark_after {
            lines.extend(mark_line.clone());
        }
    }
    if rows.is_empty() {
        lines.extend(mark_line);
    }

    let mut sections: Vec<Vec<Line<'static>>> = Vec::new();
    sections.push(strip_lines(input, width));
    sections.push(route_lines(input, width));
    let (_, notice) = Prices::load_or_builtin(&config_path(input.roots));
    if let Some(notice) = notice {
        sections.push(vec![Line::from(Span::styled(
            clip(&notice, width),
            theme::style(Tone::Warn),
        ))]);
    }
    for section in sections.into_iter().filter(|s| !s.is_empty()) {
        let with_gap = lines.len() + 1 + section.len() <= height;
        if with_gap {
            lines.push(Line::default());
        }
        if lines.len() + section.len() <= height {
            lines.extend(section);
        }
    }
    lines
}

fn clip(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn strip_lines(input: &HomeInput, width: usize) -> Vec<Line<'static>> {
    let Some(collected) = input.collected else {
        return vec![muted("collecting usage...")];
    };
    let (prices, _) = Prices::load_or_builtin(&config_path(input.roots));
    let lead = format!("{:<6}", input.window.to_string());
    match strip(collected, input.window, input.now_ms, &prices) {
        None => vec![muted(format!("{lead}no usage in this window"))],
        Some(s) => {
            let plain = |items: Vec<String>| -> Vec<(String, Style)> {
                items.into_iter().map(|t| (t, Style::new())).collect()
            };
            let lines = flow_lines(&lead, &plain(strip_items(&s)), width);
            if !s.excludes_unpriced {
                return lines;
            }
            // The `*` footnote only goes in when it costs no extra line.
            let mut items = strip_items(&s);
            items.push("* excl. unpriced".to_owned());
            let with_note = flow_lines(&lead, &plain(items), width);
            if with_note.len() == lines.len() {
                with_note
            } else {
                lines
            }
        }
    }
}

fn route_lines(input: &HomeInput, width: usize) -> Vec<Line<'static>> {
    let lead = "route ";
    let Some(route) = input.route else {
        return vec![muted(format!("{lead}loading fleet-route..."))];
    };
    if !route.models_loaded || route.roles.is_empty() {
        return vec![muted(format!("{lead}n/a (no fleet-models.json)"))];
    }
    let items: Vec<(String, Style)> = route_items(route)
        .into_iter()
        .map(|(text, tone)| (text, theme::style(tone)))
        .collect();
    let mut lines = flow_lines(lead, &items, width);
    if let Some(note) = route.source.estimate_notice() {
        let indent = " ".repeat(lead.chars().count());
        let text = format!("{indent}{note}");
        lines.push(Line::from(Span::styled(
            clip(&text, width),
            theme::style(Tone::Warn),
        )));
    }
    lines
}

/// Draw the home view.
pub fn render(frame: &mut Frame, area: Rect, input: &HomeInput) {
    let title = if input.offline {
        "home · offline"
    } else {
        "home"
    };
    let normal = keys();
    let body = chrome::frame(
        frame,
        area,
        title,
        input.window,
        input.exhausted.keys(&normal),
    );
    let lines = body_lines(input, body.width, body.height);
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), body);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_format_like_the_gauge_widget_expects() {
        assert_eq!(format_span(41 * 60_000), "41m");
        assert_eq!(format_span(133 * 60_000), "2h13m");
        assert_eq!(format_span((3 * 1440 + 4 * 60) * 60_000), "3d4h");
        assert_eq!(format_span(-5), "0m");
    }

    #[test]
    fn tone_follows_the_warning_threshold_and_exhaustion() {
        let w = |used| WindowQuota {
            used_pct: used,
            ..WindowQuota::unknown(QuotaWindow::FiveHour)
        };
        assert_eq!(window_tone(&w(Some(79.0))), Tone::Ok);
        assert_eq!(window_tone(&w(Some(80.0))), Tone::Warn);
        assert_eq!(window_tone(&w(Some(100.0))), Tone::Exhausted);
        assert_eq!(window_tone(&w(None)), Tone::Muted);
    }

    #[test]
    fn flow_never_splits_an_item() {
        let items: Vec<String> = ["cost $1.00", "cache 50%", "out 1.0M", "in 2.0k"]
            .map(String::from)
            .to_vec();
        for width in 12..80 {
            for line in flow(6, &items, width) {
                let len: usize = 6
                    + line.iter().map(|i| items[*i].len()).sum::<usize>()
                    + GAP.len() * line.len().saturating_sub(1);
                assert!(line.len() == 1 || len <= width, "{width}: {line:?}");
            }
        }
        assert_eq!(flow(6, &items, 80).len(), 1);
        assert!(flow(6, &items, 30).len() > 1);
    }

    fn snap(stale: bool, error: Option<&str>) -> QuotaSnapshot {
        QuotaSnapshot {
            harness: Harness::Agy,
            group: "gemini".to_owned(),
            windows: vec![
                WindowQuota {
                    window: QuotaWindow::FiveHour,
                    used_pct: Some(100.0),
                    resets_at_ms: Some(41 * 60_000),
                    disabled: false,
                    ..WindowQuota::unknown(QuotaWindow::FiveHour)
                },
                WindowQuota::unknown(QuotaWindow::Weekly),
            ],
            fetched_at_ms: Some(12 * 3_600_000),
            source: "t".to_owned(),
            stale,
            error: error.map(str::to_owned),
            plan: None,
        }
    }

    #[test]
    fn gauge_rows_carry_label_percent_reset_and_state() {
        let (rows, notes) = gauges(&[snap(false, None)], 0, 0);
        assert!(notes.is_empty());
        assert_eq!(rows[0].label, "agy gemini 5h");
        assert_eq!(rows[0].percent_left, Some(0.0));
        assert_eq!(rows[0].resets_in.as_deref(), Some("41m"));
        assert_eq!(rows[0].tone, Tone::Exhausted);
        assert_eq!(rows[0].as_of.as_deref(), Some("12:00"));
        assert_eq!(rows[1].percent_left, None, "unknown stays unknown");
        assert_eq!(rows[1].tone, Tone::Muted);
    }

    #[test]
    fn stale_and_failed_snapshots_get_a_marker_and_a_note() {
        let (rows, notes) = gauges(&[snap(true, Some("timed out"))], 0, 0);
        assert_eq!(rows[0].tone, Tone::Stale);
        assert_eq!(
            notes,
            vec![(2, "agy gemini: as of 12:00, failed: timed out".to_owned())]
        );
    }

    #[test]
    fn no_quota_means_every_percentage_is_unknown() {
        assert!(has_no_quota(&[]));
        assert!(has_no_quota(&[QuotaSnapshot::unknown(
            Harness::ClaudeCode,
            "default",
            "t"
        )]));
        assert!(!has_no_quota(&[snap(false, None)]));
    }

    #[test]
    fn clock_uses_the_given_offset() {
        let ms = 12 * 3_600_000 + 30 * 60_000;
        assert_eq!(format_clock(ms, 0), "12:30");
        assert_eq!(format_clock(ms, -5 * 3600), "07:30");
    }
}

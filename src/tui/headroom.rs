//! Headroom view: per harness, the real quota left (5h and weekly gauge rows from the quota
//! snapshots) next to each model's fleet-route state, with a flag where the two disagree.
//! An output-token meter shows only for harnesses whose fleet-models.json sets a limit.

use ratatui::prelude::*;
use ratatui::widgets::Paragraph;

use super::chrome::{self, Key};
use super::overview::format_tokens;
use super::theme::{self, Tone};
use super::widgets::{gauge_line, pace_display_width, GaugeRow};
use crate::fleet::{
    Availability, Calibration, Headroom, MarkCommand, MarkRunner, Meter, ModelHeadroom,
    OutputUsage, Until, DRIFT_THRESHOLD_PCT,
};
use crate::quota::{QuotaSnapshot, WindowQuota};
use crate::sources::CollectedSource;
use crate::usage::{parse_timestamp_ms, Window};

/// Cells in an output-token bar.
const BAR_WIDTH: usize = 10;
/// A window with at least this much left counts as "room" when checking a mark.
const ROOM_PCT: f64 = 10.0;
/// Below this share left a gauge turns to a warning.
const LOW_PCT: f64 = 20.0;

const HEADROOM_KEYS: &[Key] = &[
    Key::new("j/k", "select", 1),
    Key::new("m", "mark", 1),
    Key::new("1-5", "window", 2),
    Key::new("h", "back", 3),
    Key::new("?", "help", 1),
    Key::new("q", "quit", 0),
];
const CONFIRM_KEYS: &[Key] = &[
    Key::new("y/Enter", "confirm", 0),
    Key::new("n/Esc", "cancel", 0),
];

/// Selection, pending confirmation, and last toggle feedback for the headroom view.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HeadroomState {
    /// Highlighted `(harness, model)` (`None` selects the first model).
    pub selected: Option<(String, String)>,
    /// Toggle awaiting explicit confirmation before invoking `fleet-route mark`.
    pub pending: Option<PendingToggle>,
    /// Outcome of the most recent `fleet-route mark` invocation.
    pub feedback: Option<ToggleFeedback>,
}

/// A pending `fleet-route mark` action awaiting user confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingToggle {
    pub harness: String,
    pub model: String,
    pub command: MarkCommand,
}

/// Result or error banner shown after running `fleet-route mark`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToggleFeedback {
    pub ok: bool,
    pub message: String,
}

impl HeadroomState {
    pub fn move_up(&mut self, headroom: &Headroom) {
        self.step(headroom, -1);
    }

    pub fn move_down(&mut self, headroom: &Headroom) {
        self.step(headroom, 1);
    }

    fn step(&mut self, headroom: &Headroom, delta: isize) {
        let Some(current) = selected_index(&headroom.models, self.selected.as_ref()) else {
            return;
        };
        let next = if delta < 0 {
            current.saturating_sub(delta.unsigned_abs())
        } else {
            current
                .saturating_add(delta as usize)
                .min(headroom.models.len() - 1)
        };
        let model = &headroom.models[next];
        self.selected = Some((model.harness.clone(), model.model.clone()));
    }

    /// Stage a toggle for the selected model; returns `true` when a confirmation prompt opens.
    pub fn begin_toggle(&mut self, headroom: &Headroom) -> bool {
        let Some(idx) = selected_index(&headroom.models, self.selected.as_ref()) else {
            return false;
        };
        let model = &headroom.models[idx];
        self.selected = Some((model.harness.clone(), model.model.clone()));
        self.feedback = None;
        self.pending = Some(PendingToggle {
            harness: model.harness.clone(),
            model: model.model.clone(),
            command: headroom.toggle_command(model),
        });
        true
    }

    /// Execute the pending toggle through `runner` and store its result or error.
    /// Returns `true` when the command succeeded.
    pub fn confirm_toggle(&mut self, runner: &dyn MarkRunner) -> bool {
        let Some(pending) = self.pending.take() else {
            return false;
        };
        match runner.run(&pending.command) {
            Ok(message) => {
                self.feedback = Some(ToggleFeedback { ok: true, message });
                true
            }
            Err(err) => {
                self.feedback = Some(ToggleFeedback {
                    ok: false,
                    message: err.to_string(),
                });
                false
            }
        }
    }

    /// Dismiss any pending toggle confirmation without running `fleet-route`.
    pub fn cancel_toggle(&mut self) {
        self.pending = None;
    }
}

/// Resolve the selected model index, falling back to `0` when `models` is non-empty.
pub fn selected_index(
    models: &[ModelHeadroom],
    selected: Option<&(String, String)>,
) -> Option<usize> {
    if models.is_empty() {
        return None;
    }
    selected
        .and_then(|(harness, model)| {
            models
                .iter()
                .position(|m| m.harness == *harness && m.model == *model)
        })
        .or(Some(0))
}

/// Draw the view with default selection state. `collected` is `None` until the first collection finishes.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    headroom: &Headroom,
    window: Window,
    collected: Option<&[CollectedSource]>,
    quota: &[QuotaSnapshot],
    now_ms: i64,
) {
    render_state(
        frame,
        area,
        headroom,
        window,
        collected,
        quota,
        &HeadroomState::default(),
        now_ms,
    );
}

/// Draw the view with selection, confirmation prompt, and toggle feedback from `state`.
#[allow(clippy::too_many_arguments)]
pub fn render_state(
    frame: &mut Frame,
    area: Rect,
    headroom: &Headroom,
    window: Window,
    collected: Option<&[CollectedSource]>,
    quota: &[QuotaSnapshot],
    state: &HeadroomState,
    now_ms: i64,
) {
    let keys = if state.pending.is_some() {
        CONFIRM_KEYS
    } else {
        HEADROOM_KEYS
    };
    let inner = chrome::frame(frame, area, "headroom", window, keys);

    let width = usize::from(inner.width.max(1));
    let banner: Vec<Line> = if let Some(pending) = &state.pending {
        let prompt = format!(
            "Confirm: run `{}`? [y/N]",
            pending.command.display_command()
        );
        wrap(&prompt, width)
            .into_iter()
            .map(|l| Line::from(l).style(theme::style(Tone::Warn)))
            .collect()
    } else if let Some(feedback) = &state.feedback {
        let prefix = if feedback.ok { "ok: " } else { "error: " };
        wrap(&format!("{prefix}{}", feedback.message), width)
            .into_iter()
            .map(|l| {
                if feedback.ok {
                    Line::from(l).style(theme::style(Tone::Ok))
                } else {
                    Line::from(l).style(theme::style(Tone::Exhausted))
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    let notices: Vec<Line> = headroom
        .notices
        .iter()
        .flat_map(|n| wrap(n, width))
        .map(|l| Line::from(l).style(theme::style(Tone::Warn)))
        .collect();
    let [body_area, banner_area, notice_area] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(banner.len() as u16),
        Constraint::Length(notices.len() as u16),
    ])
    .areas(inner);

    let usage = collected.map(|c| OutputUsage::from_collected(c, window, now_ms));
    let selected = selected_index(&headroom.models, state.selected.as_ref());
    let body = body(
        headroom,
        quota,
        usage.as_ref(),
        window,
        selected,
        width,
        now_ms,
    );
    let height = usize::from(body_area.height);
    let offset = body
        .selected_end
        .map_or(0, |end| (end + 1).saturating_sub(height))
        .min(body.lines.len().saturating_sub(height));
    let visible: Vec<Line> = body.lines.into_iter().skip(offset).take(height).collect();
    frame.render_widget(Paragraph::new(visible), body_area);
    if !banner.is_empty() {
        frame.render_widget(Paragraph::new(banner), banner_area);
    }
    frame.render_widget(Paragraph::new(notices), notice_area);
}

struct Body {
    lines: Vec<Line<'static>>,
    /// Index of the last line that belongs to the selected model, to keep it on screen.
    selected_end: Option<usize>,
}

fn body(
    headroom: &Headroom,
    quota: &[QuotaSnapshot],
    usage: Option<&OutputUsage>,
    window: Window,
    selected: Option<usize>,
    width: usize,
    now_ms: i64,
) -> Body {
    let muted = theme::style(Tone::Muted);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut selected_end = None;
    let mut i = 0;
    while i < headroom.models.len() {
        let harness = headroom.models[i].harness.as_str();
        let group_end = headroom.models[i..]
            .iter()
            .position(|m| m.harness != harness)
            .map_or(headroom.models.len(), |n| i + n);
        let snaps: Vec<&QuotaSnapshot> = quota
            .iter()
            .filter(|s| s.harness.name() == harness)
            .collect();

        lines.push(Line::from(Span::styled(
            truncate(harness, width),
            Style::new().bold(),
        )));
        if snaps.is_empty() {
            lines.push(Line::from(Span::styled("  quota: not available", muted)));
        }
        quota_lines(&mut lines, &snaps, width, now_ms);
        if let Some(line) = limit_line(headroom, harness, usage, window) {
            lines.push(line);
        }
        for (idx, m) in headroom.models[i..group_end].iter().enumerate() {
            let idx = i + idx;
            let is_selected = selected == Some(idx);
            lines.push(model_line(m, is_selected, width, now_ms));
            if let Some(cal) = calibration_line(headroom, m, usage, window) {
                lines.push(cal);
            }
            if let Some(text) = mismatch(m, snap_for(headroom, m, &snaps), now_ms) {
                lines.push(Line::from(Span::styled(
                    truncate(&format!("    ≠ {text}"), width),
                    theme::style(Tone::Warn),
                )));
            }
            if is_selected {
                selected_end = Some(lines.len() - 1);
            }
        }
        i = group_end;
    }
    if !headroom.models.is_empty() && !has_limits(headroom) {
        lines.push(Line::from(Span::styled(
            truncate(
                "output-token limits not configured in fleet-models.json",
                width,
            ),
            muted,
        )));
    }
    Body {
        lines,
        selected_end,
    }
}

fn truncate(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn quota_lines(
    lines: &mut Vec<Line<'static>>,
    snaps: &[&QuotaSnapshot],
    width: usize,
    now_ms: i64,
) {
    let label_of = |snap: &QuotaSnapshot, w: &WindowQuota| {
        if snap.group == "all"
            || snap.group == crate::quota::copilot::CopilotQuotaGroup::PremiumRequests.label()
        {
            w.window.label().to_owned()
        } else {
            let name = snap.group.split_whitespace().next().unwrap_or(&snap.group);
            format!("{name} {}", w.window.label())
        }
    };
    let label_width = snaps
        .iter()
        .flat_map(|s| {
            s.windows
                .iter()
                .filter(|w| !w.disabled)
                .map(|w| label_of(s, w))
        })
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(0)
        .min(14);
    let pace_width = snaps
        .iter()
        .flat_map(|snap| snap.windows.iter())
        .filter(|window| {
            !window.disabled && window.resets_at_ms.is_some_and(|reset| reset > now_ms)
        })
        .map(|window| pace_display_width(window.pace_at(now_ms).pace))
        .max()
        .unwrap_or(0);
    for snap in snaps {
        let as_of = snap.fetched_at_ms.map(|t| clock(t, now_ms));
        for w in snap.windows.iter().filter(|w| !w.disabled) {
            let resets = w
                .resets_at_ms
                .filter(|t| *t > now_ms)
                .map(|t| compact(t - now_ms));
            let pace = w
                .resets_at_ms
                .is_some_and(|t| t > now_ms)
                .then(|| w.pace_at(now_ms).pace)
                .flatten();
            let label = label_of(snap, w);
            let row = GaugeRow {
                label: &label,
                percent_left: w.left_pct(),
                pace,
                resets_in: resets.as_deref(),
                tone: gauge_tone(snap, w),
                as_of: as_of.as_deref(),
            };
            let mut line = gauge_line(&row, width.saturating_sub(2), label_width, pace_width);
            line.spans.insert(0, Span::raw("  "));
            lines.push(line);
        }
        if let (true, Some(err)) = (snap.stale, &snap.error) {
            lines.push(Line::from(Span::styled(
                truncate(&format!("  stale: {err}"), width),
                theme::style(Tone::Muted),
            )));
        }
    }
}

fn gauge_tone(snap: &QuotaSnapshot, w: &WindowQuota) -> Tone {
    match w.left_pct() {
        None => Tone::Stale,
        _ if snap.stale => Tone::Stale,
        Some(left) if left < 0.5 => Tone::Exhausted,
        Some(left) if left < LOW_PCT => Tone::Warn,
        Some(_) => Tone::Ok,
    }
}

/// `12:30` for today, `19/01` for an earlier day; local time, short enough for the as-of column.
fn clock(ms: i64, now_ms: i64) -> String {
    use chrono::{Local, TimeZone};
    match (
        Local.timestamp_millis_opt(ms).single(),
        Local.timestamp_millis_opt(now_ms).single(),
    ) {
        (Some(t), Some(now)) if t.date_naive() == now.date_naive() => t.format("%H:%M").to_string(),
        (Some(t), _) => t.format("%d/%m").to_string(),
        _ => "?".to_owned(),
    }
}

/// `2h13m`, `3d4h`, `41m`.
fn compact(ms: i64) -> String {
    let mins = (ms.max(0) + 59_999) / 60_000;
    match (mins / 1440, mins / 60 % 24, mins % 60) {
        (0, 0, m) => format!("{m}m"),
        (0, h, m) => format!("{h}h{m:02}m"),
        (d, h, _) => format!("{d}d{h}h"),
    }
}

/// The quota that speaks for `model`: its pool's group when the quota is split by group
/// (agy), else the harness-wide one.
fn snap_for<'a>(
    headroom: &Headroom,
    model: &ModelHeadroom,
    snaps: &[&'a QuotaSnapshot],
) -> Option<&'a QuotaSnapshot> {
    let pool = headroom
        .harnesses
        .get(&model.harness)
        .and_then(|h| h.pool_of(&model.model));
    pool.and_then(|p| snaps.iter().find(|s| group_is_pool(&s.group, p)))
        .or_else(|| snaps.iter().find(|s| s.group == "all"))
        .or_else(|| (pool.is_none() && snaps.len() == 1).then(|| &snaps[0]))
        .copied()
}

/// Whether a vendor quota group names a fleet-route pool: the pool is a whole word of the
/// group, ignoring case (`Gemini Models` is `gemini`, `Claude and GPT models` is `claude`).
fn group_is_pool(group: &str, pool: &str) -> bool {
    group
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| word.eq_ignore_ascii_case(pool))
}

/// Why fleet-route and the quota disagree, or `None` when they agree or the quota is unknown,
/// stale or already reset.
fn mismatch(model: &ModelHeadroom, snap: Option<&QuotaSnapshot>, now_ms: i64) -> Option<String> {
    let snap = snap.filter(|s| !s.stale)?;
    let left: Vec<f64> = snap
        .windows
        .iter()
        .filter(|w| !w.disabled && w.resets_at_ms.map_or(true, |t| t > now_ms))
        .filter_map(WindowQuota::left_pct)
        .collect();
    let least = left.iter().copied().fold(f64::INFINITY, f64::min);
    if left.is_empty() {
        return None;
    }
    match (&model.availability, least) {
        (Availability::Ok, least) if least < 0.5 => {
            Some("mismatch: quota 0% left, route ok".to_owned())
        }
        (Availability::Exhausted { .. }, least) if least >= ROOM_PCT => Some(format!(
            "mismatch: marked exhausted, quota {least:.0}% left"
        )),
        _ => None,
    }
}

fn model_line(m: &ModelHeadroom, selected: bool, width: usize, now_ms: i64) -> Line<'static> {
    let prefix = if selected { "> " } else { "  " };
    let (tone, state, detail) = match &m.availability {
        Availability::Ok => (Tone::Ok, "ok".to_owned(), String::new()),
        Availability::Exhausted { key, mark } => {
            let mut parts = Vec::new();
            if let Some(t) = mark.at.as_deref().and_then(parse_timestamp_ms) {
                parts.push(format!("marked {} ago", format_age(now_ms - t)));
            }
            if let Until::At(t) = &mark.until {
                parts.push(format!("until {t}"));
            }
            parts.extend(mark.reason.clone());
            (
                Tone::Exhausted,
                format!("exhausted ({key})"),
                parts.join(", "),
            )
        }
    };
    let state_text = format!("{} {state}", tone.symbol());
    let fixed = prefix.chars().count() + state_text.chars().count() + 2;
    let name_width = width.saturating_sub(fixed).clamp(8, 24);
    let name = truncate(&m.model, name_width);
    let mut spans = vec![
        Span::raw(format!("{prefix}{name:<name_width$}  ")),
        Span::styled(state_text, theme::style(tone)),
    ];
    let used: usize = spans.iter().map(|s| s.content.chars().count()).sum();
    if !detail.is_empty() && used + 1 < width {
        spans.push(Span::styled(
            truncate(&format!(" {detail}"), width - used),
            theme::style(Tone::Muted),
        ));
    }
    let line = Line::from(spans);
    if selected {
        line.style(theme::style(Tone::Selected))
    } else {
        line
    }
}

/// Output-token meter against the fleet-models.json limit; only for harnesses that set one.
fn limit_line(
    headroom: &Headroom,
    harness: &str,
    usage: Option<&OutputUsage>,
    window: Window,
) -> Option<Line<'static>> {
    let limit = headroom.harnesses.get(harness)?.limit(window)?;
    let label = format!("  output {window}  ");
    let Some(usage) = usage else {
        return Some(Line::from(vec![
            Span::raw(label),
            Span::styled("collecting...", theme::style(Tone::Muted)),
        ]));
    };
    let meter = headroom.meter(harness, usage.harness(harness), window);
    let Meter::Limited { used, warning, .. } = meter else {
        return None;
    };
    let ratio = meter.ratio().unwrap_or(0.0);
    let filled = ((ratio.min(1.0) * BAR_WIDTH as f64).round() as usize).min(BAR_WIDTH);
    let text = format!(
        "{}{} {:>3}% {}/{}",
        "█".repeat(filled),
        "░".repeat(BAR_WIDTH - filled),
        (ratio * 100.0).round() as u64,
        format_tokens(used),
        format_tokens(limit),
    );
    let tone = if warning { Tone::Warn } else { Tone::Ok };
    Some(Line::from(vec![
        Span::raw(label),
        Span::styled(text, theme::style(tone)),
    ]))
}

/// Calibration drift, shown only for models fleet-models.json calibrates.
fn calibration_line(
    headroom: &Headroom,
    m: &ModelHeadroom,
    usage: Option<&OutputUsage>,
    window: Window,
) -> Option<Line<'static>> {
    let calibrated = headroom
        .harnesses
        .get(&m.harness)?
        .calibration(&m.model, window)?;
    let usage = usage?;
    let Calibration::Calibrated {
        measured,
        calibrated,
        diff_pct,
        drift,
    } = Calibration::new(usage.model(&m.harness, &m.model), Some(calibrated))
    else {
        return None;
    };
    let pct = format_diff_pct(diff_pct, drift);
    let text = format!(
        "    calibration {}/{} {pct}{}",
        format_tokens(measured),
        format_tokens(calibrated),
        if drift { " DRIFT" } else { "" }
    );
    Some(Line::from(Span::styled(
        text,
        theme::style(if drift { Tone::Warn } else { Tone::Ok }),
    )))
}

fn has_limits(headroom: &Headroom) -> bool {
    headroom
        .harnesses
        .values()
        .any(|c| Window::ALL.iter().any(|w| c.limit(*w).is_some()))
}

fn format_diff_pct(diff_pct: f64, drift: bool) -> String {
    let rounded = diff_pct.round() as i64;
    if drift && rounded.unsigned_abs() == DRIFT_THRESHOLD_PCT {
        format!("{diff_pct:+.1}%")
    } else if rounded == 0 {
        "0%".to_owned()
    } else {
        format!("{rounded:+}%")
    }
}

/// Word-wrap `text` to `width` columns, hard-splitting words longer than a line, so the notice
/// area is exactly as tall as the lines drawn in it.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let mut word: Vec<char> = word.chars().collect();
            let used = line.chars().count();
            if used > 0 && used + 1 + word.len() > width {
                lines.push(std::mem::take(&mut line));
            } else if used > 0 {
                line.push(' ');
            }
            while line.chars().count() + word.len() > width {
                let room = width - line.chars().count();
                line.extend(word.drain(..room));
                lines.push(std::mem::take(&mut line));
            }
            line.extend(word);
        }
        lines.push(line);
    }
    lines
}

/// `90_000` -> `1m`, `5_400_000` -> `1h 30m`, `2 days` -> `2d 0h`.
fn format_age(ms: i64) -> String {
    let mins = ms.max(0) / 60_000;
    let (d, h, m) = (mins / 1440, (mins / 60) % 24, mins % 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m")
    }
}

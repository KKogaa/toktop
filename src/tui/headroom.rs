//! Headroom view: every model fleet-route may use, exhausted or ok, and its output tokens in
//! the selected window against its harness's limit.

use ratatui::prelude::*;
use ratatui::widgets::{Cell, Paragraph, Row, Table, TableState};

use super::chrome::{self, Key};
use super::theme::{self, Tone};

use super::overview::format_tokens;
use crate::fleet::{
    Availability, Calibration, Headroom, MarkCommand, MarkRunner, Meter, ModelHeadroom,
    OutputUsage, Until, DRIFT_THRESHOLD_PCT,
};
use crate::sources::CollectedSource;
use crate::usage::{parse_timestamp_ms, Window};

/// Cells in a usage bar.
const BAR_WIDTH: usize = 10;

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
    now_ms: i64,
) {
    render_state(
        frame,
        area,
        headroom,
        window,
        collected,
        &HeadroomState::default(),
        now_ms,
    );
}

/// Draw the view with selection, confirmation prompt, and toggle feedback from `state`.
pub fn render_state(
    frame: &mut Frame,
    area: Rect,
    headroom: &Headroom,
    window: Window,
    collected: Option<&[CollectedSource]>,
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
    let [table_area, banner_area, footer_area, notice_area] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(banner.len() as u16),
        Constraint::Length(1),
        Constraint::Length(notices.len() as u16),
    ])
    .areas(inner);

    let usage = collected.map(|c| OutputUsage::from_collected(c, window, now_ms));
    let selected_model = selected_index(&headroom.models, state.selected.as_ref());
    let (table, selected_row) = table(headroom, window, usage.as_ref(), selected_model, now_ms);
    let mut table_state = TableState::default().with_selected(selected_row);
    frame.render_stateful_widget(table, table_area, &mut table_state);
    if !banner.is_empty() {
        frame.render_widget(Paragraph::new(banner), banner_area);
    }
    frame.render_widget(
        Paragraph::new(format!(
            "limits are per harness: its models share one {window} output-token cap"
        ))
        .style(theme::style(Tone::Muted)),
        footer_area,
    );
    frame.render_widget(Paragraph::new(notices), notice_area);
}

fn table(
    headroom: &Headroom,
    window: Window,
    usage: Option<&OutputUsage>,
    selected_model: Option<usize>,
    now_ms: i64,
) -> (Table<'static>, Option<usize>) {
    let usage_cell = |harness: &str, used: Option<u64>| match used {
        None => Cell::from(Span::styled("collecting...", theme::style(Tone::Muted))),
        Some(used) => meter_cell(headroom.meter(harness, used, window)),
    };
    let cal_cell = |harness: &str, model: &str, used: Option<u64>| {
        let calibrated = headroom
            .harnesses
            .get(harness)
            .and_then(|c| c.calibration(model, window));
        match (calibrated, used) {
            (None, _) => Cell::from(Span::styled("n/a", theme::style(Tone::Muted))),
            (Some(_), None) => Cell::from(Span::styled("collecting...", theme::style(Tone::Muted))),
            (Some(cal), Some(used)) => calibration_cell(Calibration::new(used, Some(cal))),
        }
    };
    let mut rows = Vec::new();
    let mut selected_row = None;
    for (i, m) in headroom.models.iter().enumerate() {
        let first = i == 0 || headroom.models[i - 1].harness != m.harness;
        let last = headroom
            .models
            .get(i + 1)
            .map_or(true, |next| next.harness != m.harness);
        let measured = usage.map(|u| u.model(&m.harness, &m.model));
        let (state, marked, until, reason) = state_cells(&m.availability, now_ms);
        if selected_model == Some(i) {
            selected_row = Some(rows.len());
        }
        rows.push(Row::new(vec![
            Cell::from(if first {
                m.harness.clone()
            } else {
                String::new()
            }),
            Cell::from(m.model.clone()),
            usage_cell(&m.harness, measured),
            Cell::from(state),
            cal_cell(&m.harness, &m.model, measured),
            Cell::from(marked),
            Cell::from(until),
            Cell::from(reason),
        ]));
        if last {
            rows.push(
                Row::new(vec![
                    Cell::from(""),
                    Cell::from("total"),
                    usage_cell(&m.harness, usage.map(|u| u.harness(&m.harness))),
                ])
                .bold(),
            );
        }
    }
    let table = Table::new(
        rows,
        [
            Constraint::Length(11),
            Constraint::Length(22),
            Constraint::Length(30),
            Constraint::Length(22),
            Constraint::Length(28),
            // The mark details give way first so the usage bar stays whole on narrow screens.
            Constraint::Fill(3),
            Constraint::Fill(2),
            Constraint::Fill(1),
        ],
    )
    .header(
        Row::new(vec![
            "harness".to_owned(),
            "model".to_owned(),
            format!("output {window} / limit"),
            "state".to_owned(),
            "calibration".to_owned(),
            "marked".to_owned(),
            "until".to_owned(),
            "reason".to_owned(),
        ])
        .bold(),
    )
    .row_highlight_style(theme::style(Tone::Selected))
    .highlight_symbol("> ");
    (table, selected_row)
}

/// `███████░░░  70% 175.0k/250.0k`, yellow and bold at the warning threshold;
/// `12.3k no limit` without a limit.
fn meter_cell(meter: Meter) -> Cell<'static> {
    match meter {
        Meter::NoLimit { used } => Cell::from(format!("{} no limit", format_tokens(used))),
        Meter::Limited {
            used,
            limit,
            warning,
        } => {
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
            let span = if warning {
                Span::styled(text, theme::style(Tone::Warn))
            } else {
                Span::styled(text, theme::style(Tone::Ok))
            };
            Cell::from(span)
        }
    }
}

fn calibration_cell(cal: Calibration) -> Cell<'static> {
    match cal {
        Calibration::Uncalibrated { .. } => {
            Cell::from(Span::styled("n/a", theme::style(Tone::Muted)))
        }
        Calibration::Calibrated {
            measured,
            calibrated,
            diff_pct,
            drift,
        } => {
            let pct = format_diff_pct(diff_pct, drift);
            let text = if drift {
                format!(
                    "{}/{} {pct} DRIFT",
                    format_tokens(measured),
                    format_tokens(calibrated),
                )
            } else {
                format!(
                    "{}/{} {pct}",
                    format_tokens(measured),
                    format_tokens(calibrated),
                )
            };
            let span = if drift {
                Span::styled(text, theme::style(Tone::Warn))
            } else {
                Span::styled(text, theme::style(Tone::Ok))
            };
            Cell::from(span)
        }
    }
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

fn state_cells(
    availability: &Availability,
    now_ms: i64,
) -> (Span<'static>, String, String, String) {
    match availability {
        Availability::Ok => (
            Span::styled("ok", theme::style(Tone::Ok)),
            String::new(),
            String::new(),
            String::new(),
        ),
        Availability::Exhausted { key, mark } => {
            let marked = match &mark.at {
                Some(at) => match parse_timestamp_ms(at) {
                    Some(at_ms) => format!("{at} ({} ago)", format_age(now_ms - at_ms)),
                    None => at.clone(),
                },
                None => "unknown".to_owned(),
            };
            let until = match &mark.until {
                Until::At(t) => t.clone(),
                Until::Unknown | Until::Missing => "until cleared".to_owned(),
            };
            (
                Span::styled(format!("exhausted ({key})"), theme::style(Tone::Exhausted)),
                marked,
                until,
                mark.reason.clone().unwrap_or_default(),
            )
        }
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

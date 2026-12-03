//! Headroom view: every model fleet-route may use, exhausted or ok, and its output tokens in
//! the selected window against its harness's limit.

use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table};

use super::overview::format_tokens;
use crate::fleet::{
    Availability, Calibration, Headroom, Meter, OutputUsage, Until, DRIFT_THRESHOLD_PCT,
};
use crate::sources::CollectedSource;
use crate::usage::{parse_timestamp_ms, Window};

/// Cells in a usage bar.
const BAR_WIDTH: usize = 10;

/// Draw the view. `collected` is `None` until the first collection finishes.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    headroom: &Headroom,
    window: Window,
    collected: Option<&[CollectedSource]>,
    now_ms: i64,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" toktop headroom ")
        .title_bottom(format!(" {} ", super::key_hint()));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let width = usize::from(inner.width.max(1));
    let notices: Vec<Line> = headroom
        .notices
        .iter()
        .flat_map(|n| wrap(n, width))
        .map(|l| Line::from(l).yellow())
        .collect();
    let notice_height = notices.len();
    let notices = Paragraph::new(notices);
    let [tabs_area, table_area, footer_area, notice_area] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(notice_height as u16),
    ])
    .areas(inner);

    frame.render_widget(Paragraph::new(super::window_tabs(window)), tabs_area);
    let usage = collected.map(|c| OutputUsage::from_collected(c, window, now_ms));
    frame.render_widget(table(headroom, window, usage.as_ref(), now_ms), table_area);
    frame.render_widget(
        Paragraph::new(format!(
            "limits are per harness: its models share one {window} output-token cap"
        ))
        .dark_gray(),
        footer_area,
    );
    frame.render_widget(notices, notice_area);
}

fn table(
    headroom: &Headroom,
    window: Window,
    usage: Option<&OutputUsage>,
    now_ms: i64,
) -> Table<'static> {
    let usage_cell = |harness: &str, used: Option<u64>| match used {
        None => Cell::from(Span::from("collecting...").dark_gray()),
        Some(used) => meter_cell(headroom.meter(harness, used, window)),
    };
    let cal_cell = |harness: &str, model: &str, used: Option<u64>| {
        let calibrated = headroom
            .harnesses
            .get(harness)
            .and_then(|c| c.calibration(model, window));
        match (calibrated, used) {
            (None, _) => Cell::from(Span::from("n/a").dark_gray()),
            (Some(_), None) => Cell::from(Span::from("collecting...").dark_gray()),
            (Some(cal), Some(used)) => calibration_cell(Calibration::new(used, Some(cal))),
        }
    };
    let mut rows = Vec::new();
    for (i, m) in headroom.models.iter().enumerate() {
        let first = i == 0 || headroom.models[i - 1].harness != m.harness;
        let last = headroom
            .models
            .get(i + 1)
            .map_or(true, |next| next.harness != m.harness);
        let measured = usage.map(|u| u.model(&m.harness, &m.model));
        let (state, marked, until, reason) = state_cells(&m.availability, now_ms);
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
    Table::new(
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
                Span::from(text).yellow().bold()
            } else {
                Span::from(text).green()
            };
            Cell::from(span)
        }
    }
}

fn calibration_cell(cal: Calibration) -> Cell<'static> {
    match cal {
        Calibration::Uncalibrated { .. } => Cell::from(Span::from("n/a").dark_gray()),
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
                Span::from(text).yellow().bold()
            } else {
                Span::from(text).green()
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
            Span::from("ok").green(),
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
                Span::from(format!("exhausted ({key})")).red().bold(),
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

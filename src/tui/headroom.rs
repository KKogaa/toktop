//! Headroom view: every model fleet-route may use, exhausted or ok.

use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table};

use crate::fleet::{Availability, Headroom, Until};
use crate::usage::parse_timestamp_ms;

pub fn render(frame: &mut Frame, area: Rect, headroom: &Headroom, now_ms: i64) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" toktop headroom  (h harnesses, q quit) ");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let notice_height = headroom.notices.len() as u16;
    let [table_area, notice_area] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(notice_height)]).areas(inner);

    let rows = headroom.models.iter().map(|m| {
        let (state, marked, until, reason) = match &m.availability {
            Availability::Ok => (Span::from("ok").green(), String::new(), String::new(), ""),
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
                    mark.reason.as_deref().unwrap_or(""),
                )
            }
        };
        Row::new(vec![
            Cell::from(m.harness.clone()),
            Cell::from(m.model.clone()),
            Cell::from(state),
            Cell::from(marked),
            Cell::from(until),
            Cell::from(reason.to_owned()),
        ])
    });
    let table = Table::new(
        rows,
        [
            Constraint::Length(12),
            Constraint::Length(22),
            Constraint::Length(24),
            Constraint::Length(38),
            Constraint::Length(26),
            Constraint::Min(10),
        ],
    )
    .header(
        Row::new(vec![
            "harness", "model", "state", "marked", "until", "reason",
        ])
        .bold(),
    );
    frame.render_widget(table, table_area);

    let notices: Vec<Line> = headroom
        .notices
        .iter()
        .map(|n| Line::from(n.as_str()).yellow())
        .collect();
    frame.render_widget(Paragraph::new(notices), notice_area);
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

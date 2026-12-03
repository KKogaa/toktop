//! Route view: which model `fleet-route` would pick for each role right now and the fallback
//! chain behind it.

use ratatui::prelude::*;
use ratatui::widgets::{Cell, Paragraph, Row, Table};

use super::chrome::{self, Key};
use super::theme::{self, Tone};
use crate::usage::Window;

use super::headroom::wrap;
use crate::fleet::{CandidateStatus, RoleRoute, RouteCandidate, RoutePreview};

/// Draw the route preview view.
const ROUTE_KEYS: &[Key] = &[
    Key::new("1-5", "window", 3),
    Key::new("r", "back", 2),
    Key::new("h", "headroom", 3),
    Key::new("p", "projects", 3),
    Key::new("?", "help", 1),
    Key::new("q", "quit", 0),
];

pub fn render(frame: &mut Frame, area: Rect, preview: &RoutePreview, window: Window) {
    let inner = chrome::frame(frame, area, "route", window, ROUTE_KEYS);

    let width = usize::from(inner.width.max(1));
    let notices: Vec<Line> = preview
        .notices
        .iter()
        .flat_map(|n| wrap(n, width))
        .map(|l| Line::from(l).style(theme::style(Tone::Warn)))
        .collect();
    let notice_height = notices.len();
    let notices = Paragraph::new(notices);

    let [body_area, footer_area, notice_area] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(notice_height as u16),
    ])
    .areas(inner);

    if preview.roles.is_empty() && preview.models_loaded {
        frame.render_widget(
            Paragraph::new("no roles configured in fleet-models.json")
                .style(theme::style(Tone::Muted)),
            body_area,
        );
    } else {
        frame.render_widget(table(preview), body_area);
    }

    frame.render_widget(
        Paragraph::new("reloads fleet-route state on every refresh; press r to return")
            .style(theme::style(Tone::Muted)),
        footer_area,
    );
    frame.render_widget(notices, notice_area);
}

fn table(preview: &RoutePreview) -> Table<'static> {
    let rows: Vec<Row> = preview.roles.iter().map(role_row).collect();
    Table::new(
        rows,
        [
            Constraint::Length(12),
            Constraint::Length(34),
            Constraint::Fill(3),
            Constraint::Fill(2),
        ],
    )
    .header(Row::new(["role", "picked", "fallback chain", "skipped"]).bold())
}

fn role_row(route: &RoleRoute) -> Row<'static> {
    let picked_cell = match route.picked() {
        Some(cand) => Cell::from(Span::styled(cand.label(), theme::style(Tone::Ok).bold())),
        None => Cell::from(Span::styled(
            "no eligible model",
            theme::style(Tone::Exhausted),
        )),
    };

    let fallback_cell = match route.picked() {
        Some(_) => format_fallback_chain(route),
        None => Cell::from(Span::styled("none", theme::style(Tone::Warn))),
    };

    let skipped_cell = format_skipped(route);

    let role_cell = if route.has_no_eligible() {
        Cell::from(Span::styled(route.role.clone(), theme::style(Tone::Warn)))
    } else {
        Cell::from(route.role.clone())
    };

    Row::new(vec![role_cell, picked_cell, fallback_cell, skipped_cell])
}

fn format_fallback_chain(route: &RoleRoute) -> Cell<'static> {
    let fallbacks: Vec<&RouteCandidate> = route.fallback_chain().collect();
    if fallbacks.is_empty() {
        return Cell::from(Span::styled("none", theme::style(Tone::Muted)));
    }
    let mut spans = Vec::new();
    for (idx, cand) in fallbacks.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::styled(" -> ", theme::style(Tone::Muted)));
        }
        match &cand.status {
            CandidateStatus::Skipped { .. } => {
                spans.push(Span::styled(
                    format!("{} [exhausted]", cand.label()),
                    theme::style(Tone::Muted),
                ));
            }
            CandidateStatus::Fallback | CandidateStatus::Picked => {
                spans.push(Span::from(cand.label()));
            }
        }
    }
    Cell::from(Line::from(spans))
}

fn format_skipped(route: &RoleRoute) -> Cell<'static> {
    let skipped: Vec<String> = route
        .skipped_before_pick()
        .map(|cand| {
            let reason = match &cand.status {
                CandidateStatus::Skipped { reason } => short_reason(reason),
                _ => String::new(),
            };
            if reason.is_empty() {
                cand.label()
            } else {
                format!("{} ({reason})", cand.label())
            }
        })
        .collect();
    if skipped.is_empty() {
        return Cell::from(Span::styled("-", theme::style(Tone::Muted)));
    }
    let text = skipped.join(", ");
    if route.has_no_eligible() {
        Cell::from(Span::styled(text, theme::style(Tone::Warn)))
    } else {
        Cell::from(Span::styled(text, theme::style(Tone::Muted)))
    }
}

fn short_reason(reason: &str) -> String {
    if let Some(pool) = reason.strip_suffix(")").and_then(|_| {
        reason
            .split_once(" pool marked exhausted")
            .map(|(pool, _)| pool)
    }) {
        return format!("{pool} pool exhausted");
    }
    if reason.starts_with("marked exhausted") {
        return "exhausted".to_owned();
    }
    reason.to_owned()
}

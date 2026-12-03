//! Route view: which model `fleet-route` would pick for each role right now and the fallback
//! chain behind it.

use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table};

use super::headroom::wrap;
use crate::fleet::{CandidateStatus, RoleRoute, RouteCandidate, RoutePreview};

/// Draw the route preview view.
pub fn render(frame: &mut Frame, area: Rect, preview: &RoutePreview) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" toktop route ")
        .title_bottom(format!(" {} ", super::key_hint()));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let width = usize::from(inner.width.max(1));
    let notices: Vec<Line> = preview
        .notices
        .iter()
        .flat_map(|n| wrap(n, width))
        .map(|l| Line::from(l).yellow())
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
            Paragraph::new("no roles configured in fleet-models.json").dark_gray(),
            body_area,
        );
    } else {
        frame.render_widget(table(preview), body_area);
    }

    frame.render_widget(
        Paragraph::new("reloads fleet-route state on every refresh; press r to return").dark_gray(),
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
        Some(cand) => Cell::from(Span::from(cand.label()).green().bold()),
        None => Cell::from(Span::from("no eligible model").red().bold()),
    };

    let fallback_cell = match route.picked() {
        Some(_) => format_fallback_chain(route),
        None => Cell::from(Span::from("none").yellow()),
    };

    let skipped_cell = format_skipped(route);

    let role_cell = if route.has_no_eligible() {
        Cell::from(Span::from(route.role.clone()).yellow().bold())
    } else {
        Cell::from(route.role.clone())
    };

    Row::new(vec![role_cell, picked_cell, fallback_cell, skipped_cell])
}

fn format_fallback_chain(route: &RoleRoute) -> Cell<'static> {
    let fallbacks: Vec<&RouteCandidate> = route.fallback_chain().collect();
    if fallbacks.is_empty() {
        return Cell::from(Span::from("none").dark_gray());
    }
    let mut spans = Vec::new();
    for (idx, cand) in fallbacks.iter().enumerate() {
        if idx > 0 {
            spans.push(Span::from(" -> ").dark_gray());
        }
        match &cand.status {
            CandidateStatus::Skipped { .. } => {
                spans.push(Span::from(format!("{} [exhausted]", cand.label())).dark_gray());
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
        return Cell::from(Span::from("-").dark_gray());
    }
    let text = skipped.join(", ");
    if route.has_no_eligible() {
        Cell::from(Span::from(text).yellow())
    } else {
        Cell::from(Span::from(text).dark_gray())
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

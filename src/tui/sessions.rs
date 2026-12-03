//! Project sessions drill-down view: lists a project's sessions or shows a single session directly.

use std::path::Path;

use ratatui::prelude::*;
use ratatui::widgets::{Cell, Paragraph, Row, Table, TableState, Wrap};

use super::chrome::{self, Key};
use super::theme::{self, Tone};

use crate::pricing::Prices;
use crate::sources::{CollectedSource, Harness};
use crate::tui::overview::format_tokens;
use crate::tui::projects::ProjectDrilldown;
use crate::usage::{usage_by_session_in_window_grouped, SessionUsage, Window};

const LIST_KEYS: &[Key] = &[
    Key::new("Esc", "back", 0),
    Key::new("j/k", "select", 1),
    Key::new("Enter", "details", 1),
    Key::new("1-5", "window", 2),
    Key::new("?", "help", 1),
    Key::new("q", "quit", 0),
];
const DETAIL_KEYS: &[Key] = &[
    Key::new("Esc", "back", 0),
    Key::new("1-5", "window", 2),
    Key::new("?", "help", 1),
    Key::new("q", "quit", 0),
];

/// Format an RFC3339 timestamp as `YYYY-MM-DD HH:MM` for compact display.
pub fn format_start_time(timestamp: &str) -> String {
    let bytes = timestamp.as_bytes();
    if bytes.len() >= 16
        && bytes[..16].is_ascii()
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && matches!(bytes[10], b'T' | b't')
        && bytes[13] == b':'
    {
        format!("{} {}", &timestamp[..10], &timestamp[11..16])
    } else if timestamp.is_empty() {
        "-".to_owned()
    } else {
        timestamp.to_owned()
    }
}

/// Format a session's model list compactly for the table (`model` or `model (+N)`).
pub fn format_models(models: &[String]) -> String {
    match models {
        [] => "-".to_owned(),
        [single] => single.clone(),
        [first, rest @ ..] => format!("{first} (+{})", rest.len()),
    }
}

/// Format a session's estimated USD cost (`$1.25`, `$1.25*`, or `n/a`).
pub fn format_cost(session: &SessionUsage) -> String {
    match session.cost_usd {
        Some(usd) if session.unpriced_models.is_empty() => format!("${usd:.2}"),
        Some(usd) => format!("${usd:.2}*"),
        None => "n/a".to_owned(),
    }
}

/// Resolve the selected session index in `sessions`, falling back to `0` when non-empty.
pub fn selected_index(
    sessions: &[SessionUsage],
    selected: Option<&(String, Harness)>,
) -> Option<usize> {
    if sessions.is_empty() {
        return None;
    }
    selected
        .and_then(|(id, harness)| {
            sessions
                .iter()
                .position(|s| s.session == *id && s.harness == *harness)
        })
        .or(Some(0))
}

/// Draw the sessions view (or single-session detail) for `drilldown`.
pub fn render_with_pricing(
    frame: &mut Frame,
    area: Rect,
    window: Window,
    collected: Option<&[CollectedSource]>,
    drilldown: &ProjectDrilldown,
    pricing_path: &Path,
    now_ms: i64,
) {
    let (prices, notice) = Prices::load_or_builtin(pricing_path);
    let sessions = collected.map(|c| {
        usage_by_session_in_window_grouped(
            c,
            window,
            now_ms,
            Some(&drilldown.project),
            drilldown.grouping,
            &prices,
        )
    });

    let direct_session = sessions.as_deref().and_then(|list| {
        if let Some((id, harness)) = &drilldown.detail_session {
            list.iter()
                .find(|s| s.session == *id && s.harness == *harness)
        } else if list.len() == 1 {
            Some(&list[0])
        } else {
            None
        }
    });

    let (title, keys) = if direct_session.is_some() {
        (format!("session: {}", drilldown.project), DETAIL_KEYS)
    } else {
        (format!("sessions: {}", drilldown.project), LIST_KEYS)
    };

    let body_area = chrome::frame(frame, area, &title, window, keys);

    let body_area = match notice {
        Some(notice) => {
            let width = usize::from(body_area.width.max(1));
            let lines = notice.chars().count().div_ceil(width).clamp(1, 2) as u16;
            let [body, notice_area] =
                Layout::vertical([Constraint::Min(1), Constraint::Length(lines)]).areas(body_area);
            frame.render_widget(
                Paragraph::new(Span::styled(notice, theme::style(Tone::Warn)))
                    .wrap(Wrap { trim: true }),
                notice_area,
            );
            body
        }
        None => body_area,
    };

    let Some(sessions) = sessions.as_deref() else {
        frame.render_widget(Paragraph::new("collecting usage..."), body_area);
        return;
    };

    if let Some(session) = direct_session {
        render_detail(frame, body_area, session);
        return;
    }

    if sessions.is_empty() {
        let text = vec![
            Line::from(format!(
                "No sessions for {} in {window}.",
                drilldown.project
            )),
            Line::default(),
            Line::from("Switch windows (1-5, [ ]) or press Esc to return to projects."),
        ];
        frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), body_area);
        return;
    }

    let mut table_state = TableState::default().with_selected(selected_index(
        sessions,
        drilldown.selected_session.as_ref(),
    ));
    let has_unpriced = sessions.iter().any(|s| !s.unpriced_models.is_empty());
    if has_unpriced && body_area.height > 2 {
        let [table_area, note_area] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(body_area);
        frame.render_stateful_widget(sessions_table(sessions), table_area, &mut table_state);
        frame.render_widget(
            Paragraph::new(
                Line::from("est. cost from prices; n/a = unpriced; * excludes unpriced")
                    .style(theme::style(Tone::Muted)),
            ),
            note_area,
        );
    } else {
        frame.render_stateful_widget(sessions_table(sessions), body_area, &mut table_state);
    }
}

fn sessions_table(sessions: &[SessionUsage]) -> Table<'static> {
    let rows = sessions.iter().map(|session| {
        Row::new(vec![
            Cell::from(format_start_time(&session.start_time)),
            Cell::from(session.harness.name()),
            Cell::from(format_models(&session.models)),
            Cell::from(Line::from(format_tokens(session.totals.total())).right_aligned()),
            Cell::from(Line::from(format_cost(session)).right_aligned()),
        ])
    });
    let numeric = |s: &'static str| Cell::from(Line::from(s).right_aligned());
    Table::new(
        rows.collect::<Vec<_>>(),
        [
            Constraint::Length(16),
            Constraint::Length(11),
            Constraint::Min(8),
            Constraint::Length(8),
            Constraint::Length(9),
        ],
    )
    .header(
        Row::new(vec![
            Cell::from("start"),
            Cell::from("harness"),
            Cell::from("model"),
            numeric("tokens"),
            numeric("est. cost"),
        ])
        .bold(),
    )
    .row_highlight_style(theme::style(Tone::Selected))
    .highlight_symbol("> ")
}

fn render_detail(frame: &mut Frame, area: Rect, session: &SessionUsage) {
    let start = format_start_time(&session.start_time);
    let last = format_start_time(&session.last_activity);
    let time_line = if last != start && last != "-" {
        format!("{start}  (last {last})")
    } else {
        start
    };
    let models = if session.models.is_empty() {
        "-".to_owned()
    } else {
        session.models.join(", ")
    };
    let session_id = if session.session.trim().is_empty() {
        "(unknown)"
    } else {
        &session.session
    };
    let totals = session.totals;
    let tokens_line = format!(
        "{}  (in {}, out {}, rd {}, wr {})",
        format_tokens(totals.total()),
        format_tokens(totals.input),
        format_tokens(totals.output),
        format_tokens(totals.cache_read),
        format_tokens(totals.cache_write),
    );

    let field = |label: &'static str, value: String| {
        Line::from(vec![
            Span::from(format!("{label:<10}")).bold(),
            Span::from(value),
        ])
    };
    let lines = vec![
        field("session", session_id.to_owned()),
        field("start", time_line),
        field("harness", session.harness.name().to_owned()),
        field("model", models),
        field("tokens", tokens_line),
        field("est. cost", format_cost(session)),
    ];

    let has_unpriced = !session.unpriced_models.is_empty();
    if has_unpriced && area.height > lines.len() as u16 {
        let [detail_area, note_area] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
        frame.render_widget(
            Paragraph::new(lines).wrap(Wrap { trim: false }),
            detail_area,
        );
        frame.render_widget(
            Paragraph::new(
                Line::from("est. cost from prices; n/a = unpriced; * excludes unpriced")
                    .style(theme::style(Tone::Muted)),
            ),
            note_area,
        );
    } else {
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
    }
}

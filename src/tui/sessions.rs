//! Project sessions drill-down view: lists a project's sessions or shows a single session directly.

use std::path::Path;

use ratatui::prelude::*;
use ratatui::widgets::{Cell, Paragraph, Row, Table, TableState, Wrap};

use super::chrome::{self, Key};
use super::theme::{self, Tone};

use crate::cache::{hit_ratio, CacheFields};
use crate::pricing::Prices;
use crate::sources::{CollectedSource, Harness};
use crate::tui::overview::format_tokens;
use crate::tui::projects::{harness_tag, ProjectDrilldown};
use crate::usage::{parse_timestamp_ms, usage_by_session_in_window_grouped, SessionUsage, Window};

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

/// Sessions of the drill-down's project (all worktrees of a repo under repo grouping),
/// newest start first. Shared with `projects.rs` so selection follows the displayed order.
pub fn session_list(
    collected: &[CollectedSource],
    window: Window,
    now_ms: i64,
    drilldown: &ProjectDrilldown,
    prices: &Prices,
) -> Vec<SessionUsage> {
    let mut list = usage_by_session_in_window_grouped(
        collected,
        window,
        now_ms,
        Some(&drilldown.project),
        drilldown.grouping,
        prices,
    );
    list.sort_by_key(|s| std::cmp::Reverse(parse_timestamp_ms(&s.start_time)));
    list
}

/// Cache hit ratio as a whole percent, or `n/a` when the harness does not report cache reads.
pub fn format_cache(session: &SessionUsage) -> String {
    if !CacheFields::of(session.harness).read {
        return "n/a".to_owned();
    }
    hit_ratio(&session.totals).map_or_else(
        || "n/a".to_owned(),
        |ratio| format!("{:.0}%", ratio * 100.0),
    )
}

/// Keep the head of `text` within `width` columns, marking the cut with a trailing `…`.
fn shorten(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(width.saturating_sub(1)).collect();
    if width > 0 {
        out.push('…');
    }
    out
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
    let sessions = collected.map(|c| session_list(c, window, now_ms, drilldown, &prices));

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

    let selected = selected_index(sessions, drilldown.selected_session.as_ref());
    let mut table_state = TableState::default().with_selected(selected);
    let has_unpriced = sessions.iter().any(|s| !s.unpriced_models.is_empty());
    let note_h = u16::from(has_unpriced && body_area.height > 6);
    let details_h = if body_area.height > 5 { 2 } else { 0 };
    let [table_area, details_area, note_area] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(details_h),
        Constraint::Length(note_h),
    ])
    .areas(body_area);
    frame.render_stateful_widget(
        sessions_table(sessions, table_area.width),
        table_area,
        &mut table_state,
    );
    if let Some(session) = selected.map(|i| &sessions[i]) {
        render_selected_line(frame, details_area, session);
    }
    if note_h > 0 {
        frame.render_widget(
            Paragraph::new(
                Line::from("est. cost from prices; n/a = unpriced; * excludes unpriced")
                    .style(theme::style(Tone::Muted)),
            ),
            note_area,
        );
    }
}

/// Full session id and models of the highlighted row, since the table shortens both.
fn render_selected_line(frame: &mut Frame, area: Rect, session: &SessionUsage) {
    if area.height == 0 {
        return;
    }
    let id = if session.session.trim().is_empty() {
        "(unknown)"
    } else {
        &session.session
    };
    let models = if session.models.is_empty() {
        "-".to_owned()
    } else {
        session.models.join(", ")
    };
    let lines = vec![
        Line::from(vec![
            Span::styled("session ", theme::style(Tone::Muted)),
            Span::from(id.to_owned()),
        ]),
        Line::from(vec![
            Span::styled("models  ", theme::style(Tone::Muted)),
            Span::from(models),
        ]),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), area);
}

const START_W: u16 = 11;
const TAG_W: u16 = 3;
const TOKENS_W: u16 = 7;
const COST_W: u16 = 8;
const CACHE_W: u16 = 5;
const HIGHLIGHT_W: u16 = 2;
const COLUMN_GAPS: u16 = 6;

/// `MM-DD HH:MM` of a start time (the window already bounds the year).
fn short_start(timestamp: &str) -> String {
    let full = format_start_time(timestamp);
    if full.len() == 16 && full.is_char_boundary(5) {
        full[5..].to_owned()
    } else {
        full
    }
}

fn sessions_table(sessions: &[SessionUsage], width: u16) -> Table<'static> {
    let flex = width
        .saturating_sub(HIGHLIGHT_W + START_W + TAG_W + TOKENS_W + COST_W + CACHE_W + COLUMN_GAPS)
        .max(10);
    let id_w = (flex * 2 / 5).max(4);
    let model_w = flex.saturating_sub(id_w).max(4);
    let rows = sessions.iter().map(|session| {
        Row::new(vec![
            Cell::from(short_start(&session.start_time)),
            Cell::from(harness_tag(session.harness)),
            Cell::from(shorten(&session.session, usize::from(id_w))),
            Cell::from(shorten(
                &format_models(&session.models),
                usize::from(model_w),
            )),
            Cell::from(Line::from(format_tokens(session.totals.total())).right_aligned()),
            Cell::from(Line::from(format_cost(session)).right_aligned()),
            Cell::from(Line::from(format_cache(session)).right_aligned()),
        ])
    });
    let numeric = |s: &'static str| Cell::from(Line::from(s).right_aligned());
    Table::new(
        rows.collect::<Vec<_>>(),
        [
            Constraint::Length(START_W),
            Constraint::Length(TAG_W),
            Constraint::Length(id_w),
            Constraint::Length(model_w),
            Constraint::Length(TOKENS_W),
            Constraint::Length(COST_W),
            Constraint::Length(CACHE_W),
        ],
    )
    .header(
        Row::new(vec![
            Cell::from("start"),
            Cell::from("h"),
            Cell::from("session"),
            Cell::from("model"),
            numeric("tokens"),
            numeric("cost"),
            numeric("cache"),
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

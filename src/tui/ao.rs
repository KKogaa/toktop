//! Agent Orchestrator (`ao`) sessions view: list of sessions with responsive columns and
//! Enter drill-down into full session details (agent, harness/plan, models + effort + source,
//! feature/branch/issue/PRs, tokens, and estimated cost).

use std::cell::Cell;

use ratatui::prelude::*;
use ratatui::widgets::{Cell as TableCell, Paragraph, Row, Table, TableState};

use super::chrome::{self, Key};
use super::headroom::wrap;
use super::overview::format_tokens;
use super::theme::{self, Tone};
use crate::ao::{format_feature_short, AoReport, AoSession, ModelObservation};
use crate::usage::Window;

const LIST_KEYS: &[Key] = &[
    Key::new("j/k", "select", 2),
    Key::new("Enter", "details", 1),
    Key::new("1-5", "window", 3),
    Key::new("a", "back", 2),
    Key::new("?", "help", 1),
    Key::new("q", "quit", 0),
];

const DETAIL_KEYS: &[Key] = &[
    Key::new("Esc", "list", 1),
    Key::new("j/k", "scroll", 2),
    Key::new("1-5", "window", 3),
    Key::new("?", "help", 1),
    Key::new("q", "quit", 0),
];

const WIDE_MIN_WIDTH: u16 = 78;

/// Selection, open detail view, and scroll state for the `ao` view.
#[derive(Debug, Clone, Default)]
pub struct AoState {
    pub selected: usize,
    pub open: bool,
    pub scroll: usize,
    sessions: Cell<usize>,
    max_scroll: Cell<usize>,
}

impl AoState {
    pub fn move_up(&mut self) {
        if self.open {
            self.scroll = self.scroll.saturating_sub(1);
        } else {
            self.selected = self.selected.saturating_sub(1);
        }
    }

    pub fn move_down(&mut self) {
        if self.open {
            self.scroll = (self.scroll + 1).min(self.max_scroll.get());
        } else {
            let last = self.sessions.get().saturating_sub(1);
            self.selected = (self.selected + 1).min(last);
        }
    }

    pub fn select(&mut self) {
        if self.sessions.get() > 0 {
            self.open = true;
            self.scroll = 0;
        }
    }

    /// Close details; returns `true` when it consumed the back navigation.
    pub fn go_back(&mut self) -> bool {
        let was_open = self.open;
        self.open = false;
        self.scroll = 0;
        was_open
    }

    pub fn reset(&mut self) {
        self.go_back();
    }
}

pub fn render_state(
    frame: &mut Frame,
    area: Rect,
    report: &AoReport,
    window: Window,
    offline: bool,
    state: &AoState,
) {
    state.sessions.set(report.sessions.len());
    let selected = state.selected.min(report.sessions.len().saturating_sub(1));
    let open_session = state.open.then(|| report.sessions.get(selected)).flatten();

    let title = match open_session {
        Some(session) => format!("ao: {}", session.id),
        None => {
            if offline {
                "ao [offline]".to_owned()
            } else if report.stale {
                "ao [stale]".to_owned()
            } else {
                "ao".to_owned()
            }
        }
    };
    let keys = if open_session.is_some() {
        DETAIL_KEYS
    } else {
        LIST_KEYS
    };
    let inner = chrome::frame(frame, area, &title, window, keys);
    let width = usize::from(inner.width.max(1));

    let notice_lines: Vec<Line> = report
        .error
        .as_deref()
        .map(|err| {
            wrap(&format!("warning: {err}"), width)
                .into_iter()
                .map(|l| Line::from(l).style(theme::style(Tone::Warn)))
                .collect()
        })
        .unwrap_or_default();
    let notice_height = notice_lines.len().min(usize::from(inner.height)) as u16;
    let [body, notice_area] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(notice_height)]).areas(inner);
    if notice_height > 0 {
        frame.render_widget(Paragraph::new(notice_lines), notice_area);
    }

    if let Some(session) = open_session {
        let lines = detail_lines(session, width);
        let max_scroll = lines.len().saturating_sub(usize::from(body.height));
        state.max_scroll.set(max_scroll);
        let scroll = state.scroll.min(max_scroll) as u16;
        frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), body);
    } else if report.sessions.is_empty() {
        frame.render_widget(
            Paragraph::new("no ao sessions found").style(theme::style(Tone::Muted)),
            body,
        );
    } else {
        render_table(frame, body, &report.sessions, selected);
    }
}

fn render_table(frame: &mut Frame, area: Rect, sessions: &[AoSession], selected: usize) {
    let wide = area.width >= WIDE_MIN_WIDTH;
    let header_style = theme::style(Tone::Muted).bold();

    let (header, rows, widths): (Row, Vec<Row>, Vec<Constraint>) = if wide {
        let header = Row::new([
            TableCell::from("session"),
            TableCell::from("agent"),
            TableCell::from("model"),
            TableCell::from("feature"),
            TableCell::from(Line::from("tokens").right_aligned()),
            TableCell::from(Line::from("cost").right_aligned()),
        ])
        .style(header_style);

        let rows = sessions
            .iter()
            .map(|s| {
                Row::new([
                    TableCell::from(truncate(&s.id, 13)),
                    TableCell::from(truncate(s.agent.as_deref().unwrap_or("-"), 10)),
                    TableCell::from(truncate(&format_models_short(&s.models), 19)),
                    TableCell::from(truncate(&format_feature_short(&s.feature), 18)),
                    TableCell::from(
                        Line::from(if s.totals.total() == 0 {
                            "-".to_owned()
                        } else {
                            format_tokens(s.totals.total())
                        })
                        .right_aligned(),
                    ),
                    TableCell::from(Line::from(format_cost(s.cost_usd)).right_aligned()),
                ])
            })
            .collect();

        let widths = vec![
            Constraint::Length(13),
            Constraint::Length(10),
            Constraint::Length(19),
            Constraint::Min(18),
            Constraint::Length(7),
            Constraint::Length(7),
        ];
        (header, rows, widths)
    } else {
        let header = Row::new([
            TableCell::from("session"),
            TableCell::from("agent"),
            TableCell::from("model"),
            TableCell::from(Line::from("cost").right_aligned()),
        ])
        .style(header_style);

        let rows = sessions
            .iter()
            .map(|s| {
                Row::new([
                    TableCell::from(truncate(&s.id, 13)),
                    TableCell::from(truncate(s.agent.as_deref().unwrap_or("-"), 10)),
                    TableCell::from(truncate(&format_models_short(&s.models), 27)),
                    TableCell::from(Line::from(format_cost(s.cost_usd)).right_aligned()),
                ])
            })
            .collect();

        let widths = vec![
            Constraint::Length(13),
            Constraint::Length(10),
            Constraint::Min(27),
            Constraint::Length(7),
        ];
        (header, rows, widths)
    };

    let table = Table::new(rows, widths)
        .header(header)
        .column_spacing(1)
        .row_highlight_style(theme::style(Tone::Selected));
    let mut table_state = TableState::default().with_selected(Some(selected));
    frame.render_stateful_widget(table, area, &mut table_state);
}

fn detail_lines(session: &AoSession, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    push_kv(
        &mut lines,
        "session",
        &format!("{} ({})", session.id, session.status),
        width,
    );
    push_kv(
        &mut lines,
        "project",
        session.project.as_deref().unwrap_or("-"),
        width,
    );
    push_kv(
        &mut lines,
        "agent",
        session.agent.as_deref().unwrap_or("-"),
        width,
    );
    push_kv(
        &mut lines,
        "harness",
        session.harness.as_deref().unwrap_or("-"),
        width,
    );
    push_kv(
        &mut lines,
        "plan",
        session.plan.as_deref().unwrap_or("-"),
        width,
    );
    if session.models.is_empty() {
        push_kv(&mut lines, "models", "-", width);
    } else {
        for (idx, obs) in session.models.iter().enumerate() {
            let label = if idx == 0 { "models" } else { "" };
            push_kv(&mut lines, label, &obs.display_with_source(), width);
        }
    }
    push_kv(
        &mut lines,
        "feature",
        session.feature.name.as_deref().unwrap_or("-"),
        width,
    );
    let branch_text = match (&session.feature.branch, session.feature.issue) {
        (Some(b), Some(issue)) => format!("{b} (#{issue})"),
        (Some(b), None) => b.clone(),
        (None, Some(issue)) => format!("#{issue}"),
        (None, None) => "-".to_owned(),
    };
    push_kv(&mut lines, "branch", &branch_text, width);
    let prs_text = if session.feature.prs.is_empty() {
        "-".to_owned()
    } else {
        session
            .feature
            .prs
            .iter()
            .map(|pr| {
                let mut meta = Vec::new();
                if let Some(ci) = &pr.ci {
                    meta.push(format!("ci:{ci}"));
                }
                if let Some(rev) = &pr.review {
                    meta.push(format!("review:{rev}"));
                }
                if meta.is_empty() {
                    format!("PR #{}", pr.number)
                } else {
                    format!("PR #{} ({})", pr.number, meta.join(", "))
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    push_kv(&mut lines, "prs", &prs_text, width);
    push_kv(
        &mut lines,
        "activity",
        session.last_activity.as_deref().unwrap_or("-"),
        width,
    );
    let tokens_text = if session.totals.total() == 0 {
        "-".to_owned()
    } else {
        format!(
            "{} (in {}, out {}, cache {}/{})",
            format_tokens(session.totals.total()),
            format_tokens(session.totals.input),
            format_tokens(session.totals.output),
            format_tokens(session.totals.cache_read),
            format_tokens(session.totals.cache_write),
        )
    };
    push_kv(&mut lines, "tokens", &tokens_text, width);
    push_kv(&mut lines, "cost", &format_cost(session.cost_usd), width);
    lines
}

fn push_kv(lines: &mut Vec<Line<'static>>, label: &str, value: &str, width: usize) {
    const LABEL_WIDTH: usize = 10;
    let value_width = width.saturating_sub(LABEL_WIDTH).max(10);
    let wrapped = wrap(value, value_width);
    for (i, part) in wrapped.into_iter().enumerate() {
        let key = if i == 0 { label } else { "" };
        lines.push(Line::from(vec![
            Span::styled(format!("{key:<LABEL_WIDTH$}"), theme::style(Tone::Muted)),
            Span::raw(part),
        ]));
    }
}

fn format_models_short(models: &[ModelObservation]) -> String {
    if models.is_empty() {
        return "-".to_owned();
    }
    models
        .iter()
        .map(ModelObservation::display_short)
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_cost(cost: Option<f64>) -> String {
    cost.map(|c| format!("${c:.2}"))
        .unwrap_or_else(|| "-".to_owned())
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = text.chars().take(keep).collect();
    out.push('…');
    out
}

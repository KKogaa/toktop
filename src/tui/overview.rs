//! Overview: tokens by harness and model for the selected window.

use std::collections::HashSet;
use std::path::Path;

use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, Wrap};

use crate::pricing::{config_path, Prices};
use crate::sources::{CollectedSource, Harness, Roots, Status};
use crate::usage::{UsageTotals, Window};

/// One line of the overview table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverviewRow {
    Model {
        harness: Harness,
        model: String,
        totals: UsageTotals,
    },
    Total {
        harness: Harness,
        totals: UsageTotals,
    },
    /// A harness with nothing to list in this window: not found, unreadable, or idle.
    Status { harness: Harness, note: String },
}

/// Rows grouped by harness: its models (sorted by id), then its total; a status row
/// instead when it has no usage in `window`.
pub fn rows(collected: &[CollectedSource], window: Window, now_ms: i64) -> Vec<OverviewRow> {
    let mut rows = Vec::new();
    for source in collected {
        let status = source.status_for_window(window, now_ms);
        let harness = source.harness;
        let note = match status.status {
            Status::NotFound => Some("not found".to_owned()),
            Status::UnsupportedSchema => Some(match &status.hint {
                Some(hint) => format!("unsupported schema: {hint}"),
                None => "unsupported schema".to_owned(),
            }),
            Status::Found if status.usage.is_empty() => Some(format!("no usage in {window}")),
            Status::Found => None,
        };
        if let Some(note) = note {
            rows.push(OverviewRow::Status { harness, note });
            continue;
        }
        rows.extend(status.usage.into_iter().map(|m| OverviewRow::Model {
            harness,
            model: m.model,
            totals: UsageTotals {
                input: m.input,
                output: m.output,
                cache_read: m.cache_read,
                cache_write: m.cache_write,
            },
        }));
        rows.push(OverviewRow::Total {
            harness,
            totals: status.totals,
        });
    }
    rows
}

/// True when no harness produced a single usage event, in any window.
pub fn has_no_data(collected: &[CollectedSource]) -> bool {
    collected.iter().all(|source| source.events.is_empty())
}

/// Empty-state text: each harness's status and every path searched for it.
pub fn empty_state(collected: &[CollectedSource], roots: &Roots) -> Vec<String> {
    let mut lines = vec!["No usage data found. Searched:".to_owned()];
    for source in collected {
        let state = match source.status {
            Status::Found => "found, but no usage events".to_owned(),
            Status::NotFound => "not found".to_owned(),
            Status::UnsupportedSchema => match &source.hint {
                Some(hint) => format!("unsupported schema: {hint}"),
                None => "unsupported schema".to_owned(),
            },
        };
        lines.push(String::new());
        lines.push(format!("{}: {state}", source.harness.name()));
        let paths = if source.paths.is_empty() {
            roots.candidates(source.harness)
        } else {
            source.paths.clone()
        };
        lines.extend(paths.iter().map(|p| format!("  {}", p.display())));
    }
    lines
}

/// `999` -> `999`, `12_345` -> `12.3k`, `4_200_000` -> `4.2M`: fits a 9-wide column.
pub fn format_tokens(n: u64) -> String {
    match n {
        0..=9_999 => n.to_string(),
        10_000..=999_999 => format!("{:.1}k", n as f64 / 1e3),
        1_000_000..=999_999_999 => format!("{:.1}M", n as f64 / 1e6),
        _ => format!("{:.1}B", n as f64 / 1e9),
    }
}

/// Draw the overview. `collected` is `None` until the first collection finishes.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    window: Window,
    collected: Option<&[CollectedSource]>,
    stale: &HashSet<Harness>,
    roots: &Roots,
    now_ms: i64,
) {
    let pricing_path = config_path(roots);
    render_inner(
        frame,
        area,
        window,
        collected,
        stale,
        roots,
        &pricing_path,
        now_ms,
    );
}

/// [`render`] with an explicit `pricing.toml` path instead of one resolved from the environment.
pub fn render_with_pricing(
    frame: &mut Frame,
    area: Rect,
    window: Window,
    collected: Option<&[CollectedSource]>,
    roots: &Roots,
    pricing_path: &Path,
    now_ms: i64,
) {
    let stale = HashSet::new();
    render_inner(
        frame,
        area,
        window,
        collected,
        &stale,
        roots,
        pricing_path,
        now_ms,
    );
}

#[allow(clippy::too_many_arguments)]
fn render_inner(
    frame: &mut Frame,
    area: Rect,
    window: Window,
    collected: Option<&[CollectedSource]>,
    stale: &HashSet<Harness>,
    roots: &Roots,
    pricing_path: &Path,
    now_ms: i64,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" toktop ")
        .title_bottom(format!(" {} ", super::key_hint()));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let [tabs_area, body_area] =
        Layout::vertical([Constraint::Length(2), Constraint::Min(1)]).areas(inner);
    frame.render_widget(Paragraph::new(window_tabs(window)), tabs_area);

    // Re-read on every redraw, like the headroom view, so a fixed file shows up at once.
    let (_, notice) = Prices::load_or_builtin(pricing_path);
    let body_area = match notice {
        Some(notice) => {
            let width = usize::from(body_area.width.max(1));
            let lines = notice.chars().count().div_ceil(width).clamp(1, 2) as u16;
            let [body, notice_area] =
                Layout::vertical([Constraint::Min(1), Constraint::Length(lines)]).areas(body_area);
            frame.render_widget(
                Paragraph::new(Span::from(notice).yellow()).wrap(Wrap { trim: true }),
                notice_area,
            );
            body
        }
        None => body_area,
    };

    match collected {
        None => frame.render_widget(Paragraph::new("collecting usage..."), body_area),
        Some(collected) if has_no_data(collected) => {
            let text: Vec<Line> = empty_state(collected, roots)
                .into_iter()
                .map(|line| {
                    let is_stale_header = stale
                        .iter()
                        .any(|h| line.starts_with(&format!("{}: ", h.name())));
                    if is_stale_header {
                        Line::from(vec![
                            Span::from(line),
                            Span::from(" [stale]").yellow().bold(),
                        ])
                    } else {
                        Line::from(line)
                    }
                })
                .collect();
            frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), body_area);
        }
        Some(collected) => {
            frame.render_widget(table(&rows(collected, window, now_ms), stale), body_area)
        }
    }
}

fn window_tabs(selected: Window) -> Line<'static> {
    let mut spans = vec![Span::from("window ")];
    for window in Window::ALL {
        let label = format!(" {window} ");
        spans.push(if window == selected {
            Span::from(label).reversed().bold()
        } else {
            Span::from(label)
        });
    }
    Line::from(spans)
}

fn table(rows: &[OverviewRow], stale: &HashSet<Harness>) -> Table<'static> {
    let mut previous: Option<Harness> = None;
    let lines = rows.iter().map(|row| {
        let harness = match row {
            OverviewRow::Model { harness, .. }
            | OverviewRow::Total { harness, .. }
            | OverviewRow::Status { harness, .. } => *harness,
        };
        let label = if previous == Some(harness) {
            ""
        } else {
            harness.name()
        };
        previous = Some(harness);
        let is_stale = stale.contains(&harness);
        match row {
            OverviewRow::Model { model, totals, .. } => {
                Row::new(token_cells(label, model.clone(), totals))
            }
            OverviewRow::Total { totals, .. } => {
                if is_stale {
                    let mut cells = token_cells(label, String::new(), totals);
                    cells[1] = Cell::from(Line::from(vec![
                        Span::from("total "),
                        Span::from("[stale]").yellow(),
                    ]));
                    Row::new(cells).bold()
                } else {
                    Row::new(token_cells(label, "total".to_owned(), totals)).bold()
                }
            }
            OverviewRow::Status { note, .. } => {
                let status_cell = if is_stale {
                    Cell::from(Line::from(vec![
                        Span::from(note.clone()).dark_gray(),
                        Span::from(" [stale]").yellow().bold(),
                    ]))
                } else {
                    Cell::from(Span::from(note.clone()).dark_gray())
                };
                Row::new(vec![Cell::from(label), status_cell])
            }
        }
    });
    let numeric = |s: &'static str| Cell::from(Line::from(s).right_aligned());
    Table::new(
        lines.collect::<Vec<_>>(),
        [
            Constraint::Length(11),
            Constraint::Min(16),
            Constraint::Length(9),
            Constraint::Length(9),
            Constraint::Length(9),
            Constraint::Length(9),
        ],
    )
    .header(
        Row::new(vec![
            Cell::from("harness"),
            Cell::from("model"),
            numeric("input"),
            numeric("output"),
            numeric("cache rd"),
            numeric("cache wr"),
        ])
        .bold(),
    )
}

fn token_cells(harness: &'static str, model: String, totals: &UsageTotals) -> Vec<Cell<'static>> {
    let mut cells = vec![Cell::from(harness), Cell::from(model)];
    cells.extend(
        [
            totals.input,
            totals.output,
            totals.cache_read,
            totals.cache_write,
        ]
        .map(|n| Cell::from(Line::from(format_tokens(n)).right_aligned())),
    );
    cells
}

//! Projects view: usage by project sorted by tokens descending, with harness split and cost.

use std::path::Path;

use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, Wrap};

use crate::pricing::{config_path, Prices};
use crate::sources::{CollectedSource, Roots};
use crate::tui::overview::{format_tokens, has_no_data};
use crate::usage::{
    usage_by_project_in_window_with_prices, ProjectHarnessUsage, ProjectUsage, Window,
};

/// Empty-state lines when the selected window has no project usage.
pub fn empty_state(collected: &[CollectedSource], window: Window) -> Vec<String> {
    if has_no_data(collected) {
        vec![
            "No project usage found.".to_owned(),
            String::new(),
            "No usage events were found across any harness.".to_owned(),
        ]
    } else {
        vec![
            format!("No project usage in {window}."),
            String::new(),
            "Switch windows (1-5, [ ]) to inspect another period.".to_owned(),
        ]
    }
}

/// Format per-harness token counts, e.g. `claude-code 12.3k, opencode 4.5k`.
pub fn format_harness_split(harnesses: &[ProjectHarnessUsage]) -> String {
    harnesses
        .iter()
        .map(|h| format!("{} {}", h.harness.name(), format_tokens(h.totals.total())))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Format a project's estimated USD cost (`$1.25`, `$1.25*`, or `n/a`).
pub fn format_cost(project: &ProjectUsage) -> String {
    match project.cost_usd {
        Some(usd) if project.unpriced_models.is_empty() => format!("${usd:.2}"),
        Some(usd) => format!("${usd:.2}*"),
        None => "n/a".to_owned(),
    }
}

/// Draw the projects view. `collected` is `None` until the first collection finishes.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    window: Window,
    collected: Option<&[CollectedSource]>,
    roots: &Roots,
    now_ms: i64,
) {
    let pricing_path = config_path(roots);
    render_with_pricing(frame, area, window, collected, &pricing_path, now_ms);
}

/// [`render`] with an explicit `pricing.toml` path instead of one resolved from the environment.
pub fn render_with_pricing(
    frame: &mut Frame,
    area: Rect,
    window: Window,
    collected: Option<&[CollectedSource]>,
    pricing_path: &Path,
    now_ms: i64,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" toktop projects ")
        .title_bottom(format!(" {} ", super::key_hint()));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let [tabs_area, body_area] =
        Layout::vertical([Constraint::Length(2), Constraint::Min(1)]).areas(inner);
    frame.render_widget(Paragraph::new(super::window_tabs(window)), tabs_area);

    let (prices, notice) = Prices::load_or_builtin(pricing_path);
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
        Some(collected) => {
            let projects =
                usage_by_project_in_window_with_prices(collected, window, now_ms, &prices);
            if projects.is_empty() {
                let text: Vec<Line> = empty_state(collected, window)
                    .into_iter()
                    .map(Line::from)
                    .collect();
                frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), body_area);
                return;
            }
            let has_unpriced = projects.iter().any(|p| !p.unpriced_models.is_empty());
            if has_unpriced && body_area.height > 2 {
                let [table_area, note_area] =
                    Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(body_area);
                frame.render_widget(table(&projects), table_area);
                frame.render_widget(
                    Paragraph::new(
                        Line::from("est. cost from prices; n/a = unpriced; * excludes unpriced")
                            .dark_gray(),
                    ),
                    note_area,
                );
            } else {
                frame.render_widget(table(&projects), body_area);
            }
        }
    }
}

fn table(projects: &[ProjectUsage]) -> Table<'static> {
    let rows = projects.iter().map(|project| {
        Row::new(vec![
            Cell::from(project.project.clone()),
            Cell::from(Line::from(format_tokens(project.totals.total())).right_aligned()),
            Cell::from(format_harness_split(&project.harnesses)),
            Cell::from(Line::from(format_cost(project)).right_aligned()),
        ])
    });
    let numeric = |s: &'static str| Cell::from(Line::from(s).right_aligned());
    Table::new(
        rows.collect::<Vec<_>>(),
        [
            Constraint::Min(18),
            Constraint::Length(9),
            Constraint::Min(24),
            Constraint::Length(10),
        ],
    )
    .header(
        Row::new(vec![
            Cell::from("project"),
            numeric("tokens"),
            Cell::from("harnesses"),
            numeric("est. cost"),
        ])
        .bold(),
    )
}

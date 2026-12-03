//! Projects view: usage by project sorted by tokens descending, with harness split and cost.

use std::path::Path;

use ratatui::prelude::*;
use ratatui::widgets::{Cell, Paragraph, Row, Table, TableState, Wrap};

use super::chrome::{self, Key};
use super::theme::{self, Tone};

use crate::cache::{hit_ratio, CacheFields};
use crate::pricing::{config_path, Prices};
use crate::sources::{CollectedSource, Harness, Roots};
use crate::tui::overview::{format_tokens, has_no_data};
use crate::tui::sessions;
use crate::usage::{
    usage_by_project_grouped_in_window, usage_by_session_in_window_grouped, worktree_repo,
    ProjectGrouping, ProjectUsage, Window,
};

const PROJECTS_KEYS: &[Key] = &[
    Key::new("j/k", "select", 1),
    Key::new("Enter", "sessions", 1),
    Key::new("w", "worktrees", 2),
    Key::new("1-5", "window", 2),
    Key::new("p", "back", 3),
    Key::new("?", "help", 1),
    Key::new("q", "quit", 0),
];

/// Selection and drill-down state for the projects view.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProjectsState {
    /// Highlighted project name in the projects list (`None` selects the first row).
    pub selected_project: Option<String>,
    /// Whether worktrees roll up into their repo (default) or show as separate rows.
    pub grouping: ProjectGrouping,
    /// Active project drill-down, if the user pressed Enter on a project.
    pub drilldown: Option<ProjectDrilldown>,
}

/// Active drill-down into a single project's sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectDrilldown {
    /// Row key under `grouping` (see [`crate::usage::project_group`]).
    pub project: String,
    pub grouping: ProjectGrouping,
    /// Highlighted `(session_id, harness)` in the sessions list.
    pub selected_session: Option<(String, Harness)>,
    /// Explicitly opened session detail from a multi-session list.
    pub detail_session: Option<(String, Harness)>,
}

impl ProjectsState {
    pub fn move_up(&mut self, collected: &[CollectedSource], window: Window, now_ms: i64) {
        self.step(collected, window, now_ms, -1);
    }

    pub fn move_down(&mut self, collected: &[CollectedSource], window: Window, now_ms: i64) {
        self.step(collected, window, now_ms, 1);
    }

    fn projects(
        &self,
        collected: &[CollectedSource],
        window: Window,
        now_ms: i64,
    ) -> Vec<ProjectUsage> {
        usage_by_project_grouped_in_window(
            collected,
            window,
            now_ms,
            &Prices::builtin(),
            self.grouping,
        )
    }

    /// Switch between repo rollup and separate worktrees; a no-op inside a drill-down.
    pub fn toggle_grouping(&mut self) {
        if self.drilldown.is_some() {
            return;
        }
        self.grouping = match self.grouping {
            ProjectGrouping::Repo => ProjectGrouping::Worktrees,
            ProjectGrouping::Worktrees => ProjectGrouping::Repo,
        };
        self.selected_project = None;
    }

    fn step(&mut self, collected: &[CollectedSource], window: Window, now_ms: i64, delta: isize) {
        match &mut self.drilldown {
            None => {
                let projects = self.projects(collected, window, now_ms);
                let Some(current) = selected_index(&projects, self.selected_project.as_deref())
                else {
                    return;
                };
                let next = step_index(current, projects.len(), delta);
                self.selected_project = Some(projects[next].project.clone());
            }
            Some(drilldown) => {
                if drilldown.detail_session.is_some() {
                    return;
                }
                let list = usage_by_session_in_window_grouped(
                    collected,
                    window,
                    now_ms,
                    Some(&drilldown.project),
                    drilldown.grouping,
                    &Prices::builtin(),
                );
                if list.len() <= 1 {
                    return;
                }
                let Some(current) =
                    sessions::selected_index(&list, drilldown.selected_session.as_ref())
                else {
                    return;
                };
                let next = step_index(current, list.len(), delta);
                drilldown.selected_session = Some((list[next].session.clone(), list[next].harness));
            }
        }
    }

    pub fn select(&mut self, collected: &[CollectedSource], window: Window, now_ms: i64) {
        let grouping = self.grouping;
        match &mut self.drilldown {
            None => {
                let projects = self.projects(collected, window, now_ms);
                let Some(current) = selected_index(&projects, self.selected_project.as_deref())
                else {
                    return;
                };
                let project = projects[current].project.clone();
                self.selected_project = Some(project.clone());
                self.drilldown = Some(ProjectDrilldown {
                    project,
                    grouping,
                    selected_session: None,
                    detail_session: None,
                });
            }
            Some(drilldown) => {
                if drilldown.detail_session.is_some() {
                    return;
                }
                let list = usage_by_session_in_window_grouped(
                    collected,
                    window,
                    now_ms,
                    Some(&drilldown.project),
                    drilldown.grouping,
                    &Prices::builtin(),
                );
                if list.len() <= 1 {
                    return;
                }
                let Some(current) =
                    sessions::selected_index(&list, drilldown.selected_session.as_ref())
                else {
                    return;
                };
                let key = (list[current].session.clone(), list[current].harness);
                drilldown.selected_session = Some(key.clone());
                drilldown.detail_session = Some(key);
            }
        }
    }

    /// Step back one level (session detail -> sessions list -> projects list).
    /// Returns `true` when it consumed the back navigation, `false` at top level.
    pub fn go_back(&mut self) -> bool {
        let Some(drilldown) = &mut self.drilldown else {
            return false;
        };
        if drilldown.detail_session.take().is_some() {
            return true;
        }
        self.drilldown = None;
        true
    }
}

fn step_index(current: usize, len: usize, delta: isize) -> usize {
    if delta < 0 {
        current.saturating_sub(delta.unsigned_abs())
    } else {
        current.saturating_add(delta as usize).min(len - 1)
    }
}

/// Resolve the selected project index, falling back to `0` when `projects` is non-empty.
pub fn selected_index(projects: &[ProjectUsage], selected: Option<&str>) -> Option<usize> {
    if projects.is_empty() {
        return None;
    }
    selected
        .and_then(|name| projects.iter().position(|p| p.project == name))
        .or(Some(0))
}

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
            "Try a wider window: 3 (7d), 4 (30d) or 5 (all).".to_owned(),
        ]
    }
}

/// Share of agy tokens in the current view that could not be attributed to a project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgyUnattributedShare {
    pub unattributed: u64,
    pub total: u64,
}

impl AgyUnattributedShare {
    /// Percentage of agy tokens that are unattributed, in `0.0..=100.0`.
    pub fn percent(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            self.unattributed as f64 / self.total as f64 * 100.0
        }
    }
}

/// Compute the unattributed share of agy tokens across `projects`, or `None` when
/// there are no agy tokens in the active window.
pub fn agy_unattributed_share(projects: &[ProjectUsage]) -> Option<AgyUnattributedShare> {
    let mut total: u64 = 0;
    let mut unattributed: u64 = 0;
    for project in projects {
        for harness in &project.harnesses {
            if harness.harness == Harness::Agy {
                let tokens = harness.totals.total();
                total = total.saturating_add(tokens);
                if project.project == "unattributed" {
                    unattributed = unattributed.saturating_add(tokens);
                }
            }
        }
    }
    (total > 0).then_some(AgyUnattributedShare {
        unattributed,
        total,
    })
}

/// Format the agy unattributed token share, e.g. `agy unattributed: 25.0% (250.0k / 1.0M)`.
pub fn format_agy_unattributed_share(share: &AgyUnattributedShare) -> String {
    format!(
        "agy unattributed: {:.1}% ({} / {})",
        share.percent(),
        format_tokens(share.unattributed),
        format_tokens(share.total)
    )
}

/// Format a project's estimated USD cost (`$1.25`, `$1.25*`, or `n/a`).
pub fn format_cost(project: &ProjectUsage) -> String {
    match project.cost_usd {
        Some(usd) if project.unpriced_models.is_empty() => format!("${usd:.2}"),
        Some(usd) => format!("${usd:.2}*"),
        None => "n/a".to_owned(),
    }
}

/// Draw the projects view with default selection state.
pub fn render(
    frame: &mut Frame,
    area: Rect,
    window: Window,
    collected: Option<&[CollectedSource]>,
    roots: &Roots,
    now_ms: i64,
) {
    render_state(
        frame,
        area,
        window,
        collected,
        &ProjectsState::default(),
        roots,
        now_ms,
    );
}

/// Draw the projects view (or active session drill-down) for `state`.
pub fn render_state(
    frame: &mut Frame,
    area: Rect,
    window: Window,
    collected: Option<&[CollectedSource]>,
    state: &ProjectsState,
    roots: &Roots,
    now_ms: i64,
) {
    let pricing_path = config_path(roots);
    render_state_with_pricing(frame, area, window, collected, state, &pricing_path, now_ms);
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
    render_state_with_pricing(
        frame,
        area,
        window,
        collected,
        &ProjectsState::default(),
        pricing_path,
        now_ms,
    );
}

/// [`render_state`] with an explicit `pricing.toml` path instead of one resolved from the environment.
pub fn render_state_with_pricing(
    frame: &mut Frame,
    area: Rect,
    window: Window,
    collected: Option<&[CollectedSource]>,
    state: &ProjectsState,
    pricing_path: &Path,
    now_ms: i64,
) {
    if let Some(drilldown) = &state.drilldown {
        sessions::render_with_pricing(
            frame,
            area,
            window,
            collected,
            drilldown,
            pricing_path,
            now_ms,
        );
        return;
    }

    let title = match state.grouping {
        ProjectGrouping::Repo => "projects",
        ProjectGrouping::Worktrees => "projects (worktrees)",
    };
    let body_area = chrome::frame(frame, area, title, window, PROJECTS_KEYS);

    let (prices, notice) = Prices::load_or_builtin(pricing_path);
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

    match collected {
        None => frame.render_widget(Paragraph::new("collecting usage..."), body_area),
        Some(collected) => {
            let projects = usage_by_project_grouped_in_window(
                collected,
                window,
                now_ms,
                &prices,
                state.grouping,
            );
            if projects.is_empty() {
                let text: Vec<Line> = empty_state(collected, window)
                    .into_iter()
                    .map(Line::from)
                    .collect();
                frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), body_area);
                return;
            }
            let mut table_state = TableState::default()
                .with_selected(selected_index(&projects, state.selected_project.as_deref()));
            let mut footer_lines: Vec<Line> = Vec::new();
            if let Some(share) = agy_unattributed_share(&projects) {
                let line = Line::from(format_agy_unattributed_share(&share));
                footer_lines.push(if share.percent() > 20.0 {
                    line.style(theme::style(Tone::Warn))
                } else {
                    line.style(theme::style(Tone::Muted))
                });
            }
            if projects.iter().any(|p| !p.unpriced_models.is_empty()) {
                footer_lines.push(
                    Line::from("cost is estimated; n/a = unpriced; * = partial")
                        .style(theme::style(Tone::Muted)),
                );
            }
            let footer_height = footer_lines.len() as u16;
            if footer_height > 0 && body_area.height > footer_height + 1 {
                let [table_area, note_area] =
                    Layout::vertical([Constraint::Min(1), Constraint::Length(footer_height)])
                        .areas(body_area);
                frame.render_stateful_widget(
                    table(&projects, table_area.width),
                    table_area,
                    &mut table_state,
                );
                frame.render_widget(Paragraph::new(footer_lines), note_area);
            } else {
                frame.render_stateful_widget(
                    table(&projects, body_area.width),
                    body_area,
                    &mut table_state,
                );
            }
        }
    }
}

const TOKENS_W: u16 = 7;
const SHARE_W: u16 = 18;
const COST_W: u16 = 8;
const CACHE_W: u16 = 6;
const COLUMN_GAPS: u16 = 5;
const HIGHLIGHT_W: u16 = 2;

/// Short per-harness tag for the share column.
fn harness_tag(harness: Harness) -> &'static str {
    match harness {
        Harness::ClaudeCode => "cc",
        Harness::Agy => "agy",
        Harness::Opencode => "oc",
    }
}

/// Each harness's whole-percent share of the project's tokens, e.g. `cc 86 oc 14`.
pub fn format_share(project: &ProjectUsage) -> String {
    let total = project.totals.total();
    if total == 0 {
        return "-".to_owned();
    }
    let mut left = 100u64;
    let last = project.harnesses.len().saturating_sub(1);
    project
        .harnesses
        .iter()
        .enumerate()
        .map(|(i, h)| {
            let pct = if i == last {
                left
            } else {
                ((h.totals.total() as f64 / total as f64 * 100.0).round() as u64).min(left)
            };
            left -= pct;
            format!("{} {pct}", harness_tag(h.harness))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Cache hit ratio as a whole percent, or `n/a` when a harness in the row does not report it.
pub fn format_cache(project: &ProjectUsage) -> String {
    let harnesses: Vec<Harness> = project.harnesses.iter().map(|h| h.harness).collect();
    if !CacheFields::across(&harnesses).read {
        return "n/a".to_owned();
    }
    hit_ratio(&project.totals).map_or_else(
        || "n/a".to_owned(),
        |ratio| format!("{:.0}%", ratio * 100.0),
    )
}

/// Keep the tail of `name` within `width` columns, marking the cut with a leading `…`.
pub fn shorten_left(name: &str, width: usize) -> String {
    let len = name.chars().count();
    if len <= width {
        return name.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let tail: String = name.chars().skip(len - (width - 1)).collect();
    format!("…{tail}")
}

/// Readable row names: the repo name for repo keys, `repo/session` for an ao worktree path and
/// the last path component otherwise. Rows whose readable names collide fall back to the full
/// key so no two rows look alike; everything is shortened from the left to `width`.
pub fn display_names(keys: &[&str], width: usize) -> Vec<String> {
    let readable: Vec<String> = keys
        .iter()
        .map(|key| match worktree_repo(key) {
            Some(repo) => {
                let session = key
                    .split('/')
                    .filter(|p| !p.is_empty())
                    .skip_while(|p| *p != "worktrees")
                    .nth(2);
                session.map_or_else(|| repo.to_owned(), |s| format!("{repo}/{s}"))
            }
            None => key
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .filter(|name| !name.is_empty())
                .unwrap_or(key)
                .to_owned(),
        })
        .collect();
    keys.iter()
        .zip(&readable)
        .map(|(key, name)| {
            let clash = readable.iter().filter(|other| *other == name).count() > 1;
            shorten_left(if clash { key } else { name }, width)
        })
        .collect()
}

fn table(projects: &[ProjectUsage], width: u16) -> Table<'static> {
    let name_w = width
        .saturating_sub(HIGHLIGHT_W + TOKENS_W + SHARE_W + COST_W + CACHE_W + COLUMN_GAPS)
        .max(8);
    let keys: Vec<&str> = projects.iter().map(|p| p.project.as_str()).collect();
    let names = display_names(&keys, usize::from(name_w));
    let rows = projects.iter().zip(names).map(|(project, name)| {
        Row::new(vec![
            Cell::from(name),
            Cell::from(Line::from(format_tokens(project.totals.total())).right_aligned()),
            Cell::from(format_share(project)),
            Cell::from(Line::from(format_cost(project)).right_aligned()),
            Cell::from(Line::from(format_cache(project)).right_aligned()),
        ])
    });
    let numeric = |s: &'static str| Cell::from(Line::from(s).right_aligned());
    Table::new(
        rows.collect::<Vec<_>>(),
        [
            Constraint::Length(name_w),
            Constraint::Length(TOKENS_W),
            Constraint::Length(SHARE_W),
            Constraint::Length(COST_W),
            Constraint::Length(CACHE_W),
        ],
    )
    .header(
        Row::new(vec![
            Cell::from("project"),
            numeric("tokens"),
            Cell::from("share %"),
            numeric("cost"),
            numeric("cache"),
        ])
        .bold(),
    )
    .row_highlight_style(theme::style(Tone::Selected))
    .highlight_symbol("> ")
}

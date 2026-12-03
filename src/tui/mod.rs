//! Terminal dashboard: one file per view. `mod.rs` owns the key map, the loop and the
//! minimum-size check shared by every view.

use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::Flex;
use ratatui::prelude::*;
use ratatui::widgets::{Paragraph, Wrap};

use crate::fleet::{FleetPaths, Headroom};
use crate::sources::{self, CollectedSource, Roots};
use crate::usage::{now_ms, Window};

pub mod headroom;
pub mod overview;
pub mod projects;

/// Smallest terminal that fits the overview table and its header without clipping columns.
pub const MIN_WIDTH: u16 = 72;
pub const MIN_HEIGHT: u16 = 10;

/// Logs are re-parsed on every collection (no cache yet), so refresh slowly.
const REFRESH_EVERY: Duration = Duration::from_secs(60);
/// Redraw at least this often so the headroom view picks up fleet-route changes.
const REDRAW_EVERY: Duration = Duration::from_secs(2);
const POLL_EVERY: Duration = Duration::from_millis(200);

/// Which view the dashboard shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    #[default]
    Overview,
    Headroom,
    Projects,
}

/// What a key press does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Quit,
    ToggleHeadroom,
    ToggleProjects,
    SelectWindow(Window),
    PreviousWindow,
    NextWindow,
}

/// A group of keys shown as one entry in the header hint (and a future help overlay).
#[derive(Debug)]
pub struct KeyGroup {
    pub label: &'static str,
    pub short: &'static str,
    pub help: &'static str,
    pub bindings: &'static [(KeyCode, Action)],
}

/// Every key the dashboard handles. The loop and the header hint both read this table.
pub const KEYMAP: &[KeyGroup] = &[
    KeyGroup {
        label: "1-5",
        short: "window",
        help: "show 5h, 24h, 7d, 30d or all-time usage",
        bindings: &[
            (KeyCode::Char('1'), Action::SelectWindow(Window::H5)),
            (KeyCode::Char('2'), Action::SelectWindow(Window::H24)),
            (KeyCode::Char('3'), Action::SelectWindow(Window::D7)),
            (KeyCode::Char('4'), Action::SelectWindow(Window::D30)),
            (KeyCode::Char('5'), Action::SelectWindow(Window::All)),
        ],
    },
    KeyGroup {
        label: "[ ]",
        short: "cycle",
        help: "previous / next window (also Left / Right)",
        bindings: &[
            (KeyCode::Char('['), Action::PreviousWindow),
            (KeyCode::Left, Action::PreviousWindow),
            (KeyCode::Char(']'), Action::NextWindow),
            (KeyCode::Right, Action::NextWindow),
        ],
    },
    KeyGroup {
        label: "p",
        short: "projects",
        help: "toggle the usage per project view",
        bindings: &[(KeyCode::Char('p'), Action::ToggleProjects)],
    },
    KeyGroup {
        label: "h",
        short: "headroom",
        help: "toggle the fleet-route headroom view",
        bindings: &[(KeyCode::Char('h'), Action::ToggleHeadroom)],
    },
    KeyGroup {
        label: "q",
        short: "quit",
        help: "quit (also Esc)",
        bindings: &[
            (KeyCode::Char('q'), Action::Quit),
            (KeyCode::Esc, Action::Quit),
        ],
    },
];

pub fn action_for(code: KeyCode) -> Option<Action> {
    KEYMAP
        .iter()
        .flat_map(|group| group.bindings)
        .find(|(key, _)| *key == code)
        .map(|(_, action)| *action)
}

/// `1-5 window  [ ] cycle  p projects  h headroom  q quit`
pub fn key_hint() -> String {
    KEYMAP
        .iter()
        .map(|g| format!("{} {}", g.label, g.short))
        .collect::<Vec<_>>()
        .join("  ")
}

/// Dashboard state the views render from.
#[derive(Debug, Clone)]
pub struct App {
    pub view: View,
    pub window: Window,
    /// `None` until the first collection finishes.
    pub collected: Option<Vec<CollectedSource>>,
}

impl Default for App {
    fn default() -> Self {
        Self {
            view: View::default(),
            window: Window::H24,
            collected: None,
        }
    }
}

/// What the loop should do after an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Continue,
    /// The window changed: re-collect so the new window shows fresh data.
    Refresh,
    Quit,
}

impl App {
    pub fn apply(&mut self, action: Action) -> Outcome {
        let window = match action {
            Action::Quit => return Outcome::Quit,
            Action::ToggleHeadroom => {
                self.view = match self.view {
                    View::Headroom => View::Overview,
                    View::Overview | View::Projects => View::Headroom,
                };
                return Outcome::Continue;
            }
            Action::ToggleProjects => {
                self.view = match self.view {
                    View::Projects => View::Overview,
                    View::Overview | View::Headroom => View::Projects,
                };
                return Outcome::Continue;
            }
            Action::SelectWindow(window) => window,
            Action::PreviousWindow => step_window(self.window, Window::ALL.len() - 1),
            Action::NextWindow => step_window(self.window, 1),
        };
        self.window = window;
        Outcome::Refresh
    }
}

/// `window  5h  24h ...` with the selected window highlighted, shown above each view's table.
pub fn window_tabs(selected: Window) -> Line<'static> {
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

fn step_window(window: Window, by: usize) -> Window {
    let all = Window::ALL;
    let i = all.iter().position(|w| *w == window).unwrap_or(0);
    all[(i + by) % all.len()]
}

pub fn fits(area: Rect) -> bool {
    area.width >= MIN_WIDTH && area.height >= MIN_HEIGHT
}

/// Draw the current view, or only a resize hint when the terminal is too small.
pub fn draw(frame: &mut Frame, app: &App, roots: &Roots, fleet_paths: &FleetPaths, now: i64) {
    let area = frame.area();
    if !fits(area) {
        render_resize_hint(frame, area);
        return;
    }
    match app.view {
        View::Overview => overview::render(
            frame,
            area,
            app.window,
            app.collected.as_deref(),
            roots,
            now,
        ),
        View::Headroom => {
            // Re-read on every redraw so a fleet-route change shows on the next refresh.
            let headroom = Headroom::load(fleet_paths, now);
            headroom::render(
                frame,
                area,
                &headroom,
                app.window,
                app.collected.as_deref(),
                now,
            );
        }
        View::Projects => projects::render(
            frame,
            area,
            app.window,
            app.collected.as_deref(),
            roots,
            now,
        ),
    }
}

fn render_resize_hint(frame: &mut Frame, area: Rect) {
    let text = vec![
        Line::from("terminal too small"),
        Line::from(format!("{}x{}", area.width, area.height)),
        Line::from(format!("need {MIN_WIDTH}x{MIN_HEIGHT}")),
    ];
    let [centered] = Layout::vertical([Constraint::Length(text.len() as u16)])
        .flex(Flex::Center)
        .areas(area);
    frame.render_widget(
        Paragraph::new(text).centered().wrap(Wrap { trim: true }),
        centered,
    );
}

pub fn run(roots: &Roots) -> anyhow::Result<()> {
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, roots);
    ratatui::restore();
    result
}

/// Runs `sources::collect` off the UI thread, one collection at a time.
struct Collector {
    roots: Roots,
    running: Option<JoinHandle<Vec<CollectedSource>>>,
    started: Option<Instant>,
}

impl Collector {
    fn start(&mut self) {
        if self.running.is_some() {
            return;
        }
        let roots = self.roots.clone();
        self.running = Some(thread::spawn(move || sources::collect(&roots)));
        self.started = Some(Instant::now());
    }

    fn start_if_stale(&mut self) {
        if self.started.map_or(true, |t| t.elapsed() >= REFRESH_EVERY) {
            self.start();
        }
    }

    /// The finished collection, if any. A panicked collection keeps the previous data.
    fn finished(&mut self) -> Option<Vec<CollectedSource>> {
        if !self.running.as_ref()?.is_finished() {
            return None;
        }
        self.running.take()?.join().ok()
    }
}

fn event_loop(terminal: &mut ratatui::DefaultTerminal, roots: &Roots) -> anyhow::Result<()> {
    let fleet_paths = FleetPaths::from_env(roots);
    let mut app = App::default();
    let mut collector = Collector {
        roots: roots.clone(),
        running: None,
        started: None,
    };
    let mut last_draw: Option<Instant> = None;
    let mut dirty = true;
    loop {
        collector.start_if_stale();
        if let Some(collected) = collector.finished() {
            app.collected = Some(collected);
            dirty = true;
        }
        if dirty || last_draw.map_or(true, |t| t.elapsed() >= REDRAW_EVERY) {
            let now = now_ms();
            terminal.draw(|frame| draw(frame, &app, roots, &fleet_paths, now))?;
            last_draw = Some(Instant::now());
            dirty = false;
        }
        if !event::poll(POLL_EVERY)? {
            continue;
        }
        match event::read()? {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                let Some(action) = action_for(key.code) else {
                    continue;
                };
                match app.apply(action) {
                    Outcome::Quit => return Ok(()),
                    Outcome::Refresh => collector.start(),
                    Outcome::Continue => {}
                }
                dirty = true;
            }
            Event::Resize(..) => dirty = true,
            _ => {}
        }
    }
}

//! Terminal dashboard: one file per view. `mod.rs` owns the key map, the loop and the
//! minimum-size check shared by every view.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::Flex;
use ratatui::prelude::*;
use ratatui::widgets::{Paragraph, Wrap};

use crate::fleet::{FleetPaths, Headroom, MarkRunner, RoutePreview, SystemMarkRunner};
use crate::quota::{QuotaSnapshot, Refresher};
use crate::sources::{CollectedSource, Harness, Roots};
use crate::usage::{now_ms, Window};

pub mod ao;
pub mod chrome;
pub mod exhausted;
pub mod headroom;
pub mod help;
pub mod home;
pub mod models;
pub mod overview;
pub mod projects;
pub mod refresh;
pub mod route;
pub mod sessions;
pub mod theme;
pub mod widgets;

pub use refresh::DEFAULT_REFRESH_SECS;

/// Smallest terminal every view renders in: a 60-column tmux split.
pub const MIN_WIDTH: u16 = 60;
pub const MIN_HEIGHT: u16 = 10;

/// Redraw at least this often so the headroom view picks up fleet-route changes.
const REDRAW_EVERY: Duration = Duration::from_secs(2);
const POLL_EVERY: Duration = Duration::from_millis(200);

/// Which view the dashboard shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    /// The quota cockpit.
    #[default]
    Home,
    /// One harness's models, opened from a home row with Enter.
    Models,
    Headroom,
    Projects,
    Route,
    Ao,
}

/// What a key press does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Quit,
    ToggleHeadroom,
    ToggleProjects,
    ToggleWorktrees,
    ToggleRoute,
    ToggleAo,
    ToggleHelp,
    SelectWindow(Window),
    PreviousWindow,
    NextWindow,
    MoveUp,
    MoveDown,
    Select,
    ToggleMark,
}

/// A group of keys shown as one entry in the header hint (and a future help overlay).
#[derive(Debug)]
pub struct KeyGroup {
    pub label: &'static str,
    pub short: &'static str,
    pub help: &'static str,
    /// Footer drop order: higher ranks are dropped first as the terminal narrows.
    pub rank: u8,
    pub bindings: &'static [(KeyCode, Action)],
}

/// Every key the dashboard handles. The loop and the header hint both read this table.
pub const KEYMAP: &[KeyGroup] = &[
    KeyGroup {
        label: "1-5",
        short: "window",
        help: "show 5h, 24h, 7d, 30d or all-time usage",
        rank: 2,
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
        rank: 4,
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
        rank: 3,
        bindings: &[(KeyCode::Char('p'), Action::ToggleProjects)],
    },
    KeyGroup {
        label: "w",
        short: "",
        help: "projects: show worktrees as separate rows or rolled up into their repo",
        rank: 2,
        bindings: &[(KeyCode::Char('w'), Action::ToggleWorktrees)],
    },
    KeyGroup {
        label: "j/k",
        short: "",
        help: "move the selection up / down (also Up / Down)",
        rank: 2,
        bindings: &[
            (KeyCode::Char('k'), Action::MoveUp),
            (KeyCode::Up, Action::MoveUp),
            (KeyCode::Char('j'), Action::MoveDown),
            (KeyCode::Down, Action::MoveDown),
        ],
    },
    KeyGroup {
        label: "Enter",
        short: "",
        help: "open the selected harness, project, session or route chain",
        rank: 2,
        bindings: &[(KeyCode::Enter, Action::Select)],
    },
    KeyGroup {
        label: "h",
        short: "headroom",
        help: "toggle the fleet-route headroom view",
        rank: 3,
        bindings: &[(KeyCode::Char('h'), Action::ToggleHeadroom)],
    },
    KeyGroup {
        label: "m",
        short: "",
        help: "mark exhausted: home suggestion or headroom row",
        rank: 2,
        bindings: &[(KeyCode::Char('m'), Action::ToggleMark)],
    },
    KeyGroup {
        label: "r",
        short: "route",
        help: "toggle the fleet-route preview view",
        rank: 3,
        bindings: &[(KeyCode::Char('r'), Action::ToggleRoute)],
    },
    KeyGroup {
        label: "a",
        short: "ao",
        help: "toggle the Agent Orchestrator (ao) sessions view",
        rank: 3,
        bindings: &[(KeyCode::Char('a'), Action::ToggleAo)],
    },
    KeyGroup {
        label: "?",
        short: "help",
        help: "show or hide this key list (Esc closes it too)",
        rank: 1,
        bindings: &[(KeyCode::Char('?'), Action::ToggleHelp)],
    },
    KeyGroup {
        label: "q",
        short: "quit",
        help: "quit (Esc backs out of models, sessions or help first, then quits)",
        rank: 0,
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

/// `1-5 window  [ ] cycle  p projects  h headroom  ? help  q quit`
pub fn key_hint() -> String {
    KEYMAP
        .iter()
        .filter(|g| !g.short.is_empty())
        .map(|g| format!("{} {}", g.label, g.short))
        .collect::<Vec<_>>()
        .join("  ")
}

/// The footer keys for views that share the global key map (home and route): every
/// group with a `short` label, ordered as in `KEYMAP`.
pub fn keymap_keys() -> Vec<chrome::Key> {
    KEYMAP
        .iter()
        .filter(|g| !g.short.is_empty())
        .map(|g| chrome::Key::new(g.label, g.short, g.rank))
        .collect()
}

/// Dashboard state the views render from.
#[derive(Debug, Clone)]
pub struct App {
    pub view: View,
    pub window: Window,
    /// `None` until the first collection finishes.
    pub collected: Option<Vec<CollectedSource>>,
    /// Harnesses whose latest refresh failed; their last good snapshot is kept.
    pub stale: HashSet<Harness>,
    /// Help overlay shown on top of the view; the view's own state is untouched.
    pub help_open: bool,
    /// Latest quota snapshots, from the background refresher.
    pub quota: Vec<QuotaSnapshot>,
    /// `--offline`: no quota fetches; shown in the home header.
    pub offline: bool,
    /// Local time zone offset from UTC in seconds, for `as of HH:MM`.
    pub utc_offset_secs: i32,
    /// Highlighted gauge row on the home view; Enter opens that row's harness.
    pub home_selected: usize,
    /// Harness listed by the models view.
    pub models: models::ModelsState,
    /// Selection and session drill-down state for the projects view.
    pub projects: projects::ProjectsState,
    /// Selection, confirmation prompt, and toggle feedback for the headroom view.
    pub headroom: headroom::HeadroomState,
    /// 0%-left suggestion on the home view and its confirmation flow.
    pub exhausted: exhausted::ExhaustedState,
    /// Selection and open chain for the route view.
    pub route: route::RouteState,
    /// Cached/refreshed `ao` metadata for the `ao` sessions view.
    pub ao_store: crate::ao::AoStore,
    /// Selection and open detail state for the `ao` sessions view.
    pub ao: ao::AoState,
    /// Cached route preview from the background `fleet-route` refresher.
    pub route_preview: Option<RoutePreview>,
}

impl Default for App {
    fn default() -> Self {
        Self {
            view: View::default(),
            window: Window::H24,
            collected: None,
            stale: HashSet::new(),
            help_open: false,
            quota: Vec::new(),
            offline: false,
            utc_offset_secs: 0,
            home_selected: 0,
            models: models::ModelsState::default(),
            projects: projects::ProjectsState::default(),
            headroom: headroom::HeadroomState::default(),
            exhausted: exhausted::ExhaustedState::default(),
            route: route::RouteState::default(),
            ao_store: crate::ao::AoStore::default(),
            ao: ao::AoState::default(),
            route_preview: None,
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
    /// Route a key press using the current wall-clock time.
    pub fn handle_key(&mut self, code: KeyCode) -> Outcome {
        self.handle_key_at(code, now_ms())
    }

    /// Route a key press relative to `now` (epoch ms). While the help overlay is open,
    /// `?` and Esc close it and only quit (`q`) is otherwise honoured. Inside a project's
    /// sessions drill-down, Esc steps back to the previous level instead of quitting.
    pub fn handle_key_at(&mut self, code: KeyCode, now: i64) -> Outcome {
        self.handle_key_with_headroom(code, now, None, &SystemMarkRunner::default())
    }

    /// Route a key press with headroom data and an injectable `fleet-route mark` runner.
    pub fn handle_key_with_headroom(
        &mut self,
        code: KeyCode,
        now: i64,
        headroom: Option<&Headroom>,
        runner: &dyn MarkRunner,
    ) -> Outcome {
        let action = action_for(code);
        if self.help_open {
            return match (code, action) {
                (KeyCode::Esc, _) | (_, Some(Action::ToggleHelp)) => {
                    self.help_open = false;
                    Outcome::Continue
                }
                (_, Some(Action::Quit)) => Outcome::Quit,
                _ => Outcome::Continue,
            };
        }
        if self.view == View::Headroom && self.headroom.pending.is_some() {
            match code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                    self.headroom.confirm_toggle(runner);
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    self.headroom.cancel_toggle();
                }
                _ => {}
            }
            return Outcome::Continue;
        }
        if self.view == View::Home {
            if self.exhausted.pending.is_some() {
                match code {
                    KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                        self.exhausted.confirm(runner);
                    }
                    KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                        self.exhausted.cancel();
                    }
                    _ => {}
                }
                return Outcome::Continue;
            }
            if action == Some(Action::ToggleMark) {
                self.exhausted.begin();
                return Outcome::Continue;
            }
        }
        if code == KeyCode::Esc && self.view == View::Models {
            self.view = View::Home;
            return Outcome::Continue;
        }
        if code == KeyCode::Esc && self.view == View::Projects && self.projects.go_back() {
            return Outcome::Continue;
        }
        if code == KeyCode::Esc && self.view == View::Route && self.route.go_back() {
            return Outcome::Continue;
        }
        if code == KeyCode::Esc && self.view == View::Ao && self.ao.go_back() {
            return Outcome::Continue;
        }
        if self.view == View::Headroom {
            match action {
                Some(Action::MoveUp) => {
                    if let Some(h) = headroom {
                        self.headroom.move_up(h);
                    }
                    return Outcome::Continue;
                }
                Some(Action::MoveDown) => {
                    if let Some(h) = headroom {
                        self.headroom.move_down(h);
                    }
                    return Outcome::Continue;
                }
                Some(Action::ToggleMark) => {
                    if let Some(h) = headroom {
                        self.headroom.begin_toggle(h);
                    }
                    return Outcome::Continue;
                }
                _ => {}
            }
        }
        action.map_or(Outcome::Continue, |a| self.apply_at(a, now))
    }

    pub fn apply(&mut self, action: Action) -> Outcome {
        self.apply_at(action, now_ms())
    }

    pub fn apply_at(&mut self, action: Action, now: i64) -> Outcome {
        let window = match action {
            Action::Quit => return Outcome::Quit,
            Action::ToggleHeadroom => {
                self.view = if self.view == View::Headroom {
                    View::Home
                } else {
                    View::Headroom
                };
                return Outcome::Continue;
            }
            Action::ToggleProjects => {
                self.view = if self.view == View::Projects {
                    View::Home
                } else {
                    View::Projects
                };
                return Outcome::Continue;
            }
            Action::ToggleWorktrees => {
                if self.view == View::Projects {
                    self.projects.toggle_grouping();
                }
                return Outcome::Continue;
            }
            Action::ToggleRoute => {
                self.route.reset();
                self.view = if self.view == View::Route {
                    View::Home
                } else {
                    View::Route
                };
                return Outcome::Continue;
            }
            Action::ToggleAo => {
                self.ao.reset();
                self.view = if self.view == View::Ao {
                    View::Home
                } else {
                    View::Ao
                };
                return Outcome::Continue;
            }
            Action::ToggleHelp => {
                self.help_open = !self.help_open;
                return Outcome::Continue;
            }
            Action::MoveUp => {
                if self.view == View::Route {
                    self.route.move_up();
                }
                if self.view == View::Ao {
                    self.ao.move_up();
                }
                if self.view == View::Home {
                    self.home_selected = self.home_selected.saturating_sub(1);
                }
                if self.view == View::Projects {
                    if let Some(collected) = self.collected.as_deref() {
                        self.projects.move_up(collected, self.window, now);
                    }
                }
                return Outcome::Continue;
            }
            Action::MoveDown => {
                if self.view == View::Route {
                    self.route.move_down();
                }
                if self.view == View::Ao {
                    self.ao.move_down();
                }
                if self.view == View::Home {
                    let rows = home::gauge_count(&self.quota);
                    self.home_selected = (self.home_selected + 1).min(rows.saturating_sub(1));
                }
                if self.view == View::Projects {
                    if let Some(collected) = self.collected.as_deref() {
                        self.projects.move_down(collected, self.window, now);
                    }
                }
                return Outcome::Continue;
            }
            Action::Select => {
                if self.view == View::Route {
                    self.route.select();
                }
                if self.view == View::Ao {
                    self.ao.select();
                }
                if self.view == View::Home {
                    if let Some(harness) = home::harness_at(&self.quota, self.home_selected) {
                        self.models.harness = harness;
                        self.view = View::Models;
                    }
                }
                if self.view == View::Projects {
                    if let Some(collected) = self.collected.as_deref() {
                        self.projects.select(collected, self.window, now);
                    }
                }
                return Outcome::Continue;
            }
            Action::ToggleMark => return Outcome::Continue,
            Action::SelectWindow(window) => window,
            Action::PreviousWindow => step_window(self.window, Window::ALL.len() - 1),
            Action::NextWindow => step_window(self.window, 1),
        };
        self.window = window;
        if let Some(drilldown) = &mut self.projects.drilldown {
            drilldown.detail_session = None;
        }
        Outcome::Refresh
    }

    pub fn apply_refresh(&mut self, results: Vec<refresh::HarnessRefresh>) {
        refresh::apply_refresh(&mut self.collected, &mut self.stale, results);
    }
}

pub use chrome::window_tabs;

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
    draw_view(frame, area, app, roots, fleet_paths, now);
    if app.help_open {
        help::render(frame, area);
    }
}

fn draw_view(
    frame: &mut Frame,
    area: Rect,
    app: &App,
    roots: &Roots,
    fleet_paths: &FleetPaths,
    now: i64,
) {
    match app.view {
        View::Home => {
            let local;
            let preview = match &app.route_preview {
                Some(cached) => cached,
                None => {
                    local = RoutePreview::load(fleet_paths, app.collected.as_deref(), now);
                    &local
                }
            };
            home::render(
                frame,
                area,
                &home::HomeInput {
                    window: app.window,
                    quota: &app.quota,
                    offline: app.offline,
                    collected: app.collected.as_deref(),
                    route: preview,
                    roots,
                    now_ms: now,
                    utc_offset_secs: app.utc_offset_secs,
                    exhausted: &app.exhausted,
                    selected: app.home_selected,
                },
            );
        }
        View::Models => models::render(
            frame,
            area,
            app.window,
            app.collected.as_deref(),
            &app.models,
            app.stale.contains(&app.models.harness),
            roots,
            now,
        ),
        View::Headroom => {
            // Re-read on every redraw so a fleet-route change shows on the next refresh.
            let headroom = Headroom::load(fleet_paths, now);
            headroom::render_state(
                frame,
                area,
                &headroom,
                app.window,
                app.collected.as_deref(),
                &app.quota,
                &app.headroom,
                now,
            );
        }
        View::Projects => projects::render_state(
            frame,
            area,
            app.window,
            app.collected.as_deref(),
            &app.projects,
            roots,
            now,
        ),
        View::Route => {
            let local;
            let preview = match &app.route_preview {
                Some(cached) => cached,
                None => {
                    local = RoutePreview::load(fleet_paths, app.collected.as_deref(), now);
                    &local
                }
            };
            route::render_state(frame, area, preview, app.window, &app.route);
        }
        View::Ao => {
            let (prices, _) =
                crate::pricing::Prices::load_or_builtin(&crate::pricing::config_path(roots));
            let config = crate::ao::AoConfig::from_roots(roots, app.offline);
            let opts = crate::ao::AoOptions {
                project: None,
                include_terminated: false,
                window: app.window,
            };
            let report = crate::ao::report_from_store(
                &app.ao_store,
                roots,
                fleet_paths,
                app.collected.as_deref().unwrap_or(&[]),
                &prices,
                &config,
                &opts,
                now,
            );
            ao::render_state(frame, area, &report, app.window, app.offline, &app.ao);
        }
    }
}

fn render_resize_hint(frame: &mut Frame, area: Rect) {
    let text = format!(
        "terminal too small: need {MIN_WIDTH}x{MIN_HEIGHT}, have {}x{}",
        area.width, area.height
    );
    let rows = (text.chars().count() as u16)
        .div_ceil(area.width.max(1))
        .max(1);
    let [centered] = Layout::vertical([Constraint::Length(rows.min(area.height))])
        .flex(Flex::Center)
        .areas(area);
    frame.render_widget(
        Paragraph::new(text).centered().wrap(Wrap { trim: true }),
        centered,
    );
}

/// Run the dashboard. `quota` is the background refresher whose snapshots feed the home view.
pub fn run(
    roots: &Roots,
    interval: Duration,
    quota: Option<&Refresher>,
    offline: bool,
) -> anyhow::Result<()> {
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, roots, interval, quota, offline);
    ratatui::restore();
    result
}

fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    roots: &Roots,
    interval: Duration,
    quota: Option<&Refresher>,
    offline: bool,
) -> anyhow::Result<()> {
    let fleet_paths = FleetPaths::from_env(roots);
    let ao_config = crate::ao::AoConfig::from_roots(roots, offline);
    let ao_interval = ao_config.interval;
    let mut ao_refresher = crate::ao::AoRefresher::new(ao_config, ao_interval);
    let mut app = App {
        offline,
        ao_store: ao_refresher.latest(),
        ..App::default()
    };
    let mut collector = refresh::Collector::new(roots.clone(), interval);
    let route_refresher = refresh::RouteRefresher::spawn(
        roots.clone(),
        fleet_paths.clone(),
        offline || quota.is_some(),
    );
    let poll_every = POLL_EVERY.min(interval);
    let mut last_draw: Option<Instant> = None;
    let mut dirty = true;
    loop {
        let now_instant = Instant::now();
        collector.start_if_due(now_instant);
        if app.view == View::Ao {
            ao_refresher.start_if_due(now_instant);
        }
        let latest_ao = ao_refresher.latest();
        if latest_ao != app.ao_store {
            app.ao_store = latest_ao;
            dirty = true;
        }
        if let Some(results) = collector.poll_finished(now_instant) {
            app.apply_refresh(results);
            route_refresher.set_collected(app.collected.clone());
            dirty = true;
        }
        if let Some(refresher) = quota {
            let latest = refresher.latest();
            if latest != app.quota {
                app.quota = latest;
                route_refresher.trigger();
                dirty = true;
            }
        }
        if let Some(latest_route) = route_refresher.latest() {
            if app.route_preview.as_ref() != Some(&latest_route) {
                app.route_preview = Some(latest_route);
                dirty = true;
            }
        }
        app.utc_offset_secs = chrono::Local::now().offset().local_minus_utc();
        let before = app.exhausted.suggestion.clone();
        app.exhausted.refresh(&app.quota, &fleet_paths, now_ms());
        dirty |= before != app.exhausted.suggestion;
        if dirty || last_draw.map_or(true, |t| t.elapsed() >= REDRAW_EVERY) {
            let now = now_ms();
            terminal.draw(|frame| draw(frame, &app, roots, &fleet_paths, now))?;
            last_draw = Some(Instant::now());
            dirty = false;
        }
        if !event::poll(poll_every)? {
            continue;
        }
        match event::read()? {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                let now = now_ms();
                app.exhausted.refresh(&app.quota, &fleet_paths, now);
                let current_headroom =
                    (app.view == View::Headroom).then(|| Headroom::load(&fleet_paths, now));
                let mark_runner = SystemMarkRunner::default();
                let headroom_feedback = app.headroom.feedback.clone();
                let exhausted_feedback = app.exhausted.feedback.clone();
                match app.handle_key_with_headroom(
                    key.code,
                    now,
                    current_headroom.as_ref(),
                    &mark_runner,
                ) {
                    Outcome::Quit => return Ok(()),
                    Outcome::Refresh => collector.start(),
                    Outcome::Continue => {}
                }
                if app.headroom.feedback != headroom_feedback
                    || app.exhausted.feedback != exhausted_feedback
                {
                    route_refresher.trigger();
                }
                dirty = true;
            }
            Event::Resize(..) => dirty = true,
            _ => {}
        }
    }
}

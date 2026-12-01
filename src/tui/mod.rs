//! Terminal dashboard: one file per view. Real panels arrive with story `tui-overview`.

use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind};

use crate::fleet::{FleetPaths, Headroom};
use crate::sources::{self, Roots};
use crate::usage::now_ms;

pub mod headroom;
pub mod sources_view;

/// Which view the dashboard shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    #[default]
    Sources,
    Headroom,
}

impl View {
    /// `h` switches between the harness list and the headroom view.
    pub fn toggled_headroom(self) -> Self {
        match self {
            View::Sources => View::Headroom,
            View::Headroom => View::Sources,
        }
    }
}

pub fn run(roots: &Roots) -> anyhow::Result<()> {
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, roots);
    ratatui::restore();
    result
}

fn event_loop(terminal: &mut ratatui::DefaultTerminal, roots: &Roots) -> anyhow::Result<()> {
    let fleet_paths = FleetPaths::from_env(roots);
    let mut view = View::default();
    loop {
        match view {
            View::Sources => {
                let statuses = sources::detect(roots);
                terminal.draw(|frame| sources_view::render(frame, frame.area(), &statuses))?;
            }
            View::Headroom => {
                // Re-read on every redraw so a fleet-route change shows on the next refresh.
                let now = now_ms();
                let headroom = Headroom::load(&fleet_paths, now);
                terminal.draw(|frame| headroom::render(frame, frame.area(), &headroom, now))?;
            }
        }
        if event::poll(Duration::from_secs(2))? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                    KeyCode::Char('h') => view = view.toggled_headroom(),
                    _ => {}
                }
            }
        }
    }
}

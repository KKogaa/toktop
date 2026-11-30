//! Terminal dashboard. Real panels arrive with story `tui-overview`.

use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Row, Table};

use crate::sources::{self, Roots, Status};

pub fn run(roots: &Roots) -> anyhow::Result<()> {
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, roots);
    ratatui::restore();
    result
}

fn event_loop(terminal: &mut ratatui::DefaultTerminal, roots: &Roots) -> anyhow::Result<()> {
    loop {
        let statuses = sources::detect(roots);
        terminal.draw(|frame| {
            let rows = statuses.iter().map(|s| {
                let state = match s.status {
                    Status::Found => "found",
                    Status::NotFound => "not found",
                    Status::UnsupportedSchema => "unsupported schema",
                };
                Row::new(vec![s.harness.name().to_string(), state.to_string()])
            });
            let table = Table::new(rows, [Constraint::Length(14), Constraint::Min(10)])
                .header(Row::new(vec!["harness", "data"]).bold())
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(" toktop  (q to quit) "),
                );
            frame.render_widget(table, frame.area());
        })?;
        if event::poll(Duration::from_secs(2))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press
                    && matches!(key.code, KeyCode::Char('q') | KeyCode::Esc)
                {
                    return Ok(());
                }
            }
        }
    }
}

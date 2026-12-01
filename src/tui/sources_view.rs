//! Harness list: which sources were found on this machine.

use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Row, Table};

use crate::sources::{SourceStatus, Status};

pub fn render(frame: &mut Frame, area: Rect, statuses: &[SourceStatus]) {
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
                .title(" toktop  (h headroom, q quit) "),
        );
    frame.render_widget(table, area);
}

//! Help overlay: lists every binding in `KEYMAP`, so a new key shows up without touching this file.

use ratatui::prelude::*;
use ratatui::widgets::{Block, Clear, Paragraph};

use super::KEYMAP;

/// One `label  description` line per `KEYMAP` group.
pub fn lines() -> Vec<Line<'static>> {
    let width = KEYMAP.iter().map(|g| g.label.len()).max().unwrap_or(0);
    KEYMAP
        .iter()
        .map(|g| {
            Line::from(vec![
                Span::from(format!("{:<width$}  ", g.label)).bold(),
                Span::from(g.help),
            ])
        })
        .collect()
}

pub fn render(frame: &mut Frame, area: Rect) {
    let mut text = lines();
    text.push(Line::default());
    text.push(
        Line::from("Esc or ? closes this help")
            .style(super::theme::style(super::theme::Tone::Muted)),
    );
    let width = text
        .iter()
        .map(Line::width)
        .max()
        .unwrap_or(0)
        .saturating_add(4) as u16;
    let height = text.len() as u16 + 2;
    let [row] = Layout::vertical([Constraint::Length(height.min(area.height))])
        .flex(layout::Flex::Center)
        .areas(area);
    let [popup] = Layout::horizontal([Constraint::Length(width.min(area.width))])
        .flex(layout::Flex::Center)
        .areas(row);
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(text).block(Block::bordered().title(" keys ")),
        popup,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::{App, Outcome, View};
    use crossterm::event::KeyCode;
    use ratatui::backend::TestBackend;

    fn screen(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(90, 20)).unwrap();
        terminal
            .draw(|f| {
                if app.help_open {
                    render(f, f.area());
                }
            })
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect()
    }

    #[test]
    fn overlay_lists_every_keymap_entry() {
        let app = App {
            help_open: true,
            ..App::default()
        };
        let text = screen(&app);
        for group in KEYMAP {
            assert!(text.contains(group.help), "missing {}", group.label);
        }
        assert!(KEYMAP.iter().any(|g| g.label == "?"));
    }

    #[test]
    fn question_mark_and_esc_close_and_keep_state() {
        for close in [KeyCode::Char('?'), KeyCode::Esc] {
            let mut app = App::default();
            app.handle_key(KeyCode::Char('p'));
            app.handle_key(KeyCode::Char('3'));
            let (view, window) = (app.view, app.window);
            assert_eq!(app.handle_key(KeyCode::Char('?')), Outcome::Continue);
            assert!(app.help_open);
            assert_eq!(app.handle_key(close), Outcome::Continue);
            assert!(!app.help_open);
            assert_eq!((app.view, app.window), (view, window));
            assert_eq!(view, View::Projects);
        }
    }

    #[test]
    fn other_keys_are_ignored_while_open_but_q_quits() {
        let mut app = App::default();
        app.handle_key(KeyCode::Char('?'));
        let window = app.window;
        assert_eq!(app.handle_key(KeyCode::Char('h')), Outcome::Continue);
        assert_eq!(app.handle_key(KeyCode::Char('5')), Outcome::Continue);
        assert_eq!((app.view, app.window), (View::Overview, window));
        assert!(app.help_open);
        assert_eq!(app.handle_key(KeyCode::Char('q')), Outcome::Quit);
    }

    #[test]
    fn esc_still_quits_when_help_is_closed() {
        assert_eq!(App::default().handle_key(KeyCode::Esc), Outcome::Quit);
    }
}

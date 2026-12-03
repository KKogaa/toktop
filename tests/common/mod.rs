//! Golden-frame harness: render into a ratatui `TestBackend`, flatten to text and compare with
//! `tests/golden/<name>.txt`. Run with `UPDATE_GOLDEN=1 cargo test` to (re)write the files.
//!
//! Frames are plain text, so they read the same with or without colour (the `NO_COLOR` case);
//! tones are checked on styles in `src/tui/theme.rs`. Fixtures and the clock are fixed by
//! the callers.

#![allow(dead_code)]

use std::fs;
use std::path::PathBuf;

use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::{Frame, Terminal};

/// `(width, height)` pairs every view is checked at: the 80x24 default, the 60-column
/// tmux split, and the declared minimum.
pub const SIZES: [(u16, u16); 3] = [
    (80, 24),
    (60, 24),
    (toktop::tui::MIN_WIDTH, toktop::tui::MIN_HEIGHT),
];

pub fn buffer_text(buffer: &Buffer) -> String {
    let width = usize::from(buffer.area.width);
    buffer
        .content()
        .chunks(width)
        .map(|row| {
            row.iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn render(width: u16, height: u16, draw: impl FnOnce(&mut Frame)) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(draw).unwrap();
    buffer_text(terminal.backend().buffer())
}

pub fn assert_golden(name: &str, actual: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(format!("{name}.txt"));
    let actual = format!("{actual}\n");
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        fs::write(&path, &actual).unwrap();
        return;
    }
    let expected = fs::read_to_string(&path).unwrap_or_else(|_| {
        panic!("missing golden {path:?}; run UPDATE_GOLDEN=1 cargo test\n{actual}")
    });
    assert_eq!(
        expected, actual,
        "golden {name} differs (UPDATE_GOLDEN=1 cargo test to accept)"
    );
}

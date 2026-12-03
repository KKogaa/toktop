//! Shared frame for every view: a header (view name and window tabs), the body, and a footer
//! key strip that sheds its least important keys as the terminal narrows.

use ratatui::prelude::*;
use ratatui::widgets::Paragraph;

use super::theme::{self, Tone};
use crate::usage::Window;

/// One footer entry. `rank` orders dropping: the highest rank goes first when space runs out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    pub keys: &'static str,
    pub label: &'static str,
    pub rank: u8,
}

impl Key {
    pub const fn new(keys: &'static str, label: &'static str, rank: u8) -> Self {
        Self { keys, label, rank }
    }

    fn width(&self) -> usize {
        self.keys.chars().count() + 1 + self.label.chars().count()
    }
}

const GAP: usize = 2;

/// The entries of `keys` that fit in `width` columns, in their original order. Whole entries
/// only; the highest-ranked (least important) go first, the later one on a tie.
pub fn fit_keys(keys: &[Key], width: usize) -> Vec<Key> {
    let mut kept: Vec<Key> = keys.to_vec();
    let total =
        |k: &[Key]| k.iter().map(Key::width).sum::<usize>() + GAP * k.len().saturating_sub(1);
    while total(&kept) > width && !kept.is_empty() {
        let drop = kept
            .iter()
            .enumerate()
            .max_by_key(|(i, k)| (k.rank, *i))
            .map(|(i, _)| i)
            .unwrap_or(0);
        kept.remove(drop);
    }
    kept
}

fn footer_line(keys: &[Key], width: usize) -> Line<'static> {
    let mut spans = Vec::new();
    for (i, key) in fit_keys(keys, width.saturating_sub(1)).iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled(key.keys, Style::new().bold()));
        spans.push(Span::styled(
            format!(" {}", key.label),
            theme::style(Tone::Muted),
        ));
    }
    Line::from(spans)
}

/// `5h 24h 7d 30d all` with the selected window reversed and bold (a visible marker, not
/// only a list). Each label is padded with one space on each side.
pub fn window_tabs(selected: Window) -> Line<'static> {
    let spans: Vec<Span<'static>> = Window::ALL
        .iter()
        .map(|window| {
            let label = format!(" {window} ");
            if *window == selected {
                Span::styled(label, theme::style(Tone::Selected))
            } else {
                Span::raw(label)
            }
        })
        .collect();
    Line::from(spans)
}

fn truncate(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let keep = width.saturating_sub(1);
    let mut out: String = text.chars().take(keep).collect();
    if width > 0 {
        out.push('…');
    }
    out
}

/// Draw header and footer into `area` and return the body area between them.
pub fn frame(frame: &mut Frame, area: Rect, title: &str, window: Window, keys: &[Key]) -> Rect {
    let [header, _gap, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(area);

    let tabs = window_tabs(window);
    let tabs_width = tabs.width() as u16;
    let [title_area, tabs_area] =
        Layout::horizontal([Constraint::Fill(1), Constraint::Length(tabs_width)]).areas(header);
    let title_text = truncate(
        &format!(" toktop {title}"),
        usize::from(title_area.width).saturating_sub(1),
    );
    frame.render_widget(
        Paragraph::new(Span::styled(title_text, Style::new().bold())),
        title_area,
    );
    frame.render_widget(Paragraph::new(tabs), tabs_area);
    frame.render_widget(
        Paragraph::new(footer_line(keys, usize::from(footer.width))),
        footer,
    );
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYS: &[Key] = &[
        Key::new("j/k", "select", 2),
        Key::new("Enter", "open", 2),
        Key::new("1-5", "window", 3),
        Key::new("?", "help", 1),
        Key::new("q", "quit", 0),
    ];

    fn text(keys: &[Key]) -> String {
        keys.iter()
            .map(|k| format!("{} {}", k.keys, k.label))
            .collect::<Vec<_>>()
            .join("  ")
    }

    #[test]
    fn everything_fits_when_wide() {
        assert_eq!(fit_keys(KEYS, 200).len(), KEYS.len());
    }

    #[test]
    fn least_important_keys_go_first_without_cutting_a_word() {
        let full = text(KEYS).chars().count();
        let mut previous = KEYS.len();
        for width in (0..=full).rev() {
            let kept = fit_keys(KEYS, width);
            assert!(kept.len() <= previous);
            previous = kept.len();
            if !kept.is_empty() {
                assert!(text(&kept).chars().count() <= width);
            }
        }
        let kept = fit_keys(KEYS, full - 1);
        assert!(!kept.iter().any(|k| k.keys == "1-5"), "rank 3 drops first");
        let narrow = fit_keys(KEYS, "? help  q quit".len());
        assert_eq!(
            narrow.iter().map(|k| k.keys).collect::<Vec<_>>(),
            vec!["?", "q"]
        );
        let tiny = fit_keys(KEYS, "q quit".len());
        assert_eq!(tiny.len(), 1);
        assert_eq!(tiny[0].keys, "q");
    }

    #[test]
    fn equal_rank_drops_the_later_entry() {
        let keys = [Key::new("a", "one", 1), Key::new("b", "two", 1)];
        let kept = fit_keys(&keys, "a one".len());
        assert_eq!(kept[0].keys, "a");
    }

    #[test]
    fn selected_tab_is_marked_by_style() {
        let line = window_tabs(Window::D7);
        let marked: Vec<_> = line
            .spans
            .iter()
            .filter(|s| s.style.add_modifier.contains(Modifier::REVERSED))
            .map(|s| s.content.trim().to_owned())
            .collect();
        assert_eq!(marked, vec!["7d"]);
    }
}

//! Semantic style tokens: views ask for a [`Tone`], never for a colour. With `NO_COLOR` set
//! every tone is told apart by bold, reverse, dim or italic instead, and [`Tone::symbol`]
//! gives a glyph for places that show one.

use ratatui::style::{Color, Modifier, Style};

/// What a piece of text means. One token per state a view needs to tell apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Warn,
    Exhausted,
    Stale,
    /// The highlighted row or tab.
    Selected,
    /// Secondary text: notes, hints, empty cells.
    Muted,
}

impl Tone {
    /// A glyph that carries the state without colour.
    pub fn symbol(self) -> &'static str {
        match self {
            Tone::Ok => "●",
            Tone::Warn => "▲",
            Tone::Exhausted => "✖",
            Tone::Stale => "◌",
            Tone::Selected => "▶",
            Tone::Muted => "·",
        }
    }
}

/// Maps tones to styles; `color` is false when `NO_COLOR` is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub color: bool,
}

impl Theme {
    pub const fn new(color: bool) -> Self {
        Self { color }
    }

    /// Colour unless the `NO_COLOR` environment variable is set to a non-empty value.
    pub fn from_env() -> Self {
        Self::new(std::env::var_os("NO_COLOR").map_or(true, |v| v.is_empty()))
    }

    pub fn style(self, tone: Tone) -> Style {
        if self.color {
            match tone {
                Tone::Ok => Style::new().fg(Color::Green),
                Tone::Warn => Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
                Tone::Exhausted => Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
                Tone::Stale => Style::new().fg(Color::Yellow),
                Tone::Selected => Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD),
                Tone::Muted => Style::new().fg(Color::DarkGray),
            }
        } else {
            match tone {
                Tone::Ok => Style::new(),
                Tone::Warn => Style::new().add_modifier(Modifier::BOLD),
                Tone::Exhausted => Style::new().add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                Tone::Stale => Style::new().add_modifier(Modifier::ITALIC),
                Tone::Selected => Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD),
                Tone::Muted => Style::new().add_modifier(Modifier::DIM),
            }
        }
    }
}

/// The theme for this process, read from the environment on each call (cheap, and lets a
/// test or a wrapper change `NO_COLOR` without a restart).
pub fn active() -> Theme {
    Theme::from_env()
}

/// Style for `tone` under the active theme.
pub fn style(tone: Tone) -> Style {
    active().style(tone)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Tone; 6] = [
        Tone::Ok,
        Tone::Warn,
        Tone::Exhausted,
        Tone::Stale,
        Tone::Selected,
        Tone::Muted,
    ];

    #[test]
    fn plain_theme_tells_every_tone_apart_without_colour() {
        let theme = Theme::new(false);
        for tone in ALL {
            let s = theme.style(tone);
            assert_eq!(s.fg, None, "{tone:?} must not set a colour");
            assert_eq!(s.bg, None);
        }
        // Ok is the baseline; every other tone differs from it and from each other.
        for (i, a) in ALL.iter().enumerate() {
            for b in &ALL[i + 1..] {
                assert_ne!(theme.style(*a), theme.style(*b), "{a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn symbols_are_distinct() {
        for (i, a) in ALL.iter().enumerate() {
            for b in &ALL[i + 1..] {
                assert_ne!(a.symbol(), b.symbol());
            }
        }
    }

    #[test]
    fn colour_theme_uses_colour_for_state_tones() {
        let theme = Theme::new(true);
        assert_eq!(theme.style(Tone::Ok).fg, Some(Color::Green));
        assert_eq!(theme.style(Tone::Exhausted).fg, Some(Color::Red));
    }
}

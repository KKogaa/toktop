//! Reusable widgets. Pure: plain values in, a styled [`Line`] out, so any view can use them.

use ratatui::prelude::*;

use super::theme::{self, Tone};

const MIN_BAR: usize = 6;
const MAX_BAR: usize = 30;
const PCT_WIDTH: usize = 9;
const GAP: usize = 2;
/// `resets 10d23h`.
const RESETS_WIDTH: usize = 13;
/// `as of 12:30`.
const AS_OF_WIDTH: usize = 11;

/// One gauge row: `● label  ██████░░░░  62% left  resets 2h13m  as of 12:30`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GaugeRow<'a> {
    pub label: &'a str,
    /// Share still available, 0 to 100; `None` when unknown.
    pub percent_left: Option<f64>,
    /// Time until the window resets, already formatted (`2h13m`).
    pub resets_in: Option<&'a str>,
    pub tone: Tone,
    /// When the reading was taken, already formatted (`12:30`).
    pub as_of: Option<&'a str>,
}

fn truncate(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return format!("{text:<width$}");
    }
    let mut out: String = text.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Render `row` into at most `width` columns. `label_width` columns are reserved for the
/// label so rows in a list line up. When space runs out the as-of note goes first, then
/// the reset time, then the bar shrinks; the symbol, label and percentage stay.
pub fn gauge_line(row: &GaugeRow, width: usize, label_width: usize) -> Line<'static> {
    let tone_style = theme::style(row.tone);
    let muted = theme::style(Tone::Muted);

    let pct = match row.percent_left {
        Some(p) => format!(
            "{:>PCT_WIDTH$}",
            format!("{:.0}% left", p.clamp(0.0, 100.0))
        ),
        None => format!("{:>PCT_WIDTH$}", "n/a"),
    };
    // Reserve the optional columns whether or not this row has a value, so the bars of
    // different rows line up.
    let resets = format!(
        "{:<RESETS_WIDTH$}",
        row.resets_in
            .map_or(String::new(), |r| format!("resets {r}"))
    );
    let as_of = format!(
        "{:<AS_OF_WIDTH$}",
        row.as_of.map_or(String::new(), |a| format!("as of {a}"))
    );

    let fixed = 2 + label_width + GAP + PCT_WIDTH;
    let needed = |with_resets: bool, with_as_of: bool| {
        fixed
            + GAP
            + MIN_BAR
            + if with_resets { GAP + RESETS_WIDTH } else { 0 }
            + if with_as_of { GAP + AS_OF_WIDTH } else { 0 }
    };
    let (mut show_resets, mut show_as_of) = (true, true);
    if needed(show_resets, show_as_of) > width {
        show_as_of = false;
    }
    if needed(show_resets, show_as_of) > width {
        show_resets = false;
    }
    let tail = if show_resets { GAP + RESETS_WIDTH } else { 0 }
        + if show_as_of { GAP + AS_OF_WIDTH } else { 0 };
    let bar_width = width.saturating_sub(fixed + GAP + tail).min(MAX_BAR);

    let mut spans = vec![
        Span::styled(row.tone.symbol(), tone_style),
        Span::raw(" "),
        Span::raw(truncate(row.label, label_width)),
    ];
    if bar_width > 0 {
        let filled = row
            .percent_left
            .map_or(0, |p| {
                ((p.clamp(0.0, 100.0) / 100.0) * bar_width as f64).round() as usize
            })
            .min(bar_width);
        spans.push(Span::raw("  "));
        spans.push(Span::styled("█".repeat(filled), tone_style));
        spans.push(Span::styled("░".repeat(bar_width - filled), muted));
    }
    spans.push(Span::raw("  "));
    spans.push(Span::styled(pct, tone_style));
    if show_resets {
        spans.push(Span::styled(format!("  {}", resets), muted));
    }
    if show_as_of {
        spans.push(Span::styled(format!("  {}", as_of), muted));
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn row(tone: Tone) -> GaugeRow<'static> {
        GaugeRow {
            label: "claude 5h",
            percent_left: Some(62.0),
            resets_in: Some("2h13m"),
            tone,
            as_of: Some("12:30"),
        }
    }

    #[test]
    fn full_row_fits_the_width_at_60_and_80() {
        for width in [60, 80] {
            let line = gauge_line(&row(Tone::Ok), width, 10);
            let t = text(&line);
            assert!(t.chars().count() <= width, "{width}: {t:?}");
            assert!(
                t.contains("62% left") && t.contains("resets 2h13m") && t.contains("as of 12:30")
            );
        }
    }

    #[test]
    fn narrow_rows_drop_as_of_then_resets_but_keep_the_percentage() {
        let t = text(&gauge_line(&row(Tone::Ok), 48, 10));
        assert!(!t.contains("as of") && t.contains("resets"), "{t:?}");
        let t = text(&gauge_line(&row(Tone::Ok), 36, 10));
        assert!(!t.contains("resets") && t.contains("62% left"), "{t:?}");
        for w in 25..80 {
            let t = text(&gauge_line(&row(Tone::Ok), w, 10));
            assert!(t.chars().count() <= w.max(25), "{w}: {t:?}");
        }
    }

    #[test]
    fn symbol_tells_states_apart_without_colour() {
        let symbols: Vec<String> = [Tone::Ok, Tone::Warn, Tone::Exhausted, Tone::Stale]
            .iter()
            .map(|t| {
                text(&gauge_line(&row(*t), 60, 10))
                    .chars()
                    .next()
                    .unwrap()
                    .to_string()
            })
            .collect();
        for (i, a) in symbols.iter().enumerate() {
            for b in &symbols[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn unknown_percentage_shows_na_and_an_empty_bar() {
        let r = GaugeRow {
            percent_left: None,
            ..row(Tone::Stale)
        };
        let t = text(&gauge_line(&r, 60, 10));
        assert!(t.contains("n/a") && !t.contains('█'), "{t:?}");
    }
}

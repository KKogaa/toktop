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

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GaugeRow<'a> {
    pub label: &'a str,
    /// Share still available, 0 to 100; `None` when unknown.
    pub percent_left: Option<f64>,
    pub pace: Option<f64>,
    /// Time until the window resets, already formatted (`2h13m`).
    pub resets_in: Option<&'a str>,
    pub tone: Tone,
    /// When the reading was taken, already formatted (`12:30`).
    pub as_of: Option<&'a str>,
}

fn format_pace(pace: Option<f64>) -> String {
    match pace {
        Some(p) if p >= 100.0 => format!("pace {p:.0}"),
        Some(p) if p >= 10.0 => format!("pace {p:.1}"),
        Some(p) => format!("pace {p:.2}"),
        None => String::new(),
    }
}

pub fn pace_display_width(pace: Option<f64>) -> usize {
    format_pace(pace).chars().count()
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
pub fn gauge_line(
    row: &GaugeRow,
    width: usize,
    label_width: usize,
    pace_width: usize,
) -> Line<'static> {
    let tone_style = theme::style(row.tone);
    let muted = theme::style(Tone::Muted);

    let pct = match row.percent_left {
        Some(p) => format!(
            "{:>PCT_WIDTH$}",
            format!("{:.0}% left", p.clamp(0.0, 100.0))
        ),
        None => format!("{:>PCT_WIDTH$}", "n/a"),
    };
    let pace = format_pace(row.pace);
    let pace_style = if row.tone != Tone::Stale && row.pace.is_some_and(|p| p > 1.0) {
        theme::style(Tone::Warn)
    } else {
        muted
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
    let needed = |with_pace: bool, with_resets: bool, with_as_of: bool| {
        fixed
            + GAP
            + MIN_BAR
            + if with_pace { GAP + pace_width } else { 0 }
            + if with_resets { GAP + RESETS_WIDTH } else { 0 }
            + if with_as_of { GAP + AS_OF_WIDTH } else { 0 }
    };
    let (mut show_pace, mut show_resets, mut show_as_of) = (pace_width > 0, true, true);
    if needed(show_pace, show_resets, show_as_of) > width {
        show_as_of = false;
    }
    if needed(show_pace, show_resets, show_as_of) > width {
        show_pace = false;
    }
    if needed(show_pace, show_resets, show_as_of) > width {
        show_resets = false;
    }
    let tail = if show_pace { GAP + pace_width } else { 0 }
        + if show_resets { GAP + RESETS_WIDTH } else { 0 }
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
    if show_pace {
        spans.push(Span::styled(format!("  {pace:<pace_width$}"), pace_style));
    }
    if show_resets {
        spans.push(Span::styled(format!("  {resets}"), muted));
    }
    if show_as_of {
        spans.push(Span::styled(format!("  {as_of}"), muted));
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gauge_line_at(row: &GaugeRow, width: usize, label_width: usize) -> Line<'static> {
        gauge_line(row, width, label_width, pace_display_width(row.pace))
    }

    fn text(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn row(tone: Tone) -> GaugeRow<'static> {
        GaugeRow {
            label: "claude 5h",
            percent_left: Some(62.0),
            pace: Some(0.68),
            resets_in: Some("2h13m"),
            tone,
            as_of: Some("12:30"),
        }
    }

    #[test]
    fn full_row_fits_the_width_at_60_and_80() {
        let line_80 = gauge_line_at(&row(Tone::Ok), 80, 10);
        let t80 = text(&line_80);
        assert!(t80.chars().count() <= 80, "80: {t80:?}");
        assert!(
            t80.contains("62% left")
                && t80.contains("pace 0.68")
                && t80.contains("resets 2h13m")
                && t80.contains("as of 12:30"),
            "{t80:?}"
        );

        let line_60 = gauge_line_at(&row(Tone::Ok), 60, 10);
        let t60 = text(&line_60);
        assert!(t60.chars().count() <= 60, "60: {t60:?}");
        assert!(
            t60.contains("62% left") && t60.contains("pace 0.68") && t60.contains("resets 2h13m"),
            "{t60:?}"
        );
    }

    #[test]
    fn narrow_rows_drop_as_of_then_pace_then_resets_but_keep_the_percentage() {
        let t = text(&gauge_line_at(&row(Tone::Ok), 58, 10));
        assert!(
            !t.contains("as of") && t.contains("pace 0.68") && t.contains("resets"),
            "{t:?}"
        );
        let t = text(&gauge_line_at(&row(Tone::Ok), 48, 10));
        assert!(!t.contains("pace") && t.contains("resets"), "{t:?}");
        let t = text(&gauge_line_at(&row(Tone::Ok), 36, 10));
        assert!(!t.contains("resets") && t.contains("62% left"), "{t:?}");
        for w in 25..80 {
            let t = text(&gauge_line_at(&row(Tone::Ok), w, 10));
            assert!(t.chars().count() <= w.max(25), "{w}: {t:?}");
        }
    }

    #[test]
    fn over_pace_uses_warn_style_unless_stale() {
        let hot = GaugeRow {
            pace: Some(1.42),
            ..row(Tone::Ok)
        };
        let line = gauge_line_at(&hot, 80, 10);
        let pace_span = line
            .spans
            .iter()
            .find(|s| s.content.contains("pace 1.42"))
            .unwrap();
        assert_eq!(pace_span.style, theme::style(Tone::Warn));

        let stale = GaugeRow {
            pace: Some(1.42),
            ..row(Tone::Stale)
        };
        let stale_line = gauge_line_at(&stale, 80, 10);
        let stale_span = stale_line
            .spans
            .iter()
            .find(|s| s.content.contains("pace 1.42"))
            .unwrap();
        assert_eq!(stale_span.style, theme::style(Tone::Muted));
    }

    #[test]
    fn symbol_tells_states_apart_without_colour() {
        let symbols: Vec<String> = [Tone::Ok, Tone::Warn, Tone::Exhausted, Tone::Stale]
            .iter()
            .map(|t| {
                text(&gauge_line_at(&row(*t), 60, 10))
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
        let t = text(&gauge_line_at(&r, 60, 10));
        assert!(t.contains("n/a") && !t.contains('█'), "{t:?}");
    }
}

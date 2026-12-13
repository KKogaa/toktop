//! Models view: one harness's models for the selected window, opened from a home row.
//! Columns are input, output, estimated cost and cache hit %; a total row closes the table.

use std::path::Path;

use ratatui::prelude::*;
use ratatui::widgets::{Cell, Paragraph, Row, Table, Wrap};

use super::chrome::{self, Key};
use super::overview::format_tokens;
use super::theme::{self, Tone};
use crate::cache::{hit_ratio, CacheFields};
use crate::pricing::{config_path, Prices};
use crate::sources::{CollectedSource, Harness, ModelUsage, Roots, Status};
use crate::usage::{UsageTotals, Window};

const KEYS: &[Key] = &[
    Key::new("Esc", "back", 0),
    Key::new("1-5", "window", 2),
    Key::new("?", "help", 1),
    Key::new("q", "quit", 0),
];

const TOKENS_W: u16 = 7;
const COST_W: u16 = 9;
const CACHE_W: u16 = 5;
/// Column gaps of the table (default ratatui spacing).
const GAPS: u16 = 4;
/// Never squeeze the model column below this, whatever the terminal width.
const MIN_MODEL_W: u16 = 12;

/// Which harness the models view lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelsState {
    pub harness: Harness,
}

impl Default for ModelsState {
    fn default() -> Self {
        Self {
            harness: Harness::ClaudeCode,
        }
    }
}

/// One formatted table line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelLine {
    pub model: String,
    pub input: String,
    pub output: String,
    pub cost: String,
    pub cache: String,
}

/// What the view shows for one harness and window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Table {
        rows: Vec<ModelLine>,
        total: ModelLine,
    },
    Empty(Vec<String>),
}

fn cost_text(usd: Option<f64>, partial: bool) -> String {
    match usd {
        None => "n/a".to_owned(),
        Some(usd) if partial => format!("${usd:.2}*"),
        Some(usd) => format!("${usd:.2}"),
    }
}

fn cache_text(ratio: Option<f64>) -> String {
    ratio.map_or_else(|| "n/a".to_owned(), |r| format!("{:.0}%", r * 100.0))
}

fn line(model: String, totals: &UsageTotals, cost: String, cache: Option<f64>) -> ModelLine {
    ModelLine {
        model,
        input: format_tokens(totals.input),
        output: format_tokens(totals.output),
        cost,
        cache: cache_text(cache),
    }
}

fn model_tokens(m: &ModelUsage) -> u64 {
    m.input + m.output + m.cache_read + m.cache_write
}

/// Models of `harness` in `window`, busiest first, with a total; or the empty-state lines.
pub fn content(
    collected: &[CollectedSource],
    harness: Harness,
    window: Window,
    now_ms: i64,
    prices: &Prices,
    roots: &Roots,
) -> Content {
    let Some(source) = collected.iter().find(|s| s.harness == harness) else {
        return Content::Empty(vec![format!("{} was not collected.", harness.name())]);
    };
    let status = source.status_for_window_with_prices(window, now_ms, prices);
    match status.status {
        Status::NotFound => {
            let paths = if status.paths.is_empty() {
                roots.candidates(harness)
            } else {
                status.paths.clone()
            };
            let mut lines = vec![format!("{} not found. Searched:", harness.name())];
            lines.extend(paths.iter().map(|p| format!("  {}", p.display())));
            return Content::Empty(lines);
        }
        Status::UnsupportedSchema => {
            let hint = status.hint.as_deref().unwrap_or("upgrade toktop");
            return Content::Empty(vec![format!(
                "{}: unsupported schema: {hint}",
                harness.name()
            )]);
        }
        Status::Found => {}
    }
    if status.usage.is_empty() {
        return Content::Empty(vec![
            format!("No {} usage in {window}.", harness.name()),
            "Try a wider window: 1-5.".to_owned(),
        ]);
    }
    let mut models = status.usage;
    models.sort_by(|a, b| {
        model_tokens(b)
            .cmp(&model_tokens(a))
            .then_with(|| a.model.cmp(&b.model))
    });
    let reports_cache = CacheFields::of(harness).read;
    let priced: Vec<f64> = models.iter().filter_map(|m| m.cost_usd).collect();
    let total_cost = (!priced.is_empty()).then(|| priced.iter().sum::<f64>());
    let partial = priced.len() < models.len();
    let rows = models
        .iter()
        .map(|m| {
            let totals = UsageTotals {
                input: m.input,
                output: m.output,
                cache_read: m.cache_read,
                cache_write: m.cache_write,
            };
            line(
                m.model.clone(),
                &totals,
                cost_text(m.cost_usd, false),
                m.cache_hit_ratio,
            )
        })
        .collect();
    let total = line(
        "total".to_owned(),
        &status.totals,
        cost_text(total_cost, partial),
        reports_cache.then(|| hit_ratio(&status.totals)).flatten(),
    );
    Content::Table { rows, total }
}

/// `name` cut to `width` columns, ending in `…` when it was shortened.
pub fn shorten(name: &str, width: usize) -> String {
    if name.chars().count() <= width {
        return name.to_owned();
    }
    let mut out: String = name.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn table(rows: &[ModelLine], total: &ModelLine, width: u16) -> Table<'static> {
    let model_w = width
        .saturating_sub(TOKENS_W * 2 + COST_W + CACHE_W + GAPS)
        .max(MIN_MODEL_W);
    let cells = |l: &ModelLine| {
        let right = |s: &str| Cell::from(Line::from(s.to_owned()).right_aligned());
        vec![
            Cell::from(shorten(&l.model, usize::from(model_w))),
            right(&l.input),
            right(&l.output),
            right(&l.cost),
            right(&l.cache),
        ]
    };
    let mut body: Vec<Row> = rows.iter().map(|l| Row::new(cells(l))).collect();
    body.push(Row::new(cells(total)).bold());
    let numeric = |s: &'static str| Cell::from(Line::from(s).right_aligned());
    Table::new(
        body,
        [
            Constraint::Length(model_w),
            Constraint::Length(TOKENS_W),
            Constraint::Length(TOKENS_W),
            Constraint::Length(COST_W),
            Constraint::Length(CACHE_W),
        ],
    )
    .header(
        Row::new(vec![
            Cell::from("model"),
            numeric("input"),
            numeric("output"),
            numeric("cost"),
            numeric("cache"),
        ])
        .bold(),
    )
}

/// Draw the models view, reading `pricing.toml` from the usual place.
#[allow(clippy::too_many_arguments)]
pub fn render(
    frame: &mut Frame,
    area: Rect,
    window: Window,
    collected: Option<&[CollectedSource]>,
    state: &ModelsState,
    stale: bool,
    roots: &Roots,
    now_ms: i64,
) {
    render_with_pricing(
        frame,
        area,
        window,
        collected,
        state,
        stale,
        roots,
        &config_path(roots),
        now_ms,
    );
}

/// [`render`] with an explicit `pricing.toml` path.
#[allow(clippy::too_many_arguments)]
pub fn render_with_pricing(
    frame: &mut Frame,
    area: Rect,
    window: Window,
    collected: Option<&[CollectedSource]>,
    state: &ModelsState,
    stale: bool,
    roots: &Roots,
    pricing_path: &Path,
    now_ms: i64,
) {
    let title = if stale {
        format!("models: {} · stale", state.harness.name())
    } else {
        format!("models: {}", state.harness.name())
    };
    let body = chrome::frame(frame, area, &title, window, KEYS);
    let (prices, notice) = Prices::load_or_builtin(pricing_path);
    let body = match notice {
        Some(notice) => {
            let width = usize::from(body.width.max(1));
            let rows = notice.chars().count().div_ceil(width).clamp(1, 2) as u16;
            let [main, notice_area] =
                Layout::vertical([Constraint::Min(1), Constraint::Length(rows)]).areas(body);
            frame.render_widget(
                Paragraph::new(Span::styled(notice, theme::style(Tone::Warn)))
                    .wrap(Wrap { trim: true }),
                notice_area,
            );
            main
        }
        None => body,
    };
    let Some(collected) = collected else {
        frame.render_widget(Paragraph::new("collecting usage..."), body);
        return;
    };
    match content(collected, state.harness, window, now_ms, &prices, roots) {
        Content::Empty(lines) => {
            let text: Vec<Line> = lines
                .into_iter()
                .map(|l| Line::from(Span::styled(l, theme::style(Tone::Muted))))
                .collect();
            frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), body);
        }
        Content::Table { rows, total } => {
            let partial = total.cost.ends_with('*');
            let keep = usize::from(body.height)
                .saturating_sub(2 + usize::from(partial))
                .max(1);
            let rows = &rows[..rows.len().min(keep)];
            let table_height = rows.len() as u16 + 2;
            let [main, note] = Layout::vertical([
                Constraint::Length(table_height.min(body.height)),
                Constraint::Length(u16::from(partial)),
            ])
            .areas(body);
            frame.render_widget(table(rows, &total, body.width), main);
            if partial {
                frame.render_widget(
                    Paragraph::new(Span::styled(
                        "* excl. unpriced models; API-equivalent estimate",
                        theme::style(Tone::Muted),
                    )),
                    note,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shorten_ends_in_an_ellipsis_and_keeps_the_width() {
        assert_eq!(shorten("short", 10), "short");
        assert_eq!(shorten("exactly-ten", 11), "exactly-ten");
        let cut = shorten("claude-opus-4-5-20251101-extended", 12);
        assert_eq!(cut.chars().count(), 12);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn cost_marks_a_partial_total_and_unpriced_rows() {
        assert_eq!(cost_text(None, false), "n/a");
        assert_eq!(cost_text(Some(1.5), false), "$1.50");
        assert_eq!(cost_text(Some(1.5), true), "$1.50*");
    }
}

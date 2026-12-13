//! Route view: which model `fleet-route` would pick for each role right now. The list shows
//! each pick in full with its fallbacks folded into `+N more`; Enter opens the whole chain for
//! the selected role, with the reason every skipped model was passed over.

use std::cell::Cell;

use ratatui::prelude::*;
use ratatui::widgets::Paragraph;

use super::chrome::{self, Key};
use super::headroom::wrap;
use super::theme::{self, Tone};
use crate::fleet::{CandidateStatus, RoleRoute, RouteCandidate, RoutePreview};
use crate::usage::Window;

const LIST_KEYS: &[Key] = &[
    Key::new("j/k", "select", 2),
    Key::new("Enter", "chain", 1),
    Key::new("1-5", "window", 3),
    Key::new("r", "back", 2),
    Key::new("h", "headroom", 4),
    Key::new("p", "projects", 4),
    Key::new("?", "help", 1),
    Key::new("q", "quit", 0),
];

const DETAIL_KEYS: &[Key] = &[
    Key::new("Esc", "list", 1),
    Key::new("j/k", "scroll", 2),
    Key::new("1-5", "window", 3),
    Key::new("?", "help", 1),
    Key::new("q", "quit", 0),
];

/// Longest role name given its own column; longer names are cut with an ellipsis.
const MAX_ROLE_WIDTH: usize = 12;

/// Selection, the open chain and its scroll position for the route view.
///
/// The view records how many roles and how many scroll steps it had room for, so key
/// presses can stop at the ends without knowing the preview.
#[derive(Debug, Clone, Default)]
pub struct RouteState {
    pub selected: usize,
    /// The chain details for the selected role are open.
    pub open: bool,
    pub scroll: usize,
    roles: Cell<usize>,
    max_scroll: Cell<usize>,
}

impl RouteState {
    pub fn move_up(&mut self) {
        if self.open {
            self.scroll = self.scroll.saturating_sub(1);
        } else {
            self.selected = self.selected.saturating_sub(1);
        }
    }

    pub fn move_down(&mut self) {
        if self.open {
            self.scroll = (self.scroll + 1).min(self.max_scroll.get());
        } else {
            let last = self.roles.get().saturating_sub(1);
            self.selected = (self.selected + 1).min(last);
        }
    }

    /// Open the chain details for the selected role.
    pub fn select(&mut self) {
        if self.roles.get() > 0 {
            self.open = true;
            self.scroll = 0;
        }
    }

    /// Close the details. Returns `true` when it consumed the back navigation.
    pub fn go_back(&mut self) -> bool {
        let was_open = self.open;
        self.open = false;
        self.scroll = 0;
        was_open
    }

    /// Close the details when leaving the view.
    pub fn reset(&mut self) {
        self.go_back();
    }
}

/// Draw the route list.
pub fn render(frame: &mut Frame, area: Rect, preview: &RoutePreview, window: Window) {
    render_state(frame, area, preview, window, &RouteState::default());
}

pub fn render_pending(frame: &mut Frame, area: Rect, window: Window) {
    let inner = chrome::frame(frame, area, "route", window, LIST_KEYS);
    frame.render_widget(
        Paragraph::new("loading fleet-route pick...").style(theme::style(Tone::Muted)),
        inner,
    );
}

/// Draw the route list, or the selected role's chain when `state.open`.
pub fn render_state(
    frame: &mut Frame,
    area: Rect,
    preview: &RoutePreview,
    window: Window,
    state: &RouteState,
) {
    state.roles.set(preview.roles.len());
    let selected = state.selected.min(preview.roles.len().saturating_sub(1));
    let open_role = state.open.then(|| preview.roles.get(selected)).flatten();

    let title = match (open_role, preview.source.is_estimate()) {
        (Some(role), true) => format!("route: {} · estimate", role.role),
        (Some(role), false) => format!("route: {}", role.role),
        (None, true) => "route · estimate".to_owned(),
        (None, false) => "route".to_owned(),
    };
    let keys = if open_role.is_some() {
        DETAIL_KEYS
    } else {
        LIST_KEYS
    };
    let inner = chrome::frame(frame, area, &title, window, keys);

    let width = usize::from(inner.width.max(1));
    let notices = notice_lines(preview, width);
    let notice_height = notices.len().min(usize::from(inner.height)) as u16;
    let [body, notice_area] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(notice_height)]).areas(inner);
    frame.render_widget(Paragraph::new(notices), notice_area);

    if let Some(role) = open_role {
        let lines = detail_lines(role, width);
        let max_scroll = lines.len().saturating_sub(usize::from(body.height));
        state.max_scroll.set(max_scroll);
        let scroll = state.scroll.min(max_scroll) as u16;
        frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), body);
    } else if preview.roles.is_empty() && preview.models_loaded {
        frame.render_widget(
            Paragraph::new("no roles configured in fleet-models.json")
                .style(theme::style(Tone::Muted)),
            body,
        );
    } else {
        let (lines, selected_end) = list_lines(preview, selected, width);
        let height = usize::from(body.height);
        let offset = selected_end
            .map_or(0, |end| (end + 1).saturating_sub(height))
            .min(lines.len().saturating_sub(height));
        let visible: Vec<Line> = lines.into_iter().skip(offset).take(height).collect();
        frame.render_widget(Paragraph::new(visible), body);
    }
}

fn notice_lines(preview: &RoutePreview, width: usize) -> Vec<Line<'static>> {
    preview
        .source
        .estimate_notice()
        .into_iter()
        .chain(preview.notices.iter().cloned())
        .flat_map(|n| wrap(&n, width))
        .map(|l| Line::from(l).style(theme::style(Tone::Warn)))
        .collect()
}

fn list_lines(
    preview: &RoutePreview,
    selected: usize,
    width: usize,
) -> (Vec<Line<'static>>, Option<usize>) {
    let role_width = preview
        .roles
        .iter()
        .map(|r| r.role.chars().count())
        .max()
        .unwrap_or(0)
        .min(MAX_ROLE_WIDTH);
    let mut lines = Vec::new();
    let mut selected_end = None;
    for (i, role) in preview.roles.iter().enumerate() {
        lines.extend(role_lines(role, i == selected, role_width, width));
        if i == selected && !lines.is_empty() {
            selected_end = Some(lines.len() - 1);
        }
    }
    (lines, selected_end)
}

fn role_lines(
    route: &RoleRoute,
    selected: bool,
    role_width: usize,
    width: usize,
) -> Vec<Line<'static>> {
    let marker = if selected {
        Tone::Selected.symbol()
    } else {
        " "
    };
    let head = format!("{marker} {:<role_width$}", fit(&route.role, role_width));
    let indent = head.chars().count() + 1;
    let avail = width.saturating_sub(indent).max(1);

    let (pick, pick_style, more) = match route.picked() {
        Some(cand) => {
            let more = match route.fallback_chain().count() {
                0 => "no fallback".to_owned(),
                n => format!("+{n} more"),
            };
            (
                format!("{} {}", Tone::Ok.symbol(), cand.label()),
                theme::style(Tone::Ok),
                more,
            )
        }
        None => (
            format!("{} no eligible model", Tone::Exhausted.symbol()),
            theme::style(Tone::Exhausted),
            format!("{} skipped", route.candidates.len()),
        ),
    };

    let head_style = if selected {
        theme::style(Tone::Selected)
    } else if route.has_no_eligible() {
        theme::style(Tone::Warn)
    } else {
        Style::new()
    };
    let muted = theme::style(Tone::Muted);

    let pick_lines = wrap(&pick, avail);
    let last = pick_lines.last().map_or(0, |l| l.chars().count());
    let more_inline = last + 2 + more.chars().count() <= avail;
    let count = pick_lines.len();

    let mut lines: Vec<Line<'static>> = Vec::new();
    for (i, text) in pick_lines.into_iter().enumerate() {
        let mut spans = if i == 0 {
            vec![Span::styled(head.clone(), head_style), Span::raw(" ")]
        } else {
            vec![Span::raw(" ".repeat(indent))]
        };
        spans.push(Span::styled(text, pick_style));
        if i + 1 == count && more_inline {
            spans.push(Span::styled(format!("  {more}"), muted));
        }
        lines.push(Line::from(spans));
    }
    if !more_inline {
        lines.push(Line::from(vec![
            Span::raw(" ".repeat(indent + 2)),
            Span::styled(more, muted),
        ]));
    }
    lines.extend(role_annotations(route, indent, avail));
    lines
}

fn role_annotations(route: &RoleRoute, indent: usize, avail: usize) -> Vec<Line<'static>> {
    let prefix = " ".repeat(indent);
    let mut lines = Vec::new();
    if let Some(balanced) = &route.balanced {
        lines.extend(indented_wrapped_lines(
            &format!("balanced: {}", balanced.reason),
            &prefix,
            avail,
            theme::style(Tone::Muted),
        ));
    }
    for warning in &route.warnings {
        lines.extend(indented_wrapped_lines(
            &format!("{} {warning}", Tone::Warn.symbol()),
            &prefix,
            avail,
            theme::style(Tone::Warn),
        ));
    }
    lines
}

fn indented_wrapped_lines(
    text: &str,
    prefix: &str,
    avail: usize,
    style: Style,
) -> Vec<Line<'static>> {
    wrap(text, avail)
        .into_iter()
        .map(|l| Line::from(vec![Span::raw(prefix.to_owned()), Span::styled(l, style)]))
        .collect()
}

/// The role, who uses it, and every candidate in priority order with its state.
fn detail_lines(route: &RoleRoute, width: usize) -> Vec<Line<'static>> {
    let muted = theme::style(Tone::Muted);
    let mut lines = vec![Line::from(Span::styled(
        route.role.clone(),
        Style::new().bold(),
    ))];
    if !route.agents.is_empty() {
        lines.extend(
            wrap(&format!("agents: {}", route.agents.join(", ")), width)
                .into_iter()
                .map(|l| Line::from(Span::styled(l, muted))),
        );
    }
    if let Some(balanced) = &route.balanced {
        lines.extend(
            wrap(&format!("balanced: {}", balanced.reason), width)
                .into_iter()
                .map(|l| Line::from(Span::styled(l, theme::style(Tone::Warn)))),
        );
    }
    lines.extend(detail_warning_lines(&route.warnings, width));
    lines.push(Line::raw(""));
    if route.candidates.is_empty() {
        lines.push(Line::from(Span::styled("no candidates", muted)));
    }
    for cand in &route.candidates {
        lines.extend(candidate_lines(cand, width));
    }
    lines
}

fn detail_warning_lines(warnings: &[String], width: usize) -> Vec<Line<'static>> {
    warnings
        .iter()
        .flat_map(|w| wrap(&format!("{} {w}", Tone::Warn.symbol()), width))
        .map(|l| Line::from(Span::styled(l, theme::style(Tone::Warn))))
        .collect()
}

fn candidate_lines(cand: &RouteCandidate, width: usize) -> Vec<Line<'static>> {
    let muted = theme::style(Tone::Muted);
    let (symbol, style, note) = match &cand.status {
        CandidateStatus::Picked => (Tone::Ok.symbol(), theme::style(Tone::Ok), "picked".into()),
        CandidateStatus::Fallback => (Tone::Muted.symbol(), Style::new(), "fallback".into()),
        CandidateStatus::Skipped { reason } => match explain(reason) {
            Skip::Exhausted(text) => (
                Tone::Exhausted.symbol(),
                theme::style(Tone::Exhausted),
                text,
            ),
            Skip::NotAllowed(text) => ("-", muted, text),
        },
    };
    let label = format!("{symbol} {}", cand.label());
    let label_width = label.chars().count();
    let note_width = note.chars().count();
    if label_width + 2 + note_width <= width {
        return vec![Line::from(vec![
            Span::styled(label, style),
            Span::styled(format!("  {note}"), muted),
        ])];
    }
    let mut lines: Vec<Line<'static>> = wrap(&label, width)
        .into_iter()
        .map(|l| Line::from(Span::styled(l, style)))
        .collect();
    let indent = 2;
    lines.extend(
        wrap(&note, width.saturating_sub(indent).max(1))
            .into_iter()
            .map(|l| Line::from(vec![Span::raw(" ".repeat(indent)), Span::styled(l, muted)])),
    );
    lines
}

enum Skip {
    Exhausted(String),
    NotAllowed(String),
}

/// Plain wording for a `fleet-route` skip reason, without its `fleet-route mark ... ok` advice.
fn explain(reason: &str) -> Skip {
    if reason == "not in allowed" {
        return Skip::NotAllowed("not allowed".to_owned());
    }
    if reason == "unknown harness" {
        return Skip::NotAllowed(reason.to_owned());
    }
    if reason.contains("marked exhausted") {
        let pool = reason
            .split_once(" pool marked exhausted")
            .map(|(pool, _)| format!("{pool} pool "))
            .unwrap_or_default();
        let when = match reason.find("until ") {
            Some(at) => {
                let rest = &reason[at..];
                let end = rest.find([')', ';']).unwrap_or(rest.len());
                format!("exhausted {}", &rest[..end])
            }
            None => "exhausted, reset time unknown".to_owned(),
        };
        return Skip::Exhausted(format!("{pool}{when}"));
    }
    Skip::Exhausted(reason.to_owned())
}

fn fit(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(model: &str, status: CandidateStatus) -> RouteCandidate {
        RouteCandidate {
            harness: "agy".to_owned(),
            model: model.to_owned(),
            effort: Some("high".to_owned()),
            status,
        }
    }

    fn route(candidates: Vec<RouteCandidate>) -> RoleRoute {
        RoleRoute {
            role: "plan".to_owned(),
            agents: vec!["tech-lead".to_owned()],
            candidates,
            balanced: None,
            warnings: Vec::new(),
        }
    }

    fn text(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.to_string()).collect()
    }

    fn skipped(reason: &str) -> CandidateStatus {
        CandidateStatus::Skipped {
            reason: reason.to_owned(),
        }
    }

    #[test]
    fn pick_is_shown_in_full_with_a_more_count() {
        let r = route(vec![
            cand("a", CandidateStatus::Picked),
            cand("b", CandidateStatus::Fallback),
            cand("c", CandidateStatus::Fallback),
        ]);
        assert_eq!(
            text(&role_lines(&r, false, 4, 60)),
            vec!["  plan ● agy a (high)  +2 more"]
        );
    }

    #[test]
    fn more_moves_to_its_own_line_when_it_does_not_fit() {
        let r = route(vec![
            cand("a-very-long-model-name", CandidateStatus::Picked),
            cand("b", CandidateStatus::Fallback),
        ]);
        let lines = text(&role_lines(&r, true, 4, 44));
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].starts_with("▶ plan ● agy a-very-long-model-name"));
        assert_eq!(lines[1].trim(), "+1 more");
    }

    #[test]
    fn a_pick_wider_than_the_row_wraps_instead_of_cutting() {
        let r = route(vec![cand(
            "a-very-long-model-name-that-keeps-going",
            CandidateStatus::Picked,
        )]);
        let lines = text(&role_lines(&r, false, 4, 30));
        let joined = lines.join(" ");
        assert!(joined.contains("(high)"), "{lines:?}");
        assert!(lines.iter().all(|l| l.chars().count() <= 30), "{lines:?}");
    }

    #[test]
    fn no_pick_shows_the_exhausted_symbol_and_skipped_count() {
        let r = route(vec![cand("a", skipped("marked exhausted (until x)"))]);
        let lines = text(&role_lines(&r, false, 4, 60));
        assert_eq!(lines, vec!["  plan ✖ no eligible model  1 skipped"]);
    }

    #[test]
    fn detail_lists_every_candidate_with_its_reason() {
        let r = route(vec![
            cand(
                "a",
                skipped("marked exhausted (until 2026-12-01T16:00:00Z)"),
            ),
            cand("b", skipped("not in allowed")),
            cand("c", CandidateStatus::Picked),
            cand("d", CandidateStatus::Fallback),
            cand("e", skipped("gemini pool marked exhausted (until later)")),
        ]);
        let lines = text(&detail_lines(&r, 80));
        assert!(lines.contains(&"agents: tech-lead".to_owned()));
        assert!(
            lines.contains(&"✖ agy a (high)  exhausted until 2026-12-01T16:00:00Z".to_owned()),
            "{lines:#?}"
        );
        assert!(lines.contains(&"- agy b (high)  not allowed".to_owned()));
        assert!(lines.contains(&"● agy c (high)  picked".to_owned()));
        assert!(lines.contains(&"· agy d (high)  fallback".to_owned()));
        assert!(
            lines.contains(&"✖ agy e (high)  gemini pool exhausted until later".to_owned()),
            "{lines:#?}"
        );
    }

    #[test]
    fn detail_reason_wraps_below_when_the_row_is_narrow() {
        let r = route(vec![cand(
            "a",
            skipped("marked exhausted (until 2026-12-01T16:00:00Z)"),
        )]);
        let lines = text(&detail_lines(&r, 30));
        assert!(lines.contains(&"✖ agy a (high)".to_owned()), "{lines:#?}");
        assert!(
            lines.contains(&"  exhausted until".to_owned()),
            "{lines:#?}"
        );
    }

    #[test]
    fn exhausted_candidates_use_the_exhausted_style() {
        let c = cand("a", skipped("marked exhausted (until x)"));
        let line = &candidate_lines(&c, 80)[0];
        assert_eq!(line.spans[0].style, theme::style(Tone::Exhausted));
        assert!(line.spans[0].content.starts_with(Tone::Exhausted.symbol()));
    }

    #[test]
    fn unknown_reset_loses_the_mark_advice() {
        let reason = "marked exhausted (reset time unknown, marked t; clear with `fleet-route mark <harness> ok` once it works)";
        match explain(reason) {
            Skip::Exhausted(t) => assert_eq!(t, "exhausted, reset time unknown"),
            _ => panic!("expected exhausted"),
        }
    }

    #[test]
    fn state_stops_at_the_ends_and_backs_out() {
        let mut s = RouteState::default();
        s.select();
        assert!(!s.open, "nothing to open before the first render");
        s.roles.set(3);
        s.move_down();
        s.move_down();
        s.move_down();
        assert_eq!(s.selected, 2);
        s.move_up();
        assert_eq!(s.selected, 1);
        s.select();
        assert!(s.open);
        s.max_scroll.set(1);
        s.move_down();
        s.move_down();
        assert_eq!(s.scroll, 1);
        assert!(s.go_back());
        assert!(!s.go_back());
    }
}

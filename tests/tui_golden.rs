//! Golden frames for every view at 80x24, 60x24 and the declared minimum, with fixed fixtures
//! and clock; plus the resize-reflow and gauge-row checks.

mod common;

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::PathBuf;

use common::{assert_golden, render, SIZES};
use crossterm::event::KeyCode;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use toktop::fleet::FleetPaths;
use toktop::sources::{CollectedSource, Harness, Roots, Status};
use toktop::tui::theme::Tone;
use toktop::tui::widgets::{gauge_line, GaugeRow};
use toktop::tui::{self, App, View};
use toktop::usage::{parse_timestamp_ms, UsageEvent, Window};

fn now() -> i64 {
    parse_timestamp_ms("2026-01-20T00:00:00Z").unwrap()
}

fn roots() -> Roots {
    Roots {
        home: PathBuf::from("/synthetic-home"),
    }
}

fn fleet_paths(roots: &Roots) -> FleetPaths {
    FleetPaths::resolve(
        roots,
        Some(OsString::from("tests/fixtures/fleet/fleet-models.json")),
        Some(OsString::from("tests/fixtures/golden/state")),
    )
}

fn event(
    harness: Harness,
    model: &str,
    project: &str,
    session: &str,
    hour: u32,
    n: u64,
) -> UsageEvent {
    UsageEvent {
        harness,
        model: model.to_owned(),
        project: project.to_owned(),
        session: session.to_owned(),
        timestamp: format!("2026-01-19T{hour:02}:00:00Z"),
        input: n,
        output: n * 2,
        cache_read: n * 3,
        cache_write: n * 4,
    }
}

fn source(harness: Harness, status: Status, events: Vec<UsageEvent>) -> CollectedSource {
    CollectedSource {
        harness,
        status,
        paths: if status == Status::NotFound {
            Vec::new()
        } else {
            vec![PathBuf::from(format!("/synthetic/{}", harness.name()))]
        },
        events,
        warnings: 0,
        hint: None,
    }
}

fn collected() -> Vec<CollectedSource> {
    vec![
        source(
            Harness::ClaudeCode,
            Status::Found,
            vec![
                event(
                    Harness::ClaudeCode,
                    "claude-opus-5-5",
                    "/work/big",
                    "s-1",
                    20,
                    40_000,
                ),
                event(
                    Harness::ClaudeCode,
                    "claude-sonnet-4",
                    "/work/big",
                    "s-2",
                    21,
                    10_000,
                ),
                event(
                    Harness::ClaudeCode,
                    "claude-sonnet-4",
                    "/work/solo",
                    "s-3",
                    22,
                    5_000,
                ),
            ],
        ),
        source(Harness::Agy, Status::NotFound, vec![]),
        source(
            Harness::Opencode,
            Status::Found,
            vec![event(
                Harness::Opencode,
                "zai-coding-plan/glm-5.3",
                "/work/big",
                "s-4",
                19,
                8_000,
            )],
        ),
    ]
}

fn app(view: View) -> App {
    App {
        view,
        window: Window::H24,
        collected: Some(collected()),
        ..App::default()
    }
}

fn frame(app: &App, width: u16, height: u16) -> String {
    let roots = roots();
    let paths = fleet_paths(&roots);
    render(width, height, |f| tui::draw(f, app, &roots, &paths, now()))
}

fn check_all_sizes(name: &str, app: &App) {
    for (w, h) in SIZES {
        assert_golden(&format!("{name}_{w}x{h}"), &frame(app, w, h));
    }
}

#[test]
fn overview_golden_frames() {
    check_all_sizes("overview", &app(View::Overview));
}

#[test]
fn headroom_golden_frames() {
    check_all_sizes("headroom", &app(View::Headroom));
}

#[test]
fn projects_golden_frames() {
    check_all_sizes("projects", &app(View::Projects));
}

#[test]
fn sessions_golden_frames() {
    let mut a = app(View::Projects);
    a.handle_key_at(KeyCode::Enter, now());
    assert!(a.projects.drilldown.is_some());
    check_all_sizes("sessions", &a);
}

#[test]
fn session_detail_golden_frames() {
    let mut a = app(View::Projects);
    a.handle_key_at(KeyCode::Char('j'), now());
    a.handle_key_at(KeyCode::Enter, now());
    assert!(a.projects.drilldown.is_some());
    check_all_sizes("session_detail", &a);
}

#[test]
fn route_golden_frames() {
    check_all_sizes("route", &app(View::Route));
}

#[test]
fn help_overlay_golden_frames() {
    let mut a = app(View::Overview);
    a.help_open = true;
    check_all_sizes("help", &a);
}

#[test]
fn too_small_golden_frame() {
    let a = app(View::Overview);
    assert_golden("too_small_59x10", &frame(&a, 59, 10));
}

#[test]
fn every_view_header_marks_the_selected_window() {
    for view in [View::Overview, View::Headroom, View::Projects, View::Route] {
        for window in Window::ALL {
            let roots = roots();
            let paths = fleet_paths(&roots);
            let mut a = app(view);
            a.window = window;
            let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();
            terminal
                .draw(|f| tui::draw(f, &a, &roots, &paths, now()))
                .unwrap();
            let buf = terminal.backend().buffer();
            let marked: String = (0..buf.area.width)
                .filter(|x| {
                    buf[(*x, 0)]
                        .modifier
                        .contains(ratatui::style::Modifier::REVERSED)
                })
                .map(|x| buf[(x, 0)].symbol().to_owned())
                .collect();
            assert_eq!(marked.trim(), window.to_string(), "{view:?}");
        }
    }
}

#[test]
fn layout_reflows_when_the_terminal_is_resized() {
    let roots = roots();
    let paths = fleet_paths(&roots);
    let a = app(View::Overview);
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|f| tui::draw(f, &a, &roots, &paths, now()))
        .unwrap();
    terminal.backend_mut().resize(60, 24);
    terminal
        .draw(|f| tui::draw(f, &a, &roots, &paths, now()))
        .unwrap();
    assert_eq!(
        common::buffer_text(terminal.backend().buffer()),
        frame(&a, 60, 24)
    );
    terminal.backend_mut().resize(50, 8);
    terminal
        .draw(|f| tui::draw(f, &a, &roots, &paths, now()))
        .unwrap();
    assert!(common::buffer_text(terminal.backend().buffer())
        .contains("terminal too small: need 60x10, have 50x8"));
}

#[test]
fn stale_harness_is_marked_in_the_overview() {
    let mut a = app(View::Overview);
    a.stale = HashSet::from([Harness::Opencode]);
    assert!(frame(&a, 60, 24).contains("[stale]"));
}

fn gauge_frame(width: u16) -> String {
    let rows = [
        GaugeRow {
            label: "claude 5h",
            percent_left: Some(62.0),
            resets_in: Some("2h13m"),
            tone: Tone::Ok,
            as_of: Some("12:30"),
        },
        GaugeRow {
            label: "claude 7d",
            percent_left: Some(18.0),
            resets_in: Some("3d4h"),
            tone: Tone::Warn,
            as_of: Some("12:30"),
        },
        GaugeRow {
            label: "agy gemini",
            percent_left: Some(0.0),
            resets_in: Some("41m"),
            tone: Tone::Exhausted,
            as_of: Some("12:29"),
        },
        GaugeRow {
            label: "agy claude",
            percent_left: None,
            resets_in: None,
            tone: Tone::Stale,
            as_of: Some("11:02"),
        },
    ];
    render(width, rows.len() as u16, |f| {
        let lines: Vec<_> = rows
            .iter()
            .map(|r| gauge_line(r, usize::from(width), 10))
            .collect();
        f.render_widget(ratatui::widgets::Paragraph::new(lines), f.area());
    })
}

#[test]
fn gauge_row_golden_frames() {
    for width in [60, 80] {
        assert_golden(&format!("gauge_{width}"), &gauge_frame(width));
    }
}

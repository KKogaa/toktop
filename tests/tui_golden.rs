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
use toktop::ao::{AgentConfig, AoPr, AoStore, CachedAoSession, ProjectAgentConfigs};
use toktop::fleet::{FleetPaths, RoutePreview};
use toktop::quota::{QuotaSnapshot, QuotaWindow, WindowQuota};
use toktop::sources::{CollectedSource, Harness, Roots, Status};
use toktop::tui::theme::Tone;
use toktop::tui::widgets::{gauge_line, pace_display_width, GaugeRow};
use toktop::tui::{self, App, Outcome, View};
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
        cwd: None,
        subagent: None,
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

fn hr_window(window: QuotaWindow, left: Option<f64>, resets_in_min: i64) -> WindowQuota {
    WindowQuota {
        window,
        used_pct: left.map(|l| 100.0 - l),
        resets_at_ms: Some(now() + resets_in_min * 60_000),
        disabled: false,
        ..WindowQuota::unknown(window)
    }
}

fn hr_snapshot(
    harness: Harness,
    group: &str,
    windows: Vec<WindowQuota>,
    age_min: i64,
    stale: bool,
) -> QuotaSnapshot {
    QuotaSnapshot {
        harness,
        group: group.to_owned(),
        windows,
        fetched_at_ms: Some(now() - age_min * 60_000),
        source: "synthetic".to_owned(),
        stale,
        error: stale.then(|| "claude exited with 1".to_owned()),
        plan: None,
    }
}

/// Synthetic quota: claude-code has room and a low weekly; agy's gemini group is empty while
/// fleet-route still says ok; opencode has plenty left while fleet-route says exhausted.
fn hr_quota() -> Vec<QuotaSnapshot> {
    vec![
        hr_snapshot(
            Harness::ClaudeCode,
            "all",
            vec![
                hr_window(QuotaWindow::FiveHour, Some(62.0), 133),
                hr_window(QuotaWindow::Weekly, Some(18.0), 3 * 1440 + 4 * 60),
            ],
            0,
            false,
        ),
        hr_snapshot(
            Harness::Agy,
            "Gemini Models",
            vec![
                hr_window(QuotaWindow::FiveHour, Some(0.0), 41),
                hr_window(QuotaWindow::Weekly, Some(55.0), 2 * 1440),
            ],
            0,
            false,
        ),
        hr_snapshot(
            Harness::Opencode,
            "all",
            vec![hr_window(QuotaWindow::FiveHour, Some(80.0), 90)],
            0,
            false,
        ),
    ]
}

fn app(view: View) -> App {
    let collected = collected();
    let roots = roots();
    let paths = fleet_paths(&roots);
    let route_preview = RoutePreview::load(&paths, Some(&collected), now());
    App {
        view,
        window: Window::H24,
        collected: Some(collected),
        route_preview: Some(route_preview),
        ..App::default()
    }
}

fn headroom_app() -> App {
    // Frames show local clock times; pin them so the goldens do not depend on the machine.
    std::env::set_var("TZ", "UTC");
    App {
        quota: hr_quota(),
        ..app(View::Headroom)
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

fn models_collected() -> Vec<CollectedSource> {
    let mut data = collected();
    let long = "claude-sonnet-4-5-20250929-extended-thinking-preview";
    data[0].events.push(event(
        Harness::ClaudeCode,
        long,
        "/work/big",
        "s-5",
        3,
        2_000,
    ));
    data[0].events.push(event(
        Harness::ClaudeCode,
        "mystery-model",
        "/work/big",
        "s-6",
        2,
        1_000,
    ));
    data
}

fn models_app(harness: Harness) -> App {
    App {
        view: View::Models,
        models: toktop::tui::models::ModelsState { harness },
        collected: Some(models_collected()),
        ..App::default()
    }
}

#[test]
fn models_golden_frames() {
    check_all_sizes("models", &models_app(Harness::ClaudeCode));
}

#[test]
fn models_empty_window_golden_frames() {
    let mut a = models_app(Harness::ClaudeCode);
    a.window = Window::H5;
    a.collected = Some(collected());
    check_all_sizes("models_empty", &a);
}

#[test]
fn models_not_found_golden_frames() {
    check_all_sizes("models_not_found", &models_app(Harness::Agy));
}

#[test]
fn models_long_names_are_shortened_and_numbers_stay_aligned() {
    let a = models_app(Harness::ClaudeCode);
    let text = frame(&a, 60, 24);
    let rows: Vec<&str> = text.lines().filter(|l| l.contains('%')).collect();
    assert!(rows.len() >= 3, "{text}");
    assert!(text.contains('…'), "{text}");
    assert!(!text.contains("extended-thinking-preview"), "{text}");
    let widths: Vec<usize> = rows.iter().map(|l| l.chars().count()).collect();
    assert!(widths.windows(2).all(|w| w[0] == w[1]), "{text}");
}

#[test]
fn models_keeps_total_and_footnote_when_rows_do_not_fit() {
    let mut a = models_app(Harness::ClaudeCode);
    a.collected.as_mut().unwrap()[0].events.push(event(
        Harness::ClaudeCode,
        "claude-haiku-4",
        "/work/big",
        "s-7",
        2,
        500,
    ));
    let text = frame(&a, 60, 10);
    assert!(text.contains("total"), "{text}");
    assert!(text.contains("excl. unpriced"), "{text}");
    assert!(text.contains("API-equivalent estimate"), "{text}");
}

#[test]
fn models_costs_flag_unpriced_models() {
    let text = frame(&models_app(Harness::ClaudeCode), 80, 24);
    assert!(text.contains("n/a"), "{text}");
    assert!(text.contains('*'), "{text}");
}

#[test]
fn enter_on_a_home_row_opens_that_harness_and_esc_returns() {
    let mut a = home_app(quota());
    let rows = toktop::tui::home::gauge_count(&a.quota);
    assert!(rows >= 3);
    a.handle_key_at(KeyCode::Char('j'), now());
    a.handle_key_at(KeyCode::Down, now());
    a.handle_key_at(KeyCode::Char('k'), now());
    assert_eq!(a.home_selected, 1);
    for _ in 0..rows * 2 {
        a.handle_key_at(KeyCode::Char('j'), now());
    }
    assert_eq!(a.home_selected, rows - 1, "selection stops at the last row");
    let expected = toktop::tui::home::harness_at(&a.quota, rows - 1).unwrap();
    a.handle_key_at(KeyCode::Enter, now());
    assert_eq!(a.view, View::Models);
    assert_eq!(a.models.harness, expected);
    a.handle_key_at(KeyCode::Esc, now());
    assert_eq!(a.view, View::Home);
    assert_eq!(
        a.home_selected,
        rows - 1,
        "selection survives the round trip"
    );
}

#[test]
fn enter_without_quota_rows_stays_on_home() {
    let mut a = App::default();
    assert_eq!(a.handle_key_at(KeyCode::Enter, now()), Outcome::Continue);
    assert_eq!(a.view, View::Home);
}

#[test]
fn home_golden_frames_with_the_second_row_selected() {
    let mut a = home_app(quota());
    a.home_selected = 1;
    check_all_sizes("home_selected", &a);
}

const HOUR_MS: i64 = 3_600_000;

fn window_quota(window: QuotaWindow, used: Option<f64>, resets_in_ms: Option<i64>) -> WindowQuota {
    WindowQuota {
        window,
        used_pct: used,
        resets_at_ms: resets_in_ms.map(|d| now() + d),
        disabled: false,
        ..WindowQuota::unknown(window)
    }
}

fn snapshot(
    harness: Harness,
    group: &str,
    windows: Vec<WindowQuota>,
    fetched_ago_ms: Option<i64>,
) -> QuotaSnapshot {
    QuotaSnapshot {
        harness,
        group: group.to_owned(),
        windows,
        fetched_at_ms: fetched_ago_ms.map(|d| now() - d),
        source: "fixture".to_owned(),
        stale: false,
        error: None,
        plan: None,
    }
}

/// Claude warn on the weekly window, agy gemini exhausted on 5h, agy claude fresh.
fn quota() -> Vec<QuotaSnapshot> {
    vec![
        snapshot(
            Harness::ClaudeCode,
            "default",
            vec![
                window_quota(
                    QuotaWindow::FiveHour,
                    Some(38.0),
                    Some(2 * HOUR_MS + 13 * 60_000),
                ),
                window_quota(QuotaWindow::Weekly, Some(82.0), Some(76 * HOUR_MS)),
            ],
            Some(60_000),
        ),
        snapshot(
            Harness::Agy,
            "gemini",
            vec![
                window_quota(QuotaWindow::FiveHour, Some(100.0), Some(41 * 60_000)),
                window_quota(QuotaWindow::Weekly, Some(12.0), Some(100 * HOUR_MS)),
            ],
            Some(60_000),
        ),
        snapshot(
            Harness::Agy,
            "claude",
            vec![
                window_quota(QuotaWindow::FiveHour, Some(5.0), Some(4 * HOUR_MS)),
                window_quota(QuotaWindow::Weekly, Some(20.0), Some(90 * HOUR_MS)),
            ],
            Some(60_000),
        ),
    ]
}

fn home_app(quota: Vec<QuotaSnapshot>) -> App {
    App {
        quota,
        ..app(View::Home)
    }
}

#[test]
fn home_golden_frames() {
    check_all_sizes("home", &home_app(quota()));
}

#[test]
fn startup_route_states_are_labeled_pending() {
    let home = App {
        view: View::Home,
        ..App::default()
    };
    assert!(frame(&home, 80, 24).contains("route loading fleet-route..."));

    let route = App {
        view: View::Route,
        ..App::default()
    };
    assert!(frame(&route, 80, 24).contains("loading fleet-route pick..."));
}

#[test]
fn home_stale_and_failed_golden_frames() {
    let mut q = quota();
    q[0].stale = true;
    q[1].stale = true;
    q[1].error = Some("agy timed out".to_owned());
    check_all_sizes("home_stale", &home_app(q));
}

#[test]
fn home_offline_golden_frames() {
    let mut a = home_app(quota());
    a.offline = true;
    check_all_sizes("home_offline", &a);
}

#[test]
fn home_empty_state_golden_frames() {
    let a = App {
        view: View::Home,
        collected: Some(vec![
            source(Harness::ClaudeCode, Status::NotFound, vec![]),
            source(Harness::Agy, Status::NotFound, vec![]),
            source(Harness::Opencode, Status::NotFound, vec![]),
        ]),
        quota: vec![QuotaSnapshot::unknown(
            Harness::ClaudeCode,
            "default",
            "fixture",
        )],
        ..App::default()
    };
    check_all_sizes("home_empty", &a);
}

#[test]
fn home_shows_percent_left_and_reset_for_every_window_at_60_columns() {
    let text = frame(&home_app(quota()), 60, 24);
    for expected in [
        "62% left",
        "18% left",
        "0% left",
        "95% left",
        "resets 2h13m",
        "resets 41m",
    ] {
        assert!(text.contains(expected), "{expected:?} missing:\n{text}");
    }
    for line in text.lines() {
        assert!(line.chars().count() <= 60, "{line:?}");
    }
}

#[test]
fn home_states_are_told_apart_by_symbol() {
    let text = frame(&home_app(quota()), 80, 24);
    let symbol_of = |needle: &str| {
        text.lines()
            .find(|l| l.contains(needle))
            .and_then(|l| l.chars().nth(2))
            .unwrap()
    };
    assert_eq!(symbol_of("claude 5h"), '●');
    assert_eq!(symbol_of("claude week"), '▲');
    assert_eq!(symbol_of("agy gemini 5h"), '✖');
}

#[test]
fn home_strip_follows_the_selected_window() {
    let mut a = home_app(quota());
    a.window = Window::H5;
    let five = frame(&a, 80, 24);
    assert!(five.contains("5h    cost"), "{five}");
    a.window = Window::All;
    assert!(frame(&a, 80, 24).contains("all   cost"));
}

#[test]
fn headroom_golden_frames() {
    check_all_sizes("headroom", &headroom_app());
}

#[test]
fn headroom_flags_quota_and_fleet_route_mismatches() {
    let text = frame(&headroom_app(), 100, 40);
    assert!(
        text.contains("≠ mismatch: quota 0% left, route ok"),
        "{text}"
    );
    assert!(
        text.contains("≠ mismatch: marked exhausted, quota 80% left"),
        "{text}"
    );
    // gemini-4-neon-* and flash share the empty gemini group; the claude pool has no quota
    // snapshot, claude-code is ok with room left.
    assert_eq!(text.matches('≠').count(), 3, "{text}");
}

#[test]
fn headroom_matches_agy_pools_to_vendor_group_names() {
    let mut a = headroom_app();
    a.quota = vec![
        hr_snapshot(
            Harness::Agy,
            "Claude and GPT models",
            vec![hr_window(QuotaWindow::FiveHour, Some(0.0), 41)],
            0,
            false,
        ),
        hr_snapshot(
            Harness::Agy,
            "Gemini Models",
            vec![hr_window(QuotaWindow::FiveHour, Some(70.0), 41)],
            0,
            false,
        ),
    ];
    let text = frame(&a, 100, 40);
    // Only the claude pool is empty: claude-opus-5-5-* is flagged, the gemini models are not.
    assert_eq!(text.matches("≠ mismatch").count(), 1, "{text}");
    let after = text.split("claude-opus-5-5-*").nth(1).unwrap();
    assert!(
        after.lines().nth(1).unwrap().contains("≠ mismatch"),
        "{text}"
    );
}

#[test]
fn headroom_marks_stale_quota_and_does_not_flag_it() {
    let mut a = headroom_app();
    a.quota = vec![hr_snapshot(
        Harness::Agy,
        "Gemini Models",
        vec![hr_window(QuotaWindow::FiveHour, Some(0.0), 41)],
        60,
        true,
    )];
    let text = frame(&a, 100, 40);
    assert!(text.contains("◌ Gemini 5h"), "{text}");
    assert!(text.contains("stale: claude exited with 1"), "{text}");
    assert!(!text.contains("mismatch"), "{text}");
}

#[test]
fn projects_golden_frames() {
    check_all_sizes("projects", &app(View::Projects));
}

fn app_with_worktree() -> App {
    let mut a = app(View::Projects);
    let wt = event(
        Harness::ClaudeCode,
        "claude-sonnet-4",
        "/home/u/.ao/data/worktrees/big/big-12",
        "s-5",
        18,
        6_000,
    );
    a.collected.as_mut().unwrap()[0].events.push(wt);
    a
}

#[test]
fn projects_rollup_golden_frames() {
    check_all_sizes("projects_rollup", &app_with_worktree());
}

#[test]
fn projects_worktrees_golden_frames() {
    let mut a = app_with_worktree();
    a.handle_key_at(KeyCode::Char('w'), now());
    check_all_sizes("projects_worktrees", &a);
}

#[test]
fn projects_empty_golden_frames() {
    let mut a = app(View::Projects);
    a.collected = Some(vec![source(
        Harness::ClaudeCode,
        Status::Found,
        vec![UsageEvent {
            timestamp: "2026-01-01T00:00:00Z".to_owned(),
            ..event(
                Harness::ClaudeCode,
                "claude-sonnet-4",
                "/work/old",
                "s-9",
                0,
                1_000,
            )
        }],
    )]);
    a.window = Window::H5;
    check_all_sizes("projects_empty", &a);
}

#[test]
fn sessions_golden_frames() {
    let mut a = app(View::Projects);
    a.handle_key_at(KeyCode::Enter, now());
    assert!(a.projects.drilldown.is_some());
    check_all_sizes("sessions", &a);
}

fn sessions_rollup_app() -> App {
    let mut a = app_with_worktree();
    let long = event(
        Harness::ClaudeCode,
        "claude-sonnet-4",
        "/home/u/.ao/data/worktrees/big/big-12",
        "0f3c9a7e-5b1d-4c2a-9e68-1a2b3c4d5e6f",
        23,
        3_000,
    );
    a.collected.as_mut().unwrap()[0].events.push(long);
    a.projects.selected_project = Some("big".to_owned());
    a.handle_key_at(KeyCode::Enter, now());
    a
}

#[test]
fn sessions_rollup_golden_frames() {
    check_all_sizes("sessions_rollup", &sessions_rollup_app());
}

#[test]
fn sessions_rollup_lists_every_worktree_newest_first() {
    let a = sessions_rollup_app();
    let text = frame(&a, 120, 24);
    let positions: Vec<usize> = ["0f3c9a7e", " s-2 ", " s-1 ", " s-4 ", " s-5 "]
        .iter()
        .map(|id| text.find(id).unwrap_or_else(|| panic!("{id} missing")))
        .collect();
    assert!(
        positions.windows(2).all(|w| w[0] < w[1]),
        "newest first across worktrees: {positions:?}"
    );
}

#[test]
fn sessions_details_line_carries_the_full_shortened_id() {
    let mut a = sessions_rollup_app();
    for (w, h) in SIZES {
        let text = frame(&a, w, h);
        assert!(text.contains("…"), "id is shortened at {w}x{h}");
        assert!(
            text.contains("session 0f3c9a7e-5b1d-4c2a-9e68-1a2b3c4d5e6f"),
            "details line shows the full id at {w}x{h}"
        );
    }
    a.handle_key_at(KeyCode::Esc, now());
    assert!(a.projects.drilldown.is_none());
}

#[test]
fn esc_from_sessions_returns_to_the_same_project_row() {
    let mut a = app(View::Projects);
    a.handle_key_at(KeyCode::Char('j'), now());
    let selected = a.projects.selected_project.clone();
    assert_eq!(selected.as_deref(), Some("solo"));
    a.handle_key_at(KeyCode::Enter, now());
    assert!(a.projects.drilldown.is_some());
    a.handle_key_at(KeyCode::Esc, now());
    assert!(a.projects.drilldown.is_none());
    assert_eq!(a.projects.selected_project, selected);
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
fn route_chain_golden_frames() {
    let mut a = app(View::Route);
    frame(&a, 80, 24);
    a.handle_key_at(KeyCode::Enter, now());
    check_all_sizes("route_chain", &a);
}

/// Models with a not-allowed candidate and a role nothing can serve, and marks that exhaust
/// a pool and two harnesses.
fn frame_exhausted(state: &App, width: u16, height: u16) -> String {
    let roots = roots();
    let paths = FleetPaths::resolve(
        &roots,
        Some(OsString::from("tests/fixtures/golden/route_models.json")),
        Some(OsString::from("tests/fixtures/golden/route_state")),
    );
    let mut app = state.clone();
    app.route_preview = Some(RoutePreview::load(&paths, app.collected.as_deref(), now()));
    render(width, height, |f| tui::draw(f, &app, &roots, &paths, now()))
}

fn check_exhausted(name: &str, app: &App) {
    for (w, h) in SIZES {
        assert_golden(&format!("{name}_{w}x{h}"), &frame_exhausted(app, w, h));
    }
}

fn exhausted_app() -> App {
    let roots = roots();
    let paths = FleetPaths::resolve(
        &roots,
        Some(OsString::from("tests/fixtures/golden/route_models.json")),
        Some(OsString::from("tests/fixtures/golden/route_state")),
    );
    let mut app = app(View::Route);
    app.route_preview = Some(RoutePreview::load(&paths, app.collected.as_deref(), now()));
    app
}

#[test]
fn route_exhausted_golden_frames() {
    check_exhausted("route_exhausted", &exhausted_app());
}

#[test]
fn route_exhausted_chain_golden_frames() {
    let mut a = exhausted_app();
    frame(&a, 80, 24);
    a.handle_key_at(KeyCode::Enter, now());
    check_exhausted("route_exhausted_chain", &a);
}

#[test]
fn route_no_eligible_chain_golden_frames() {
    let mut a = exhausted_app();
    frame(&a, 80, 24);
    for _ in 0..4 {
        a.handle_key_at(KeyCode::Char('j'), now());
    }
    a.handle_key_at(KeyCode::Enter, now());
    check_exhausted("route_no_eligible_chain", &a);
}

#[test]
fn help_overlay_golden_frames() {
    let mut a = app(View::Home);
    a.help_open = true;
    check_all_sizes("help", &a);
}

#[test]
fn too_small_golden_frame() {
    let a = app(View::Home);
    assert_golden("too_small_59x10", &frame(&a, 59, 10));
}

#[test]
fn every_view_header_marks_the_selected_window() {
    for view in [
        View::Home,
        View::Models,
        View::Headroom,
        View::Projects,
        View::Route,
    ] {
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
    let a = home_app(quota());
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
fn stale_harness_is_marked_in_the_models_title() {
    let mut a = models_app(Harness::Opencode);
    a.stale = HashSet::from([Harness::Opencode]);
    assert!(frame(&a, 60, 24).contains("stale"));
}

fn gauge_frame(width: u16) -> String {
    let rows = [
        GaugeRow {
            label: "claude 5h",
            percent_left: Some(62.0),
            pace: Some(0.68),
            resets_in: Some("2h13m"),
            tone: Tone::Ok,
            as_of: Some("12:30"),
        },
        GaugeRow {
            label: "claude 7d",
            percent_left: Some(18.0),
            pace: Some(1.50),
            resets_in: Some("3d4h"),
            tone: Tone::Warn,
            as_of: Some("12:30"),
        },
        GaugeRow {
            label: "agy gemini",
            percent_left: Some(0.0),
            pace: Some(1.16),
            resets_in: Some("41m"),
            tone: Tone::Exhausted,
            as_of: Some("12:29"),
        },
        GaugeRow {
            label: "agy claude",
            percent_left: None,
            pace: None,
            resets_in: None,
            tone: Tone::Stale,
            as_of: Some("11:02"),
        },
    ];
    let pace_width = rows
        .iter()
        .map(|row| pace_display_width(row.pace))
        .max()
        .unwrap_or(0);
    render(width, rows.len() as u16, |f| {
        let lines: Vec<_> = rows
            .iter()
            .map(|r| gauge_line(r, usize::from(width), 10, pace_width))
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

fn ao_app() -> App {
    let mut project_configs = std::collections::BTreeMap::new();
    project_configs.insert(
        "comecuenta".to_owned(),
        ProjectAgentConfigs {
            default_config: None,
            worker_agent: Some("claude-code".to_owned()),
            worker_config: Some(AgentConfig {
                model: Some("claude-opus-5-5".to_owned()),
                effort: Some("high".to_owned()),
            }),
            orchestrator_agent: None,
            orchestrator_config: None,
        },
    );
    let store = AoStore::new_snapshot(
        now() - 60_000,
        false,
        vec![
            CachedAoSession {
                id: "comecuenta-3".to_owned(),
                project: Some("comecuenta".to_owned()),
                role: Some("worker".to_owned()),
                kind: None,
                harness: Some("claude-code".to_owned()),
                display_name: Some("comecuenta: receipts".to_owned()),
                status: Some("working".to_owned()),
                branch: Some("feat/14-receipts".to_owned()),
                prs: vec![AoPr {
                    number: 22,
                    ci: Some("passing".to_owned()),
                    review: Some("approved".to_owned()),
                }],
                is_terminated: false,
                last_activity_at: Some("2026-01-19T23:55:00Z".to_owned()),
                created_at: None,
                mode: Some("chat".to_owned()),
                agent: Some("developer".to_owned()),
            },
            CachedAoSession {
                id: "toktop-10".to_owned(),
                project: Some("toktop".to_owned()),
                role: Some("orchestrator".to_owned()),
                kind: None,
                harness: Some("claude-code".to_owned()),
                display_name: Some("toktop orchestrator".to_owned()),
                status: Some("idle".to_owned()),
                branch: Some("main".to_owned()),
                prs: vec![],
                is_terminated: false,
                last_activity_at: Some("2026-01-19T23:50:00Z".to_owned()),
                created_at: None,
                mode: None,
                agent: Some("orchestrator".to_owned()),
            },
        ],
        project_configs,
    );
    let mut a = App {
        view: View::Ao,
        window: Window::H24,
        collected: Some(vec![source(
            Harness::ClaudeCode,
            Status::Found,
            vec![event(
                Harness::ClaudeCode,
                "claude-opus-5-5",
                "/synthetic-home/.ao/data/worktrees/comecuenta/comecuenta-3",
                "s-ao-1",
                21,
                25_000,
            )],
        )]),
        ao_store: store,
        ..App::default()
    };
    a.ao.selected = 0;
    a
}

#[test]
fn ao_list_golden_frames() {
    let a = ao_app();
    for (w, h) in SIZES {
        assert_golden(&format!("ao_{w}x{h}"), &frame(&a, w, h));
    }
}

#[test]
fn ao_detail_golden_frames() {
    let mut a = ao_app();
    a.ao.open = true;
    for (w, h) in SIZES {
        assert_golden(&format!("ao_detail_{w}x{h}"), &frame(&a, w, h));
    }
}

#[test]
fn ao_view_navigation_and_drilldown() {
    let mut a = ao_app();
    a.view = View::Home;
    assert_eq!(
        a.handle_key_at(KeyCode::Char('a'), now()),
        Outcome::Continue
    );
    assert_eq!(a.view, View::Ao);
    // Draw once so AoState records the session count.
    let _ = frame(&a, 80, 24);
    assert_eq!(
        a.handle_key_at(KeyCode::Char('j'), now()),
        Outcome::Continue
    );
    assert_eq!(a.ao.selected, 1);
    assert_eq!(
        a.handle_key_at(KeyCode::Char('k'), now()),
        Outcome::Continue
    );
    assert_eq!(a.ao.selected, 0);
    assert_eq!(a.handle_key_at(KeyCode::Enter, now()), Outcome::Continue);
    assert!(a.ao.open);
    assert_eq!(a.handle_key_at(KeyCode::Esc, now()), Outcome::Continue);
    assert!(!a.ao.open);
    assert_eq!(a.view, View::Ao);
    assert_eq!(
        a.handle_key_at(KeyCode::Char('a'), now()),
        Outcome::Continue
    );
    assert_eq!(a.view, View::Home);
}

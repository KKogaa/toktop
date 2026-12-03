use std::path::PathBuf;

use crossterm::event::KeyCode;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use toktop::fleet::FleetPaths;
use toktop::pricing::Prices;
use toktop::sources::{CollectedSource, Harness, Roots, Status};
use toktop::tui::projects::{render_state_with_pricing, ProjectDrilldown, ProjectsState};
use toktop::tui::refresh::HarnessRefresh;
use toktop::tui::sessions::{format_models, format_start_time};
use toktop::tui::{self, action_for, Action, App, Outcome, View};
use toktop::usage::{
    parse_timestamp_ms, usage_by_session_with_prices, UsageEvent, UsageTotals, Window,
};

fn now() -> i64 {
    parse_timestamp_ms("2026-01-20T00:00:00Z").unwrap()
}

fn ts(hours_ago: i64) -> String {
    let hours_into_month = 20 * 24 - hours_ago;
    let (day, hour) = (hours_into_month / 24, hours_into_month % 24);
    format!("2026-01-{day:02}T{hour:02}:00:00Z")
}

fn event(
    harness: Harness,
    project: &str,
    session: &str,
    model: &str,
    hours_ago: i64,
    input: u64,
) -> UsageEvent {
    UsageEvent {
        harness,
        model: model.to_owned(),
        project: project.to_owned(),
        session: session.to_owned(),
        timestamp: ts(hours_ago),
        input,
        output: 0,
        cache_read: 0,
        cache_write: 0,
    }
}

fn source(harness: Harness, events: Vec<UsageEvent>) -> CollectedSource {
    CollectedSource {
        harness,
        status: Status::Found,
        paths: vec![PathBuf::from(format!("/synthetic/{}", harness.name()))],
        events,
        warnings: 0,
        hint: None,
    }
}

fn screen(width: u16, height: u16, app: &App, roots: &Roots) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let fleet_paths = FleetPaths::from_env(roots);
    terminal
        .draw(|frame| tui::draw(frame, app, roots, &fleet_paths, now()))
        .unwrap();
    let buffer = terminal.backend().buffer();
    buffer
        .content()
        .chunks(usize::from(width))
        .map(|line| line.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn sample_collected() -> Vec<CollectedSource> {
    vec![
        source(
            Harness::ClaudeCode,
            vec![
                // /work/big has 2 sessions (s-big-1 with 2 models, s-big-2 with 1 model)
                event(
                    Harness::ClaudeCode,
                    "/work/big",
                    "s-big-1",
                    "claude-opus-5-5",
                    4,
                    800_000,
                ),
                event(
                    Harness::ClaudeCode,
                    "/work/big",
                    "s-big-1",
                    "claude-sonnet-4",
                    2,
                    200_000,
                ),
                event(
                    Harness::ClaudeCode,
                    "/work/big",
                    "s-big-2",
                    "claude-sonnet-4",
                    3,
                    300_000,
                ),
                // /work/solo has 1 session
                event(
                    Harness::ClaudeCode,
                    "/work/solo",
                    "s-solo-1",
                    "claude-opus-5-5",
                    1,
                    100_000,
                ),
            ],
        ),
        source(
            Harness::Agy,
            vec![
                // /work/big also has an unpriced agy session
                event(
                    Harness::Agy,
                    "/work/big",
                    "s-agy-1",
                    "gemini-4-neon-high",
                    5,
                    400_000,
                ),
            ],
        ),
        source(Harness::Opencode, Vec::new()),
    ]
}

#[test]
fn session_usage_records_start_time_and_models_ordered_by_tokens() {
    let events = vec![
        event(
            Harness::ClaudeCode,
            "/work/app",
            "s-1",
            "claude-sonnet-4",
            1,
            200,
        ),
        event(
            Harness::ClaudeCode,
            "/work/app",
            "s-1",
            "claude-opus-5-5",
            6,
            500,
        ),
        event(
            Harness::ClaudeCode,
            "/work/app",
            "s-1",
            "claude-sonnet-4",
            3,
            100,
        ),
    ];

    let sessions = usage_by_session_with_prices(&events, Some("/work/app"), &Prices::builtin());
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].start_time, ts(6));
    assert_eq!(sessions[0].last_activity, ts(1));
    assert_eq!(
        sessions[0].models,
        vec!["claude-opus-5-5".to_owned(), "claude-sonnet-4".to_owned()]
    );
    assert_eq!(
        format_start_time(&sessions[0].start_time),
        "2026-01-19 18:00"
    );
    assert_eq!(format_models(&sessions[0].models), "claude-opus-5-5 (+1)");
}

#[test]
fn enter_on_selected_project_lists_sessions_with_start_harness_model_tokens_cost() {
    let roots = Roots {
        home: PathBuf::from("/synthetic-home"),
    };
    let mut app = App {
        view: View::Projects,
        window: Window::H24,
        collected: Some(sample_collected()),
        ..App::default()
    };

    assert_eq!(action_for(KeyCode::Enter), Some(Action::Select));
    assert_eq!(action_for(KeyCode::Down), Some(Action::MoveDown));
    assert_eq!(action_for(KeyCode::Char('j')), Some(Action::MoveDown));
    assert_eq!(action_for(KeyCode::Up), Some(Action::MoveUp));
    assert_eq!(action_for(KeyCode::Char('k')), Some(Action::MoveUp));

    // Default selection is /work/big (1.7M tokens > /work/solo 100k tokens).
    assert_eq!(app.handle_key_at(KeyCode::Enter, now()), Outcome::Continue);
    assert_eq!(
        app.projects.drilldown.as_ref().map(|d| d.project.as_str()),
        Some("/work/big")
    );

    let out = screen(100, 14, &app, &roots);
    for expected in [
        "toktop sessions: /work/big",
        "start",
        "harness",
        "model",
        "tokens",
        "est. cost",
        "2026-01-19 20:00",
        "claude-code",
        "claude-opus-5-5 (+1)",
        "1.0M",
        "$3.80",
        "2026-01-19 19:00",
        "agy",
        "gemini-4-neon-high",
        "400.0k",
        "n/a",
        "2026-01-19 21:00",
        "claude-sonnet-4",
        "300.0k",
        "$0.90",
        "n/a = unpriced",
    ] {
        assert!(out.contains(expected), "{expected:?} missing:\n{out}");
    }

    // Sessions sorted by total tokens descending: 1.0M -> 400.0k -> 300.0k.
    let pos_1m = out.find("1.0M").unwrap();
    let pos_400k = out.find("400.0k").unwrap();
    let pos_300k = out.find("300.0k").unwrap();
    assert!(
        pos_1m < pos_400k && pos_400k < pos_300k,
        "bad order:\n{out}"
    );

    // Fits inside minimum terminal dimensions without clipping.
    let min_out = screen(tui::MIN_WIDTH, tui::MIN_HEIGHT, &app, &roots);
    assert!(!min_out.contains("terminal too small"), "{min_out}");
    assert!(min_out.contains("est. cost"), "{min_out}");
    assert!(min_out.contains("claude-code"), "{min_out}");
}

#[test]
fn esc_from_sessions_returns_to_projects_with_selection_kept() {
    let roots = Roots {
        home: PathBuf::from("/synthetic-home"),
    };
    let mut collected = sample_collected();
    // Add a second session to /work/solo so it opens as a sessions list.
    collected[0].events.push(event(
        Harness::ClaudeCode,
        "/work/solo",
        "s-solo-2",
        "claude-sonnet-4",
        2,
        50_000,
    ));

    let mut app = App {
        view: View::Projects,
        window: Window::H24,
        collected: Some(collected),
        ..App::default()
    };

    // Move selection to the 2nd project (/work/solo) and drill in.
    assert_eq!(app.handle_key_at(KeyCode::Down, now()), Outcome::Continue);
    assert_eq!(app.projects.selected_project.as_deref(), Some("/work/solo"));
    assert_eq!(app.handle_key_at(KeyCode::Enter, now()), Outcome::Continue);
    assert_eq!(
        app.projects.drilldown.as_ref().map(|d| d.project.as_str()),
        Some("/work/solo")
    );

    // Move down inside sessions list and open session detail, then Esc back twice.
    assert_eq!(
        app.handle_key_at(KeyCode::Char('j'), now()),
        Outcome::Continue
    );
    assert_eq!(app.handle_key_at(KeyCode::Enter, now()), Outcome::Continue);
    let detail = screen(90, 14, &app, &roots);
    assert!(detail.contains("toktop session: /work/solo"), "{detail}");
    assert!(detail.contains("s-solo-2"), "{detail}");

    // First Esc returns to sessions list with s-solo-2 still selected.
    assert_eq!(app.handle_key_at(KeyCode::Esc, now()), Outcome::Continue);
    assert!(app.projects.drilldown.is_some());
    assert_eq!(
        app.projects
            .drilldown
            .as_ref()
            .and_then(|d| d.selected_session.as_ref())
            .map(|(id, _)| id.as_str()),
        Some("s-solo-2")
    );

    // Second Esc returns to projects view with /work/solo selection kept.
    assert_eq!(app.handle_key_at(KeyCode::Esc, now()), Outcome::Continue);
    assert_eq!(app.view, View::Projects);
    assert!(app.projects.drilldown.is_none());
    assert_eq!(app.projects.selected_project.as_deref(), Some("/work/solo"));

    let projects_screen = screen(100, 14, &app, &roots);
    assert!(
        projects_screen.contains("toktop projects"),
        "{projects_screen}"
    );
    assert!(
        projects_screen.contains("> /work/solo"),
        "{projects_screen}"
    );

    // Third Esc at top-level projects quits.
    assert_eq!(app.handle_key_at(KeyCode::Esc, now()), Outcome::Quit);
}

#[test]
fn single_session_project_shows_session_directly_and_esc_returns_to_projects() {
    let roots = Roots {
        home: PathBuf::from("/synthetic-home"),
    };
    let mut app = App {
        view: View::Projects,
        window: Window::H24,
        collected: Some(sample_collected()),
        ..App::default()
    };

    // Select /work/solo (which has only 1 session: s-solo-1) and press Enter.
    app.handle_key_at(KeyCode::Down, now());
    assert_eq!(app.projects.selected_project.as_deref(), Some("/work/solo"));
    assert_eq!(app.handle_key_at(KeyCode::Enter, now()), Outcome::Continue);

    let out = screen(90, 14, &app, &roots);
    for expected in [
        "toktop session: /work/solo",
        "session",
        "s-solo-1",
        "start",
        "2026-01-19 23:00",
        "harness",
        "claude-code",
        "model",
        "claude-opus-5-5",
        "tokens",
        "100.0k",
        "est. cost",
        "$0.40",
    ] {
        assert!(out.contains(expected), "{expected:?} missing:\n{out}");
    }

    // Fits inside minimum terminal dimensions without clipping any required field.
    let min_out = screen(tui::MIN_WIDTH, tui::MIN_HEIGHT, &app, &roots);
    assert!(!min_out.contains("terminal too small"), "{min_out}");
    assert!(min_out.contains("s-solo-1"), "{min_out}");
    assert!(min_out.contains("$0.40"), "{min_out}");

    // One Esc goes straight back to projects view with /work/solo still selected.
    assert_eq!(app.handle_key_at(KeyCode::Esc, now()), Outcome::Continue);
    assert!(app.projects.drilldown.is_none());
    assert_eq!(app.projects.selected_project.as_deref(), Some("/work/solo"));
}

#[test]
fn auto_refresh_preserves_drilldown_state_and_updates_sessions() {
    let roots = Roots {
        home: PathBuf::from("/synthetic-home"),
    };
    let mut app = App {
        view: View::Projects,
        window: Window::H24,
        collected: Some(sample_collected()),
        ..App::default()
    };

    // Drill into /work/big and highlight the 2nd session.
    app.handle_key_at(KeyCode::Enter, now());
    app.handle_key_at(KeyCode::Down, now());
    let before = app.projects.clone();

    // Simulate a background refresh adding a new event to s-big-2.
    let mut updated_claude = sample_collected().remove(0);
    updated_claude.events.push(UsageEvent {
        harness: Harness::ClaudeCode,
        model: "claude-sonnet-4".to_owned(),
        project: "/work/big".to_owned(),
        session: "s-big-2".to_owned(),
        timestamp: ts(1),
        input: 900_000,
        output: 0,
        cache_read: 0,
        cache_write: 0,
    });
    app.apply_refresh(vec![HarnessRefresh {
        harness: Harness::ClaudeCode,
        result: Ok(updated_claude),
    }]);

    assert_eq!(app.view, View::Projects);
    assert_eq!(app.projects, before);

    // s-big-2 now has 1.2M tokens and renders in the updated sessions list.
    let out = screen(100, 14, &app, &roots);
    assert!(out.contains("toktop sessions: /work/big"), "{out}");
    assert!(out.contains("1.2M"), "{out}");
}

#[test]
fn window_switch_and_help_overlay_preserve_drilldown_state() {
    let roots = Roots {
        home: PathBuf::from("/synthetic-home"),
    };
    let collected = vec![source(
        Harness::ClaudeCode,
        vec![event(
            Harness::ClaudeCode,
            "/work/old",
            "s-old-1",
            "claude-sonnet-4",
            48,
            100_000,
        )],
    )];
    let mut app = App {
        view: View::Projects,
        window: Window::D7,
        collected: Some(collected),
        ..App::default()
    };

    app.handle_key_at(KeyCode::Enter, now());
    assert!(app.projects.drilldown.is_some());

    // Open help overlay; Esc closes help only and keeps drilldown.
    assert_eq!(
        app.handle_key_at(KeyCode::Char('?'), now()),
        Outcome::Continue
    );
    assert!(app.help_open);
    let help_screen = screen(100, 20, &app, &roots);
    assert!(help_screen.contains("j/k"), "{help_screen}");
    assert!(help_screen.contains("Enter"), "{help_screen}");

    assert_eq!(app.handle_key_at(KeyCode::Esc, now()), Outcome::Continue);
    assert!(!app.help_open);
    assert!(app.projects.drilldown.is_some());

    // Switching to 5h keeps drilldown open and shows empty-window message.
    assert_eq!(
        app.handle_key_at(KeyCode::Char('1'), now()),
        Outcome::Refresh
    );
    assert_eq!(app.window, Window::H5);
    assert!(app.projects.drilldown.is_some());
    let empty = screen(90, 14, &app, &roots);
    assert!(
        empty.contains("No sessions for /work/old in 5h."),
        "{empty}"
    );
}

#[test]
fn sessions_view_uses_pricing_toml_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let pricing_path = dir.path().join("pricing.toml");
    std::fs::write(
        &pricing_path,
        "[[price]]\nmodel = \"gemini-4-neon-*\"\ninput = 2.0\noutput = 10.0\ncache_read = 0.2\ncache_write = 0.0\n",
    )
    .unwrap();

    let collected = vec![source(
        Harness::Agy,
        vec![UsageEvent {
            harness: Harness::Agy,
            model: "gemini-4-neon-high".to_owned(),
            project: "/work/agy-only".to_owned(),
            session: "s-agy-1".to_owned(),
            timestamp: ts(1),
            input: 1_000_000,
            output: UsageTotals::default().output,
            cache_read: 0,
            cache_write: 0,
        }],
    )];

    let state = ProjectsState {
        selected_project: Some("/work/agy-only".to_owned()),
        grouping: toktop::usage::ProjectGrouping::Worktrees,
        drilldown: Some(ProjectDrilldown {
            project: "/work/agy-only".to_owned(),
            grouping: toktop::usage::ProjectGrouping::Worktrees,
            selected_session: None,
            detail_session: None,
        }),
    };

    let mut terminal = Terminal::new(TestBackend::new(90, 14)).unwrap();
    terminal
        .draw(|frame| {
            render_state_with_pricing(
                frame,
                frame.area(),
                Window::H24,
                Some(&collected),
                &state,
                &pricing_path,
                now(),
            )
        })
        .unwrap();
    let out: String = terminal
        .backend()
        .buffer()
        .content()
        .chunks(90)
        .map(|line| line.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");

    assert!(out.contains("$2.00"), "override price missing:\n{out}");
    assert!(!out.contains("n/a"), "unexpected n/a:\n{out}");
}

#[test]
fn window_switch_from_session_detail_clears_stale_detail_and_keeps_navigation_working() {
    let roots = Roots {
        home: PathBuf::from("/synthetic-home"),
    };
    let collected = vec![source(
        Harness::ClaudeCode,
        vec![
            event(
                Harness::ClaudeCode,
                "/work/big",
                "s-recent-1",
                "claude-opus-5-5",
                1,
                500_000,
            ),
            event(
                Harness::ClaudeCode,
                "/work/big",
                "s-recent-2",
                "claude-sonnet-4",
                2,
                300_000,
            ),
            event(
                Harness::ClaudeCode,
                "/work/big",
                "s-old",
                "claude-sonnet-4",
                10,
                100_000,
            ),
        ],
    )];
    let mut app = App {
        view: View::Projects,
        window: Window::H24,
        collected: Some(collected),
        ..App::default()
    };

    // Open /work/big, select s-old (3rd row), and open its detail view.
    app.handle_key_at(KeyCode::Enter, now());
    app.handle_key_at(KeyCode::Down, now());
    app.handle_key_at(KeyCode::Down, now());
    app.handle_key_at(KeyCode::Enter, now());
    assert!(app
        .projects
        .drilldown
        .as_ref()
        .and_then(|d| d.detail_session.as_ref())
        .is_some());

    // Switch to 5h (s-old falls out of window): detail_session must clear so navigation works.
    assert_eq!(
        app.handle_key_at(KeyCode::Char('1'), now()),
        Outcome::Refresh
    );
    assert_eq!(app.window, Window::H5);
    assert!(app
        .projects
        .drilldown
        .as_ref()
        .and_then(|d| d.detail_session.as_ref())
        .is_none());

    // j/Down moves selection in the 5h sessions list without being frozen.
    app.handle_key_at(KeyCode::Down, now());
    assert_eq!(
        app.projects
            .drilldown
            .as_ref()
            .and_then(|d| d.selected_session.as_ref())
            .map(|(id, _)| id.as_str()),
        Some("s-recent-2")
    );

    // One Esc returns cleanly to projects view.
    assert_eq!(app.handle_key_at(KeyCode::Esc, now()), Outcome::Continue);
    assert!(app.projects.drilldown.is_none());
    let out = screen(100, 14, &app, &roots);
    assert!(out.contains("toktop projects"), "{out}");
}

#[test]
fn format_start_time_handles_malformed_non_ascii_timestamps_without_panicking() {
    assert_eq!(format_start_time("2026-01-19T12:0é"), "2026-01-19T12:0é");
    assert_eq!(format_start_time(""), "-");
    assert_eq!(format_start_time("not-a-timestamp"), "not-a-timestamp");
}

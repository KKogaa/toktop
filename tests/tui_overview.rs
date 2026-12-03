use std::collections::HashSet;
use std::path::PathBuf;

use crossterm::event::KeyCode;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use toktop::fleet::FleetPaths;
use toktop::sources::{self, CollectedSource, Harness, Roots, Status};
use toktop::tui::overview::{self, empty_state, format_tokens, has_no_data, OverviewRow};
use toktop::tui::{self, action_for, Action, App, Outcome, View, KEYMAP};
use toktop::usage::{parse_timestamp_ms, UsageEvent, UsageTotals, Window};

const HOUR: i64 = 3_600_000;

fn now() -> i64 {
    parse_timestamp_ms("2026-01-20T00:00:00Z").unwrap()
}

/// `hours_ago` whole hours before `now()`, as RFC3339 (stays inside January 2026).
fn ts(hours_ago: i64) -> String {
    let hours_into_month = 20 * 24 - hours_ago;
    let (day, hour) = (hours_into_month / 24, hours_into_month % 24);
    format!("2026-01-{day:02}T{hour:02}:00:00Z")
}

fn event(harness: Harness, model: &str, hours_ago: i64, input: u64) -> UsageEvent {
    UsageEvent {
        harness,
        model: model.to_owned(),
        project: "/workspace/demo".to_owned(),
        session: "sess-1".to_owned(),
        timestamp: ts(hours_ago),
        input,
        output: input * 2,
        cache_read: input * 3,
        cache_write: input * 4,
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

/// Claude Code: opus 1h ago and 2h ago, sonnet 3 days ago. agy: not found.
/// OpenCode: one event 10 days ago.
fn sample() -> Vec<CollectedSource> {
    vec![
        source(
            Harness::ClaudeCode,
            Status::Found,
            vec![
                event(Harness::ClaudeCode, "claude-opus-4", 1, 100),
                event(Harness::ClaudeCode, "claude-opus-4", 2, 50),
                event(Harness::ClaudeCode, "claude-sonnet-4", 72, 10),
            ],
        ),
        source(Harness::Agy, Status::NotFound, Vec::new()),
        source(
            Harness::Opencode,
            Status::Found,
            vec![event(Harness::Opencode, "gpt-5", 240, 7)],
        ),
    ]
}

fn totals(input: u64) -> UsageTotals {
    UsageTotals {
        input,
        output: input * 2,
        cache_read: input * 3,
        cache_write: input * 4,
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

#[test]
fn timestamps_helper_counts_back_whole_hours() {
    assert_eq!(ts(1), "2026-01-19T23:00:00Z");
    assert_eq!(ts(24), "2026-01-19T00:00:00Z");
    assert_eq!(parse_timestamp_ms(&ts(240)), Some(now() - 240 * HOUR));
}

#[test]
fn rows_group_models_and_totals_by_harness_for_the_window() {
    let rows = overview::rows(&sample(), Window::H24, now());
    assert_eq!(
        rows,
        vec![
            OverviewRow::Model {
                harness: Harness::ClaudeCode,
                model: "claude-opus-4".to_owned(),
                totals: totals(150),
            },
            OverviewRow::Total {
                harness: Harness::ClaudeCode,
                totals: totals(150),
            },
            OverviewRow::Status {
                harness: Harness::Agy,
                note: "not found".to_owned(),
            },
            OverviewRow::Status {
                harness: Harness::Opencode,
                note: "no usage in 24h".to_owned(),
            },
        ]
    );
}

#[test]
fn wider_windows_include_older_models() {
    let rows = overview::rows(&sample(), Window::All, now());
    let models: Vec<&str> = rows
        .iter()
        .filter_map(|row| match row {
            OverviewRow::Model { model, .. } => Some(model.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(models, ["claude-opus-4", "claude-sonnet-4", "gpt-5"]);
    assert!(rows.contains(&OverviewRow::Total {
        harness: Harness::ClaudeCode,
        totals: totals(160),
    }));
}

#[test]
fn unsupported_schema_row_carries_its_hint() {
    let mut opencode = source(Harness::Opencode, Status::UnsupportedSchema, Vec::new());
    opencode.hint = Some("upgrade toktop".to_owned());
    let rows = overview::rows(&[opencode], Window::All, now());
    assert_eq!(
        rows,
        vec![OverviewRow::Status {
            harness: Harness::Opencode,
            note: "unsupported schema: upgrade toktop".to_owned(),
        }]
    );
}

#[test]
fn window_keys_switch_and_cycle_the_window() {
    let mut app = App::default();
    assert_eq!(app.window, Window::H24);
    assert_eq!(app.view, View::Home);

    let expected = [
        Window::H5,
        Window::H24,
        Window::D7,
        Window::D30,
        Window::All,
    ];
    for (key, window) in ['1', '2', '3', '4', '5'].into_iter().zip(expected) {
        let action = action_for(KeyCode::Char(key)).unwrap();
        assert_eq!(app.apply(action), Outcome::Refresh);
        assert_eq!(app.window, window);
    }

    app.apply(action_for(KeyCode::Char(']')).unwrap());
    assert_eq!(app.window, Window::H5, "next wraps from all to 5h");
    app.apply(action_for(KeyCode::Left).unwrap());
    assert_eq!(app.window, Window::All, "previous wraps from 5h to all");
    app.apply(action_for(KeyCode::Char('[')).unwrap());
    assert_eq!(app.window, Window::D30);
    app.apply(action_for(KeyCode::Right).unwrap());
    assert_eq!(app.window, Window::All);
}

#[test]
fn window_key_in_headroom_changes_the_window_and_stays_there() {
    let mut app = App::default();
    assert_eq!(app.apply(Action::ToggleHeadroom), Outcome::Continue);
    assert_eq!(app.view, View::Headroom);
    assert_eq!(
        app.apply(Action::SelectWindow(Window::D7)),
        Outcome::Refresh
    );
    assert_eq!(app.view, View::Headroom);
    assert_eq!(app.window, Window::D7);
    app.apply(Action::NextWindow);
    assert_eq!((app.view, app.window), (View::Headroom, Window::D30));
    app.apply(Action::ToggleHeadroom);
    app.apply(Action::SelectWindow(Window::H5));
    assert_eq!((app.view, app.window), (View::Home, Window::H5));
    assert_eq!(app.apply(Action::Quit), Outcome::Quit);
    assert_eq!(action_for(KeyCode::Esc), Some(Action::Quit));
    assert_eq!(action_for(KeyCode::Char('x')), None);
}

#[test]
fn keymap_binds_each_key_once() {
    let mut seen = HashSet::new();
    for (key, _) in KEYMAP.iter().flat_map(|group| group.bindings) {
        assert!(seen.insert(format!("{key:?}")), "{key:?} bound twice");
    }
    assert_eq!(
        tui::key_hint(),
        "1-5 window  [ ] cycle  p projects  t tokens  h headroom  r route  ? help  q quit"
    );
}

#[test]
fn empty_state_lists_every_path_searched() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let collected = sources::collect(&roots);
    assert!(has_no_data(&collected));

    let text = empty_state(&collected, &roots).join("\n");
    for harness in Harness::ALL {
        assert!(text.contains(&format!("{}: not found", harness.name())));
        for path in roots.candidates(harness) {
            assert!(
                text.contains(&path.display().to_string()),
                "{} missing from:\n{text}",
                path.display()
            );
        }
    }
}

#[test]
fn empty_state_shows_found_sources_without_events() {
    let roots = Roots {
        home: PathBuf::from("/synthetic-home"),
    };
    let collected = vec![source(Harness::ClaudeCode, Status::Found, Vec::new())];
    let text = empty_state(&collected, &roots).join("\n");
    assert!(text.contains("claude-code: found, but no usage events"));
    assert!(text.contains("/synthetic/claude-code"));
}

#[test]
fn dashboard_renders_the_table_for_the_selected_window() {
    let roots = Roots {
        home: PathBuf::from("/synthetic-home"),
    };
    let app = App {
        view: View::Overview,
        collected: Some(sample()),
        ..App::default()
    };
    let day = screen(90, 16, &app, &roots);
    for expected in [
        "harness",
        "cache rd",
        "claude-code",
        "claude-opus-4",
        "total",
        "150",
        "not found",
        "no usage in 24h",
        "1-5 window",
        "h headroom",
    ] {
        assert!(day.contains(expected), "{expected:?} missing:\n{day}");
    }
    assert!(!day.contains("claude-sonnet-4"), "outside 24h:\n{day}");

    let app = App {
        window: Window::D7,
        ..app
    };
    assert!(screen(90, 16, &app, &roots).contains("claude-sonnet-4"));
}

#[test]
fn dashboard_renders_the_empty_state_and_loading_text() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let loading = screen(90, 20, &App::default(), &roots);
    assert!(loading.contains("collecting usage"), "{loading}");

    let app = App {
        collected: Some(sources::collect(&roots)),
        ..App::default()
    };
    let empty = screen(200, 20, &app, &roots);
    assert!(empty.contains("No usage data found"), "{empty}");
    assert!(empty.contains("opencode: not found"), "{empty}");
    assert!(!empty.contains("cache rd"), "no table when empty:\n{empty}");
}

#[test]
fn small_terminal_shows_only_the_resize_hint() {
    let roots = Roots {
        home: PathBuf::from("/synthetic-home"),
    };
    let app = App {
        view: View::Overview,
        collected: Some(sample()),
        ..App::default()
    };
    let small = screen(tui::MIN_WIDTH - 1, 20, &app, &roots);
    assert!(small.contains("terminal too small"), "{small}");
    assert!(
        small.contains(&format!(
            "need {}x{}, have {}x20",
            tui::MIN_WIDTH,
            tui::MIN_HEIGHT,
            tui::MIN_WIDTH - 1
        )),
        "{small}"
    );
    assert!(!small.contains("claude-code"), "table drawn:\n{small}");
    assert!(!small.contains('│'), "border drawn:\n{small}");

    let short = screen(100, tui::MIN_HEIGHT - 1, &app, &roots);
    assert!(short.contains("terminal too small"), "{short}");

    let fits = screen(tui::MIN_WIDTH, tui::MIN_HEIGHT, &app, &roots);
    assert!(!fits.contains("terminal too small"), "{fits}");
    assert!(fits.contains("claude-opus"), "{fits}");
    assert!(fits.contains("cache wr"), "last column clipped:\n{fits}");
}

#[test]
fn token_counts_fit_a_narrow_column() {
    assert_eq!(format_tokens(0), "0");
    assert_eq!(format_tokens(9_999), "9999");
    assert_eq!(format_tokens(12_345), "12.3k");
    assert_eq!(format_tokens(4_200_000), "4.2M");
    assert_eq!(format_tokens(7_500_000_000), "7.5B");
}

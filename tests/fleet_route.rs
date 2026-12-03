use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crossterm::event::KeyCode;
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};
use ratatui::Terminal;
use serde::Deserialize;
use toktop::fleet::route::preview_routes;
use toktop::fleet::{
    CandidateStatus, FleetModels, FleetPaths, Headroom, MarkCommand, MarkError, MarkRunner,
    MarkState, RoutePreview, RouteState,
};
use toktop::sources::{CollectedSource, Harness, Roots, Status};
use toktop::tui::{self, action_for, route, Action, App, Outcome, View, KEYMAP};
use toktop::usage::{parse_timestamp_ms, UsageEvent};

const MODELS_FIXTURE: &str = "tests/fixtures/fleet/fleet-models.json";
const GOLDEN_FIXTURE: &str = "tests/fixtures/fleet/golden-routes.json";
const NOW: &str = "2026-12-01T12:00:00Z";

#[derive(Deserialize)]
struct GoldenScenario {
    name: String,
    now: String,
    state: serde_json::Value,
    expected: BTreeMap<String, GoldenRole>,
}

#[derive(Deserialize)]
struct GoldenRole {
    #[serde(default = "default_true")]
    available: bool,
    harness: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    skipped: Vec<GoldenSkipped>,
}

#[derive(Deserialize)]
struct GoldenSkipped {
    harness: String,
    model: String,
    skipped: String,
}

fn default_true() -> bool {
    true
}

fn now() -> i64 {
    parse_timestamp_ms(NOW).unwrap()
}

fn setup() -> (tempfile::TempDir, FleetPaths) {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let paths = FleetPaths::resolve(&roots, None, None);
    fs::create_dir_all(paths.models.parent().unwrap()).unwrap();
    fs::copy(MODELS_FIXTURE, &paths.models).unwrap();
    (home, paths)
}

fn write_state(path: &Path, json: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, json).unwrap();
}

fn render_buffer(preview: &RoutePreview, width: u16, height: u16) -> ratatui::buffer::Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| route::render(frame, frame.area(), preview, toktop::usage::Window::H24))
        .unwrap();
    terminal.backend().buffer().clone()
}

fn buffer_lines(buf: &ratatui::buffer::Buffer) -> Vec<String> {
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect()
}

#[test]
fn golden_fixtures_match_fleet_route_for_every_role() {
    let models = FleetModels::load(Path::new(MODELS_FIXTURE)).unwrap();
    let scenarios: Vec<GoldenScenario> =
        serde_json::from_str(&fs::read_to_string(GOLDEN_FIXTURE).unwrap()).unwrap();

    for scenario in scenarios {
        let state = RouteState::parse(&scenario.state.to_string()).unwrap();
        let now_ms = parse_timestamp_ms(&scenario.now).unwrap();
        let routes = preview_routes(&models, &state, None, None, now_ms);
        let role_names: Vec<&str> = routes.iter().map(|r| r.role.as_str()).collect();
        assert_eq!(
            role_names,
            vec!["plan", "implement", "review", "scout"],
            "scenario {} role order",
            scenario.name
        );

        for (role_name, expected) in &scenario.expected {
            let actual = routes
                .iter()
                .find(|r| &r.role == role_name)
                .unwrap_or_else(|| panic!("missing role {role_name} in {}", scenario.name));

            if expected.available {
                let picked = actual
                    .picked()
                    .unwrap_or_else(|| panic!("{}/{role_name}: expected a pick", scenario.name));
                assert_eq!(
                    Some(picked.harness.as_str()),
                    expected.harness.as_deref(),
                    "{}/{role_name}: harness mismatch",
                    scenario.name
                );
                assert_eq!(
                    Some(picked.model.as_str()),
                    expected.model.as_deref(),
                    "{}/{role_name}: model mismatch",
                    scenario.name
                );
                assert_eq!(
                    picked.effort.as_deref(),
                    expected.effort.as_deref(),
                    "{}/{role_name}: effort mismatch",
                    scenario.name
                );
            } else {
                assert!(
                    actual.has_no_eligible(),
                    "{}/{role_name}: expected no eligible model",
                    scenario.name
                );
            }

            let actual_skipped: Vec<(String, String, String)> = actual
                .skipped_before_pick()
                .map(|c| {
                    let reason = match &c.status {
                        CandidateStatus::Skipped { reason } => reason.clone(),
                        other => panic!("expected skipped, got {other:?}"),
                    };
                    (c.harness.clone(), c.model.clone(), reason)
                })
                .collect();
            let expected_skipped: Vec<(String, String, String)> = expected
                .skipped
                .iter()
                .map(|s| (s.harness.clone(), s.model.clone(), s.skipped.clone()))
                .collect();
            assert_eq!(
                actual_skipped, expected_skipped,
                "{}/{role_name}: skipped list mismatch",
                scenario.name
            );
        }
    }
}

#[test]
fn toggling_model_exhausted_moves_preview_on_refresh() {
    let (_home, paths) = setup();
    write_state(&paths.state, r#"{"marks": {}}"#);

    let initial = RoutePreview::load(&paths, None, now());
    let plan = initial.role("plan").unwrap();
    assert_eq!(plan.picked().unwrap().harness, "agy");
    assert_eq!(plan.picked().unwrap().model, "gemini-4-neon-high");
    assert_eq!(plan.fallback_chain().count(), 4);

    write_state(
        &paths.state,
        r#"{"marks": {"agy:gemini": {"until": "2026-12-01T16:00:00Z", "at": "2026-12-01T11:30:00Z"}}}"#,
    );
    let refreshed = RoutePreview::load(&paths, None, now());
    let plan = refreshed.role("plan").unwrap();
    assert_eq!(plan.picked().unwrap().harness, "claude-code");
    assert_eq!(plan.picked().unwrap().model, "opus");
    assert_eq!(plan.picked().unwrap().effort.as_deref(), Some("high"));
    assert_eq!(plan.fallback_chain().count(), 3);

    write_state(&paths.state, r#"{"marks": {}}"#);
    let cleared = RoutePreview::load(&paths, None, now());
    assert_eq!(
        cleared.role("plan").unwrap().picked().unwrap().model,
        "gemini-4-neon-high"
    );
}

#[test]
fn limit_threshold_skips_harness_and_falls_back() {
    let (_home, paths) = setup();
    write_state(
        &paths.state,
        r#"{"marks": {"agy:gemini": {"until": "2026-12-01T16:00:00Z", "at": "2026-12-01T11:00:00Z"}}}"#,
    );
    let collected = vec![CollectedSource {
        harness: Harness::ClaudeCode,
        status: Status::Found,
        paths: Vec::new(),
        events: vec![UsageEvent {
            harness: Harness::ClaudeCode,
            model: "opus".to_owned(),
            project: "toktop".to_owned(),
            session: "s1".to_owned(),
            timestamp: "2026-12-01T11:59:00Z".to_owned(),
            input: 10_000,
            output: 85_000,
            cache_read: 0,
            cache_write: 0,
        }],
        warnings: 0,
        hint: None,
    }];

    let preview = RoutePreview::load(&paths, Some(&collected), now());
    let plan = preview.role("plan").unwrap();
    assert_eq!(plan.picked().unwrap().harness, "agy");
    assert_eq!(plan.picked().unwrap().model, "claude-opus-5-5-high");

    let skipped: Vec<_> = plan.skipped_before_pick().collect();
    assert_eq!(skipped.len(), 2);
    assert_eq!(skipped[1].harness, "claude-code");
    assert_eq!(
        skipped[1].status,
        CandidateStatus::Skipped {
            reason: "5h output at 85% of its limit".to_owned(),
        }
    );
}

#[test]
fn route_view_renders_picked_and_fallback_chain() {
    let (_home, paths) = setup();
    write_state(&paths.state, r#"{"marks": {}}"#);
    let preview = RoutePreview::load(&paths, None, now());
    let buf = render_buffer(&preview, 220, 14);
    let lines = buffer_lines(&buf);

    let plan_line = lines.iter().find(|l| l.contains("plan")).unwrap();
    assert!(plan_line.contains("agy gemini-4-neon-high"), "{plan_line}");
    assert!(
        plan_line.contains("claude-code opus (high) -> agy claude-opus-5-5-high"),
        "{plan_line}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("implement") && l.contains("agy gemini-4-neon-medium")),
        "{lines:#?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("review") && l.contains("agy gemini-4-neon-high")),
        "{lines:#?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("scout") && l.contains("agy gemini-4-neon-low")),
        "{lines:#?}"
    );
}

#[test]
fn route_view_renders_no_eligible_model_in_warning_style() {
    let (_home, paths) = setup();
    write_state(
        &paths.state,
        r#"{"marks": {
            "agy": {"until": "2026-12-01T16:00:00Z", "at": "2026-12-01T11:00:00Z"},
            "claude-code": {"until": "2026-12-01T16:00:00Z", "at": "2026-12-01T11:00:00Z"},
            "copilot": {"until": "2026-12-01T16:00:00Z", "at": "2026-12-01T11:00:00Z"},
            "opencode": {"until": "2026-12-01T16:00:00Z", "at": "2026-12-01T11:00:00Z"}
        }}"#,
    );
    let preview = RoutePreview::load(&paths, None, now());
    let buf = render_buffer(&preview, 180, 14);
    let lines = buffer_lines(&buf);

    let (row_idx, plan_line) = lines
        .iter()
        .enumerate()
        .find(|(_, l)| l.contains("plan"))
        .unwrap();
    let col = plan_line
        .find("no eligible model")
        .unwrap_or_else(|| panic!("missing warning text in: {plan_line}"));
    let cell = &buf[(col as u16, row_idx as u16)];
    assert_eq!(cell.fg, Color::Red);
    assert!(cell.modifier.contains(Modifier::BOLD));
}

#[test]
fn route_key_toggles_route_view_and_appears_in_help() {
    assert_eq!(action_for(KeyCode::Char('r')), Some(Action::ToggleRoute));
    assert!(KEYMAP.iter().any(|g| g.label == "r" && g.short == "route"));
    assert!(tui::key_hint().contains("r route"));

    let mut app = App::default();
    assert_eq!(app.view, View::Overview);
    assert_eq!(app.handle_key(KeyCode::Char('r')), Outcome::Continue);
    assert_eq!(app.view, View::Route);
    assert_eq!(app.handle_key(KeyCode::Char('h')), Outcome::Continue);
    assert_eq!(app.view, View::Headroom);
    assert_eq!(app.handle_key(KeyCode::Char('r')), Outcome::Continue);
    assert_eq!(app.view, View::Route);
    assert_eq!(app.handle_key(KeyCode::Char('r')), Outcome::Continue);
    assert_eq!(app.view, View::Overview);
}

#[test]
fn missing_or_corrupt_files_show_notices_without_panicking() {
    let (_home, paths) = setup();
    write_state(&paths.state, "{broken json");
    let preview = RoutePreview::load(&paths, None, now());
    assert_eq!(preview.notices.len(), 1);
    assert!(preview.notices[0].contains("fleet-route.json"));
    assert_eq!(
        preview.role("plan").unwrap().picked().unwrap().model,
        "gemini-4-neon-high"
    );

    fs::remove_file(&paths.models).unwrap();
    let missing = RoutePreview::load(&paths, None, now());
    assert!(missing.roles.is_empty());
    assert!(!missing.models_loaded);
    assert!(missing
        .notices
        .iter()
        .any(|n| n.contains("fleet-models.json")));
}

#[test]
fn headroom_toggle_via_mark_runner_updates_route_view() {
    struct FakeMarkRunner {
        state_path: std::path::PathBuf,
    }

    impl MarkRunner for FakeMarkRunner {
        fn run(&self, cmd: &MarkCommand) -> Result<String, MarkError> {
            let json = match cmd.state {
                MarkState::Exhausted => format!(
                    r#"{{"marks": {{"{}": {{"until": null, "at": "{NOW}"}}}}}}"#,
                    cmd.target
                ),
                MarkState::Ok => r#"{"marks": {}}"#.to_owned(),
            };
            write_state(&self.state_path, &json);
            Ok(String::new())
        }
    }

    let (home, paths) = setup();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    write_state(&paths.state, r#"{"marks": {}}"#);
    let runner = FakeMarkRunner {
        state_path: paths.state.clone(),
    };

    let mut app = App::default();
    app.handle_key_with_headroom(KeyCode::Char('h'), now(), None, &runner);
    assert_eq!(app.view, View::Headroom);

    let headroom = Headroom::load(&paths, now());
    let gemini_idx = headroom
        .models
        .iter()
        .position(|m| m.harness == "agy" && m.model == "gemini-4-neon-*")
        .unwrap();
    for _ in 0..gemini_idx {
        app.handle_key_with_headroom(KeyCode::Char('j'), now(), Some(&headroom), &runner);
    }
    app.handle_key_with_headroom(KeyCode::Char('m'), now(), Some(&headroom), &runner);
    assert!(app.headroom.pending.is_some());
    app.handle_key_with_headroom(KeyCode::Char('y'), now(), Some(&headroom), &runner);

    app.handle_key_with_headroom(KeyCode::Char('r'), now(), None, &runner);
    assert_eq!(app.view, View::Route);

    let mut terminal = Terminal::new(TestBackend::new(220, 14)).unwrap();
    terminal
        .draw(|frame| tui::draw(frame, &app, &roots, &paths, now()))
        .unwrap();
    let lines = buffer_lines(terminal.backend().buffer());
    let plan_line = lines.iter().find(|l| l.contains("plan")).unwrap();
    assert!(plan_line.contains("claude-code opus (high)"), "{plan_line}");
}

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
            cwd: None,
            subagent: None,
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

fn render_state_buffer(
    preview: &RoutePreview,
    state: &toktop::tui::route::RouteState,
    width: u16,
    height: u16,
) -> ratatui::buffer::Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            route::render_state(
                frame,
                frame.area(),
                preview,
                toktop::usage::Window::H24,
                state,
            )
        })
        .unwrap();
    terminal.backend().buffer().clone()
}

#[test]
fn route_list_shows_each_pick_and_folds_fallbacks_into_a_count() {
    let (_home, paths) = setup();
    write_state(&paths.state, r#"{"marks": {}}"#);
    let preview = RoutePreview::load(&paths, None, now());
    for width in [60, 80] {
        let lines = buffer_lines(&render_buffer(&preview, width, 14));
        for (role, pick, more) in [
            ("plan", "agy gemini-4-neon-high", "+4 more"),
            ("implement", "agy gemini-4-neon-medium", "+5 more"),
            ("review", "agy gemini-4-neon-high", "+4 more"),
            ("scout", "agy gemini-4-neon-low", "+4 more"),
        ] {
            assert!(
                lines
                    .iter()
                    .any(|l| l.contains(role) && l.contains(pick) && l.contains(more)),
                "{width}: {role}\n{lines:#?}"
            );
        }
        assert!(!lines.iter().any(|l| l.contains("->")), "no inline chain");
    }
}

#[test]
fn route_chain_lists_every_candidate_and_skip_reason_and_styles_exhausted() {
    let (_home, paths) = setup();
    write_state(
        &paths.state,
        r#"{"marks": {"agy:gemini": {"until": "2026-12-01T16:00:00Z", "at": "2026-12-01T11:30:00Z"}}}"#,
    );
    let preview = RoutePreview::load(&paths, None, now());
    let mut state = toktop::tui::route::RouteState::default();
    render_state_buffer(&preview, &state, 80, 24);
    state.select();
    let buf = render_state_buffer(&preview, &state, 80, 24);
    let lines = buffer_lines(&buf);
    let joined = lines.join("\n");
    for expected in [
        "route: plan",
        "gemini pool exhausted until 2026-12-01T16:00:00Z",
        "claude-code opus (high)  picked",
        "agy claude-opus-5-5-high",
        "copilot auto  fallback",
        "opencode zai-coding-plan/glm-5.3",
    ] {
        assert!(joined.contains(expected), "{expected}\n{joined}");
    }
    let (row, line) = lines
        .iter()
        .enumerate()
        .find(|(_, l)| l.contains("agy gemini-4-neon-high"))
        .unwrap();
    assert!(line.starts_with("✖ "), "{line}");
    let cell = &buf[(0, row as u16)];
    assert_eq!(cell.fg, Color::Red);
    assert!(cell.modifier.contains(Modifier::BOLD));
}

#[test]
fn route_keys_select_open_scroll_and_back_out() {
    let (home, paths) = setup();
    write_state(&paths.state, r#"{"marks": {}}"#);
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let draw = |app: &App, w: u16, h: u16| {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|frame| tui::draw(frame, app, &roots, &paths, now()))
            .unwrap();
        buffer_lines(terminal.backend().buffer()).join("\n")
    };
    let mut app = App {
        view: View::Route,
        ..App::default()
    };
    app.route_preview = Some(RoutePreview::load(&paths, None, now()));
    draw(&app, 60, 10);
    app.handle_key_at(KeyCode::Char('j'), now());
    app.handle_key_at(KeyCode::Char('j'), now());
    assert_eq!(app.route.selected, 2);
    for _ in 0..10 {
        app.handle_key_at(KeyCode::Down, now());
    }
    assert_eq!(app.route.selected, 3, "stops at the last role");
    app.handle_key_at(KeyCode::Enter, now());
    assert!(app.route.open);
    let screen = draw(&app, 60, 10);
    assert!(screen.contains("route: scout"), "{screen}");

    // The 10-row minimum cannot show the whole chain: scrolling reveals the rest.
    assert!(
        !screen.contains("opencode zai-coding-plan/glm-5.3-flash"),
        "{screen}"
    );
    for _ in 0..10 {
        app.handle_key_at(KeyCode::Char('j'), now());
    }
    let scrolled = draw(&app, 60, 10);
    assert!(
        scrolled.contains("opencode zai-coding-plan/glm-5.3-flash"),
        "{scrolled}"
    );
    app.handle_key_at(KeyCode::Char('k'), now());
    assert_eq!(app.route.selected, 3, "j/k scroll while the chain is open");

    assert_eq!(app.handle_key_at(KeyCode::Esc, now()), Outcome::Continue);
    assert!(!app.route.open);
    assert_eq!(app.view, View::Route);
    assert_eq!(app.handle_key_at(KeyCode::Esc, now()), Outcome::Quit);
}

#[test]
fn tui_shows_pending_route_instead_of_an_unlabelled_local_pick() {
    let (home, paths) = setup();
    write_state(&paths.state, r#"{"marks": {}}"#);
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let mut app = App {
        view: View::Route,
        ..App::default()
    };
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| tui::draw(frame, &app, &roots, &paths, now()))
        .unwrap();
    let route_text = buffer_lines(terminal.backend().buffer()).join("\n");
    assert!(
        route_text.contains("loading fleet-route pick"),
        "{route_text}"
    );
    assert!(!route_text.contains("gemini-4-neon-high"), "{route_text}");

    app.view = View::Home;
    terminal
        .draw(|frame| tui::draw(frame, &app, &roots, &paths, now()))
        .unwrap();
    let home_text = buffer_lines(terminal.backend().buffer()).join("\n");
    assert!(
        home_text.contains("route loading fleet-route"),
        "{home_text}"
    );
    assert!(!home_text.contains("gemini-4-neon-high"), "{home_text}");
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
    assert_eq!(app.view, View::Home);
    assert_eq!(app.handle_key(KeyCode::Char('r')), Outcome::Continue);
    assert_eq!(app.view, View::Route);
    assert_eq!(app.handle_key(KeyCode::Char('h')), Outcome::Continue);
    assert_eq!(app.view, View::Headroom);
    assert_eq!(app.handle_key(KeyCode::Char('r')), Outcome::Continue);
    assert_eq!(app.view, View::Route);
    assert_eq!(app.handle_key(KeyCode::Char('r')), Outcome::Continue);
    assert_eq!(app.view, View::Home);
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
    app.route_preview = Some(RoutePreview::load(&paths, None, now()));

    let mut terminal = Terminal::new(TestBackend::new(220, 14)).unwrap();
    terminal
        .draw(|frame| tui::draw(frame, &app, &roots, &paths, now()))
        .unwrap();
    let lines = buffer_lines(terminal.backend().buffer());
    let plan_line = lines.iter().find(|l| l.contains("plan")).unwrap();
    assert!(plan_line.contains("claude-code opus (high)"), "{plan_line}");
}

#[test]
fn tui_route_and_home_show_balanced_reason_warnings_and_estimate_label() {
    use toktop::fleet::{BalancedRoute, RoleRoute, RouteCandidate, RouteSource};

    let balanced_preview = RoutePreview {
        roles: vec![RoleRoute {
            role: "implement".to_owned(),
            agents: vec!["developer".to_owned()],
            candidates: vec![
                RouteCandidate {
                    harness: "agy".to_owned(),
                    model: "gemini-4-neon-medium".to_owned(),
                    effort: None,
                    status: CandidateStatus::Skipped {
                        reason: "gemini pool exhausted".to_owned(),
                    },
                },
                RouteCandidate {
                    harness: "claude-code".to_owned(),
                    model: "sonnet".to_owned(),
                    effort: Some("medium".to_owned()),
                    status: CandidateStatus::Fallback,
                },
                RouteCandidate {
                    harness: "agy".to_owned(),
                    model: "claude-opus-5-5-medium".to_owned(),
                    effort: None,
                    status: CandidateStatus::Picked,
                },
            ],
            balanced: Some(BalancedRoute {
                from_harness: Some("claude-code".to_owned()),
                from_model: Some("sonnet".to_owned()),
                reason: "claude-code sonnet pace 1.40; agy claude-opus-5-5-medium pace 0.80"
                    .to_owned(),
            }),
            warnings: vec!["toktop: weekly quota 74% used".to_owned()],
        }],
        notices: Vec::new(),
        models_loaded: true,
        source: RouteSource::FleetRoute,
    };

    let list_text = buffer_lines(&render_buffer(&balanced_preview, 90, 14)).join("\n");
    assert!(
        list_text.contains("agy claude-opus-5-5-medium"),
        "{list_text}"
    );
    assert!(
        list_text.contains("balanced: claude-code sonnet pace 1.40"),
        "{list_text}"
    );
    assert!(
        list_text.contains("toktop: weekly quota 74% used"),
        "{list_text}"
    );
    assert!(
        !list_text.contains("estimate (fleet-route unavailable)"),
        "{list_text}"
    );

    let mut state = toktop::tui::route::RouteState::default();
    render_state_buffer(&balanced_preview, &state, 90, 18);
    state.select();
    let detail_text =
        buffer_lines(&render_state_buffer(&balanced_preview, &state, 90, 18)).join("\n");
    assert!(
        detail_text.contains("balanced: claude-code sonnet pace 1.40"),
        "{detail_text}"
    );
    assert!(
        detail_text.contains("toktop: weekly quota 74% used"),
        "{detail_text}"
    );
    assert!(
        detail_text.contains("agy claude-opus-5-5-medium  picked"),
        "{detail_text}"
    );
    assert!(
        detail_text.contains("claude-code sonnet (medium)  fallback"),
        "{detail_text}"
    );
    assert!(
        detail_text.contains("gemini pool exhausted"),
        "{detail_text}"
    );

    let (home, paths) = setup();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let mut estimate = RoutePreview::load(&paths, None, now());
    estimate.source = RouteSource::Estimate {
        reason: "fleet-route not found".to_owned(),
    };

    let route_est = buffer_lines(&render_buffer(&estimate, 80, 14)).join("\n");
    assert!(route_est.contains("route · estimate"), "{route_est}");
    assert!(
        route_est.contains("estimate (fleet-route unavailable)"),
        "{route_est}"
    );

    let app = App {
        view: View::Home,
        route_preview: Some(estimate),
        ..App::default()
    };
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    terminal
        .draw(|frame| tui::draw(frame, &app, &roots, &paths, now()))
        .unwrap();
    let home_text = buffer_lines(terminal.backend().buffer()).join("\n");
    assert!(
        home_text.contains("estimate (fleet-route unavailable)"),
        "{home_text}"
    );
}

#[test]
fn route_refresher_runs_off_render_loop_caches_and_falls_back_on_timeout() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::{Duration, Instant};
    use toktop::fleet::RouteSource;
    use toktop::quota::{CommandOutput, CommandRunner, RunError};
    use toktop::tui::refresh::RouteRefresher;

    struct BlockingRunner {
        calls: AtomicUsize,
        started: Mutex<Option<mpsc::Sender<()>>>,
        release: Mutex<mpsc::Receiver<()>>,
        fail_after_first: bool,
    }

    impl CommandRunner for BlockingRunner {
        fn run(
            &self,
            _program: &str,
            args: &[&str],
            _timeout: Duration,
        ) -> Result<CommandOutput, RunError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                if let Some(tx) = self.started.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                let _ = self
                    .release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5));
            }
            if self.fail_after_first && n >= 4 {
                return Err(RunError::Timeout(Duration::from_secs(1)));
            }
            let role = args.get(1).copied().unwrap_or("plan");
            let stdout = format!(
                r#"{{"role":"{role}","harness":"agy","model":"claude-opus-5-5-medium","skipped":[]}}"#
            );
            Ok(CommandOutput {
                status: Some(0),
                stdout,
                stderr: String::new(),
            })
        }
    }

    let (home, paths) = setup();
    let aiglobal_bin = home.path().join(".aiglobal/bin/fleet-route");
    fs::create_dir_all(aiglobal_bin.parent().unwrap()).unwrap();
    fs::write(&aiglobal_bin, "#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&aiglobal_bin, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let roots = Roots {
        home: home.path().to_path_buf(),
    };

    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let runner = Arc::new(BlockingRunner {
        calls: AtomicUsize::new(0),
        started: Mutex::new(Some(started_tx)),
        release: Mutex::new(release_rx),
        fail_after_first: true,
    });

    let begun = Instant::now();
    let refresher = RouteRefresher::spawn_with_runner(
        roots,
        paths,
        false,
        Duration::from_secs(60),
        Duration::from_secs(1),
        runner.clone(),
    );
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        refresher.latest().is_none(),
        "never blocks while fetch is in flight"
    );
    assert!(begun.elapsed() < Duration::from_secs(5));

    release_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let first = loop {
        if let Some(preview) = refresher.latest() {
            break preview;
        }
        assert!(Instant::now() < deadline, "route preview never published");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(first.source, RouteSource::FleetRoute);
    assert_eq!(
        first.role("implement").unwrap().picked().unwrap().model,
        "claude-opus-5-5-medium"
    );

    refresher.trigger();
    let deadline = Instant::now() + Duration::from_secs(5);
    let fallback = loop {
        if let Some(preview) = refresher.latest() {
            if preview.source.is_estimate() {
                break preview;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timeout fallback never published"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(fallback
        .source
        .estimate_notice()
        .unwrap()
        .contains("estimate (fleet-route unavailable)"));
}

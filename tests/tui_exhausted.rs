//! Home view: the 0%-left suggestion and its confirm-then-mark flow. Fake runner only.

mod common;

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;

use common::{assert_golden, render, SIZES};
use crossterm::event::KeyCode;
use toktop::fleet::{FleetPaths, MarkCommand, MarkError, MarkRunner, RoutePreview};
use toktop::quota::{QuotaSnapshot, QuotaWindow, WindowQuota};
use toktop::sources::{Harness, Roots};
use toktop::tui::{self, App, Outcome, View};
use toktop::usage::parse_timestamp_ms;

const MODELS: &str = r#"{
  "allowed": {"agy": ["gemini-4-neon-*", "claude-opus-5-5-*"], "claude-code": ["opus"]},
  "harnesses": {
    "agy": {"pools": {"gemini": ["gemini-*"], "claude": ["claude-*"]}},
    "claude-code": {}
  }
}"#;

fn now() -> i64 {
    parse_timestamp_ms("2026-01-20T00:00:00Z").unwrap()
}

fn snap(harness: Harness, group: &str, used: f64) -> QuotaSnapshot {
    QuotaSnapshot {
        harness,
        group: group.to_owned(),
        windows: vec![WindowQuota {
            window: QuotaWindow::FiveHour,
            used_pct: Some(used),
            resets_at_ms: Some(now() + 41 * 60_000),
            disabled: false,
            ..WindowQuota::unknown(QuotaWindow::FiveHour)
        }],
        fetched_at_ms: Some(now() - 60_000),
        source: "fixture".to_owned(),
        stale: false,
        error: None,
        plan: None,
    }
}

fn quota() -> Vec<QuotaSnapshot> {
    vec![
        snap(Harness::ClaudeCode, "default", 38.0),
        snap(Harness::Agy, "gemini", 100.0),
        snap(Harness::Agy, "claude", 5.0),
    ]
}

fn setup(state: Option<&str>) -> (tempfile::TempDir, FleetPaths) {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let paths = FleetPaths::resolve(&roots, None, None);
    fs::create_dir_all(paths.models.parent().unwrap()).unwrap();
    fs::write(&paths.models, MODELS).unwrap();
    if let Some(state) = state {
        fs::create_dir_all(paths.state.parent().unwrap()).unwrap();
        fs::write(&paths.state, state).unwrap();
    }
    (home, paths)
}

fn app(paths: &FleetPaths) -> App {
    let mut app = App {
        view: View::Home,
        quota: quota(),
        collected: Some(Vec::new()),
        ..App::default()
    };
    app.route_preview = Some(RoutePreview::load(paths, app.collected.as_deref(), now()));
    app.exhausted.refresh(&app.quota, paths, now());
    app
}

struct Fake {
    calls: RefCell<Vec<String>>,
    result: Result<String, MarkError>,
}

impl Fake {
    fn new(result: Result<String, MarkError>) -> Self {
        Self {
            calls: RefCell::default(),
            result,
        }
    }
}

impl MarkRunner for Fake {
    fn run(&self, cmd: &MarkCommand) -> Result<String, MarkError> {
        self.calls.borrow_mut().push(cmd.display_command());
        self.result.clone()
    }
}

fn press(app: &mut App, runner: &Fake, code: KeyCode) -> Outcome {
    app.handle_key_with_headroom(code, now(), None, runner)
}

fn frame(app: &App, width: u16, height: u16) -> String {
    let roots = Roots {
        home: PathBuf::from("/synthetic-home"),
    };
    let paths = FleetPaths::resolve(&roots, None, None);
    render(width, height, |f| tui::draw(f, app, &roots, &paths, now()))
}

#[test]
fn suggestion_row_shows_under_the_empty_window_only() {
    let (_home, paths) = setup(None);
    let text = frame(&app(&paths), 80, 24);
    let lines: Vec<&str> = text.lines().collect();
    let i = lines
        .iter()
        .position(|l| l.contains("agy gemini 5h"))
        .unwrap();
    assert!(
        lines[i + 1].contains("quota 0% - press m to mark exhausted"),
        "{text}"
    );
    assert_eq!(text.matches("press m").count(), 1);
}

#[test]
fn nothing_is_marked_without_a_key_press() {
    let (_home, paths) = setup(None);
    let runner = Fake::new(Ok("ok".to_owned()));
    let mut a = app(&paths);
    for _ in 0..3 {
        a.exhausted.refresh(&a.quota, &paths, now());
    }
    assert!(a.exhausted.suggestion.is_some());
    assert!(runner.calls.borrow().is_empty());
}

#[test]
fn m_asks_first_then_y_runs_the_matching_pool_mark() {
    let (_home, paths) = setup(None);
    let runner = Fake::new(Ok("agy:gemini: exhausted".to_owned()));
    let mut a = app(&paths);
    press(&mut a, &runner, KeyCode::Char('m'));
    assert!(runner.calls.borrow().is_empty(), "m alone must not mark");
    let text = frame(&a, 80, 24);
    assert!(
        text.contains("Run `fleet-route mark agy:gemini exhausted`? [y/N]"),
        "{text}"
    );
    assert!(text.contains("y/Enter confirm"), "{text}");
    press(&mut a, &runner, KeyCode::Char('y'));
    assert_eq!(
        *runner.calls.borrow(),
        ["fleet-route mark agy:gemini exhausted"]
    );
    assert!(frame(&a, 80, 24).contains("ok: agy:gemini: exhausted"));
}

#[test]
fn declining_or_any_other_key_runs_nothing() {
    let (_home, paths) = setup(None);
    let runner = Fake::new(Ok("ok".to_owned()));
    let mut a = app(&paths);
    press(&mut a, &runner, KeyCode::Char('m'));
    press(&mut a, &runner, KeyCode::Char('x'));
    assert!(a.exhausted.pending.is_some());
    assert_eq!(press(&mut a, &runner, KeyCode::Esc), Outcome::Continue);
    assert!(a.exhausted.pending.is_none());
    press(&mut a, &runner, KeyCode::Char('m'));
    press(&mut a, &runner, KeyCode::Char('n'));
    assert!(runner.calls.borrow().is_empty());
}

#[test]
fn a_failing_mark_shows_the_error_and_leaves_the_state() {
    let (_home, paths) = setup(None);
    let runner = Fake::new(Err(MarkError::NotFound));
    let mut a = app(&paths);
    press(&mut a, &runner, KeyCode::Char('m'));
    press(&mut a, &runner, KeyCode::Enter);
    let text = frame(&a, 80, 24);
    assert!(
        text.contains("error: fleet-route not found on PATH"),
        "{text}"
    );
    a.exhausted.refresh(&a.quota, &paths, now());
    assert!(
        a.exhausted.suggestion.is_some(),
        "state unchanged, still suggested"
    );
}

#[test]
fn already_marked_or_missing_fleet_files_show_no_suggestion() {
    let (_home, paths) = setup(Some(r#"{"marks":{"agy:gemini":{"until":null}}}"#));
    assert!(app(&paths).exhausted.suggestion.is_none());
    let roots = Roots {
        home: PathBuf::from("/nonexistent-toktop-home"),
    };
    let missing = FleetPaths::resolve(&roots, None, None);
    assert!(app(&missing).exhausted.suggestion.is_none());
    let runner = Fake::new(Ok("ok".to_owned()));
    let mut a = app(&missing);
    press(&mut a, &runner, KeyCode::Char('m'));
    assert!(
        a.exhausted.pending.is_none(),
        "m without a suggestion is a no-op"
    );
}

#[test]
fn m_on_other_views_does_not_start_the_flow() {
    let (_home, paths) = setup(None);
    let runner = Fake::new(Ok("ok".to_owned()));
    let mut a = app(&paths);
    a.view = View::Models;
    press(&mut a, &runner, KeyCode::Char('m'));
    assert!(a.exhausted.pending.is_none());
}

#[test]
fn suggestion_golden_frames() {
    let (_home, paths) = setup(None);
    let mut a = app(&paths);
    for (w, h) in SIZES {
        assert_golden(&format!("home_suggest_{w}x{h}"), &frame(&a, w, h));
    }
    a.exhausted.begin();
    for (w, h) in SIZES {
        assert_golden(&format!("home_confirm_{w}x{h}"), &frame(&a, w, h));
    }
}

use std::cell::RefCell;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crossterm::event::KeyCode;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use toktop::fleet::{
    Availability, FleetPaths, Headroom, MarkCommand, MarkError, MarkRunner, MarkState,
    SystemMarkRunner,
};
use toktop::sources::Roots;
use toktop::tui::{headroom, App, Outcome, View};
use toktop::usage::{parse_timestamp_ms, Window};

const MODELS: &str = r#"{
  "allowed": {
    "agy": ["gemini-4-neon-*", "claude-opus-5-5-*"],
    "claude-code": ["opus"],
    "opencode": ["zai-coding-plan/glm-*"]
  },
  "harnesses": {
    "agy": {"pools": {"gemini": ["gemini-*"], "claude": ["claude-*"]}},
    "claude-code": {},
    "opencode": {}
  }
}"#;

const NOW: &str = "2026-11-30T12:00:00Z";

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
    fs::write(&paths.models, MODELS).unwrap();
    (home, paths)
}

fn write_state(path: &Path, json: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, json).unwrap();
}

fn render_headroom(headroom: &Headroom, state: &headroom::HeadroomState) -> String {
    let mut terminal = Terminal::new(TestBackend::new(160, 18)).unwrap();
    terminal
        .draw(|frame| {
            headroom::render_state(
                frame,
                frame.area(),
                headroom,
                Window::H5,
                Some(&[]),
                &[],
                state,
                now(),
            )
        })
        .unwrap();
    let buf = terminal.backend().buffer();
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

struct StubRunner {
    calls: RefCell<Vec<MarkCommand>>,
    result: Result<String, MarkError>,
}

impl StubRunner {
    fn ok(msg: &str) -> Self {
        Self {
            calls: RefCell::new(Vec::new()),
            result: Ok(msg.to_owned()),
        }
    }

    fn err(err: MarkError) -> Self {
        Self {
            calls: RefCell::new(Vec::new()),
            result: Err(err),
        }
    }

    fn calls(&self) -> Vec<MarkCommand> {
        self.calls.borrow().clone()
    }
}

impl MarkRunner for StubRunner {
    fn run(&self, cmd: &MarkCommand) -> Result<String, MarkError> {
        self.calls.borrow_mut().push(cmd.clone());
        self.result.clone()
    }
}

fn write_fake_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, body).unwrap();
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).unwrap();
    path
}

#[test]
fn toggle_command_uses_pool_for_pooled_model_and_harness_otherwise() {
    let (_home, paths) = setup();
    let h = Headroom::load(&paths, now());

    let gemini = h
        .models
        .iter()
        .find(|m| m.model == "gemini-4-neon-*")
        .unwrap();
    assert_eq!(
        h.toggle_command(gemini),
        MarkCommand {
            target: "agy:gemini".into(),
            state: MarkState::Exhausted,
        }
    );

    let claude = h
        .models
        .iter()
        .find(|m| m.model == "claude-opus-5-5-*")
        .unwrap();
    assert_eq!(
        h.toggle_command(claude),
        MarkCommand {
            target: "agy:claude".into(),
            state: MarkState::Exhausted,
        }
    );

    let opencode = h
        .models
        .iter()
        .find(|m| m.model == "zai-coding-plan/glm-*")
        .unwrap();
    assert_eq!(
        h.toggle_command(opencode),
        MarkCommand {
            target: "opencode".into(),
            state: MarkState::Exhausted,
        }
    );
}

#[test]
fn toggle_command_clears_exact_blocking_mark_key() {
    let (_home, paths) = setup();
    write_state(
        &paths.state,
        r#"{"marks": {
            "agy": {"until": null, "at": "2026-11-30T11:00:00Z"},
            "opencode": {"until": null, "at": "2026-11-30T11:00:00Z"}
        }}"#,
    );
    let h = Headroom::load(&paths, now());

    // Even though gemini-4-neon-* belongs to agy:gemini, the active mark is on harness "agy".
    let gemini = h
        .models
        .iter()
        .find(|m| m.model == "gemini-4-neon-*")
        .unwrap();
    assert_eq!(
        h.toggle_command(gemini),
        MarkCommand {
            target: "agy".into(),
            state: MarkState::Ok,
        }
    );

    let opencode = h
        .models
        .iter()
        .find(|m| m.model == "zai-coding-plan/glm-*")
        .unwrap();
    assert_eq!(
        h.toggle_command(opencode),
        MarkCommand {
            target: "opencode".into(),
            state: MarkState::Ok,
        }
    );
}

#[test]
fn select_model_confirm_and_cancel_in_headroom_view() {
    let (_home, paths) = setup();
    let h = Headroom::load(&paths, now());
    let runner = StubRunner::ok("opencode: exhausted");

    let mut app = App {
        view: View::Headroom,
        ..App::default()
    };

    // Move down across agy/gemini -> agy/claude -> claude-code/opus -> opencode/glm (4 models).
    for _ in 0..3 {
        assert_eq!(
            app.handle_key_with_headroom(KeyCode::Char('j'), now(), Some(&h), &runner),
            Outcome::Continue
        );
    }
    // Extra down clamps on the last model.
    app.handle_key_with_headroom(KeyCode::Down, now(), Some(&h), &runner);
    assert_eq!(
        app.headroom.selected,
        Some(("opencode".into(), "zai-coding-plan/glm-*".into()))
    );

    // Press `m`: opens confirmation prompt, does NOT invoke runner yet.
    app.handle_key_with_headroom(KeyCode::Char('m'), now(), Some(&h), &runner);
    assert!(runner.calls().is_empty());
    let prompt_screen = render_headroom(&h, &app.headroom);
    assert!(
        prompt_screen.contains("Confirm: run `fleet-route mark opencode exhausted`? [y/N]"),
        "{prompt_screen}"
    );

    // While confirmation is open, unrelated keys (including `q`) are ignored.
    assert_eq!(
        app.handle_key_with_headroom(KeyCode::Char('q'), now(), Some(&h), &runner),
        Outcome::Continue
    );
    assert!(app.headroom.pending.is_some());

    // Pressing `n` cancels without running fleet-route.
    app.handle_key_with_headroom(KeyCode::Char('n'), now(), Some(&h), &runner);
    assert!(app.headroom.pending.is_none());
    assert!(runner.calls().is_empty());

    // Open again and confirm with `y`.
    app.handle_key_with_headroom(KeyCode::Char('m'), now(), Some(&h), &runner);
    app.handle_key_with_headroom(KeyCode::Char('y'), now(), Some(&h), &runner);
    assert!(app.headroom.pending.is_none());
    assert_eq!(
        runner.calls(),
        vec![MarkCommand {
            target: "opencode".into(),
            state: MarkState::Exhausted,
        }]
    );
    let done_screen = render_headroom(&h, &app.headroom);
    assert!(
        done_screen.contains("ok: opencode: exhausted"),
        "{done_screen}"
    );
}

#[test]
fn fake_binary_executes_mark_and_toktop_never_writes_state_file() {
    let (home, paths) = setup();
    let log_file = home.path().join("invocations.log");
    let script = write_fake_script(
        home.path(),
        "fleet-route",
        &format!(
            "#!/bin/sh\necho \"$@\" >> \"{}\"\necho \"agy:gemini: exhausted\"\n",
            log_file.display()
        ),
    );
    let runner = SystemMarkRunner::new(&script);
    let h = Headroom::load(&paths, now());

    let mut app = App {
        view: View::Headroom,
        ..App::default()
    };
    // First model is agy / gemini-4-neon-* -> agy:gemini exhausted.
    app.handle_key_with_headroom(KeyCode::Char('m'), now(), Some(&h), &runner);
    app.handle_key_with_headroom(KeyCode::Enter, now(), Some(&h), &runner);

    let logged = fs::read_to_string(&log_file).unwrap();
    assert_eq!(logged.trim(), "mark agy:gemini exhausted");
    assert_eq!(
        app.headroom
            .feedback
            .as_ref()
            .map(|f| (f.ok, f.message.as_str())),
        Some((true, "agy:gemini: exhausted"))
    );
    // toktop must never create or write fleet-route.json itself.
    assert!(!paths.state.exists());
}

#[test]
fn nonzero_exit_shows_error_and_leaves_state_unchanged() {
    let (home, paths) = setup();
    let initial_state = r#"{"marks": {"opencode": {"until": null, "at": "2026-11-30T11:00:00Z"}}}"#;
    write_state(&paths.state, initial_state);
    let script = write_fake_script(
        home.path(),
        "fleet-route",
        "#!/bin/sh\necho \"permission denied on state file\" >&2\nexit 1\n",
    );
    let runner = SystemMarkRunner::new(&script);
    let h = Headroom::load(&paths, now());

    let mut app = App {
        view: View::Headroom,
        ..App::default()
    };
    app.headroom.selected = Some(("opencode".into(), "zai-coding-plan/glm-*".into()));
    app.handle_key_with_headroom(KeyCode::Char('m'), now(), Some(&h), &runner);
    app.handle_key_with_headroom(KeyCode::Char('y'), now(), Some(&h), &runner);

    let screen = render_headroom(&h, &app.headroom);
    assert!(
        screen.contains("error: permission denied on state file"),
        "{screen}"
    );
    // State file and reloaded availability are unchanged.
    assert_eq!(fs::read_to_string(&paths.state).unwrap(), initial_state);
    let reloaded = Headroom::load(&paths, now());
    let opencode = reloaded
        .models
        .iter()
        .find(|m| m.harness == "opencode")
        .unwrap();
    assert!(matches!(
        opencode.availability,
        Availability::Exhausted { .. }
    ));
}

#[test]
fn missing_binary_shows_error_and_leaves_state_unchanged() {
    let (_home, paths) = setup();
    let runner = SystemMarkRunner::new("/nonexistent/toktop-missing-fleet-route");
    let h = Headroom::load(&paths, now());

    let mut app = App {
        view: View::Headroom,
        ..App::default()
    };
    app.handle_key_with_headroom(KeyCode::Char('m'), now(), Some(&h), &runner);
    app.handle_key_with_headroom(KeyCode::Char('y'), now(), Some(&h), &runner);

    let screen = render_headroom(&h, &app.headroom);
    assert!(
        screen.contains("error: fleet-route not found on PATH"),
        "{screen}"
    );
    assert!(!paths.state.exists());
    let reloaded = Headroom::load(&paths, now());
    assert!(reloaded
        .models
        .iter()
        .all(|m| m.availability == Availability::Ok));
}

#[test]
fn empty_headroom_ignores_toggle_key() {
    let runner = StubRunner::err(MarkError::NotFound);
    let empty = Headroom::default();
    let mut app = App {
        view: View::Headroom,
        ..App::default()
    };
    app.handle_key_with_headroom(KeyCode::Char('m'), now(), Some(&empty), &runner);
    assert!(app.headroom.pending.is_none());
    assert!(runner.calls().is_empty());
}

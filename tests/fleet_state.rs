use std::fs;
use std::path::Path;

use ratatui::backend::TestBackend;
use ratatui::Terminal;
use toktop::fleet::{Availability, FleetPaths, Headroom, ModelHeadroom, Until};
use toktop::sources::Roots;
use toktop::tui::headroom;
use toktop::usage::{parse_timestamp_ms, Window};

const MODELS: &str = r#"{
  "allowed": {
    "claude-code": ["opus", "sonnet"],
    "agy": ["gemini-4-neon-*", "claude-opus-5-5-*", "flash"],
    "opencode": ["zai-coding-plan/glm-*"]
  },
  "harnesses": {
    "claude-code": {"limits": {}},
    "agy": {"pools": {"gemini": ["gemini-*", "flash"], "claude": ["claude-*"]}},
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

fn exhausted(h: &Headroom) -> Vec<(String, String, String)> {
    h.models
        .iter()
        .filter_map(|m| match &m.availability {
            Availability::Exhausted { key, .. } => {
                Some((m.harness.clone(), m.model.clone(), key.clone()))
            }
            Availability::Ok => None,
        })
        .collect()
}

fn find<'a>(h: &'a Headroom, harness: &str, model: &str) -> &'a ModelHeadroom {
    h.models
        .iter()
        .find(|m| m.harness == harness && m.model == model)
        .unwrap()
}

fn t(s: &str) -> (String, String, String) {
    let mut p = s.split('|').map(str::to_owned);
    (p.next().unwrap(), p.next().unwrap(), p.next().unwrap())
}

#[test]
fn default_paths_resolve_under_home() {
    let roots = Roots { home: "/h".into() };
    let paths = FleetPaths::resolve(&roots, None, None);
    assert_eq!(paths.models, Path::new("/h/.aiglobal/fleet-models.json"));
    assert_eq!(
        paths.state,
        Path::new("/h/.local/state/dotagents/fleet-route.json")
    );

    let paths = FleetPaths::resolve(&roots, Some("/m.json".into()), Some("/xdg".into()));
    assert_eq!(paths.models, Path::new("/m.json"));
    assert_eq!(paths.state, Path::new("/xdg/dotagents/fleet-route.json"));
}

#[test]
fn missing_state_file_shows_every_allowed_model_ok() {
    let (_home, paths) = setup();
    let h = Headroom::load(&paths, now());
    assert_eq!(h.models.len(), 6);
    assert!(h.models.iter().all(|m| m.availability == Availability::Ok));
    assert!(h.notices.is_empty());
}

#[test]
fn harness_mark_covers_all_its_models_with_marked_time() {
    let (_home, paths) = setup();
    write_state(
        &paths.state,
        r#"{"marks": {"opencode": {"until": "2026-11-30T15:00:00Z", "reason": "5h limit",
            "at": "2026-11-30T11:00:00Z"}}, "cleared": {"agy": "2026-11-29T00:00:00Z"}}"#,
    );
    let h = Headroom::load(&paths, now());
    assert_eq!(
        exhausted(&h),
        vec![t("opencode|zai-coding-plan/glm-*|opencode")]
    );
    let Availability::Exhausted { mark, .. } =
        &find(&h, "opencode", "zai-coding-plan/glm-*").availability
    else {
        panic!("expected exhausted");
    };
    assert_eq!(mark.at.as_deref(), Some("2026-11-30T11:00:00Z"));
    assert_eq!(mark.until, Until::At("2026-11-30T15:00:00Z".into()));
    assert_eq!(mark.reason.as_deref(), Some("5h limit"));
}

#[test]
fn pool_mark_covers_only_that_pools_models() {
    let (_home, paths) = setup();
    write_state(
        &paths.state,
        r#"{"marks": {"agy:gemini": {"until": "2026-12-03T13:05:24.600Z", "reason": "quota",
            "at": "2026-11-30T10:00:00Z", "source": "manual"}}}"#,
    );
    let h = Headroom::load(&paths, now());
    assert_eq!(
        exhausted(&h),
        vec![
            t("agy|gemini-4-neon-*|agy:gemini"),
            t("agy|flash|agy:gemini"),
        ]
    );
    assert_eq!(
        find(&h, "agy", "claude-opus-5-5-*").availability,
        Availability::Ok
    );
}

#[test]
fn expired_mark_shows_ok_and_null_until_stays_exhausted() {
    let (_home, paths) = setup();
    write_state(
        &paths.state,
        r#"{"marks": {
            "opencode": {"until": "2026-11-30T11:59:59Z", "at": "2026-11-30T07:00:00Z"},
            "claude-code": {"until": null, "at": "2026-11-29T07:00:00Z"}
        }}"#,
    );
    let h = Headroom::load(&paths, now());
    assert_eq!(
        exhausted(&h),
        vec![
            t("claude-code|opus|claude-code"),
            t("claude-code|sonnet|claude-code"),
        ]
    );
}

#[test]
fn state_change_shows_on_next_load() {
    let (_home, paths) = setup();
    write_state(&paths.state, r#"{"marks": {}}"#);
    assert!(exhausted(&Headroom::load(&paths, now())).is_empty());

    write_state(
        &paths.state,
        r#"{"marks": {"claude-code": {"until": "2026-11-30T13:00:00Z", "at": "2026-11-30T11:30:00Z"}}}"#,
    );
    assert_eq!(exhausted(&Headroom::load(&paths, now())).len(), 2);

    fs::remove_file(&paths.state).unwrap();
    assert!(exhausted(&Headroom::load(&paths, now())).is_empty());
}

#[test]
fn unparsable_state_shows_all_ok_with_notice() {
    let (_home, paths) = setup();
    write_state(&paths.state, "{\"marks\": {not json");
    let h = Headroom::load(&paths, now());
    assert!(h.models.iter().all(|m| m.availability == Availability::Ok));
    assert_eq!(h.notices.len(), 1);
    assert!(h.notices[0].contains("fleet-route.json"));
    assert!(h.notices[0].contains("showing all models as ok"));
}

#[test]
fn missing_models_file_gives_notice_not_panic() {
    let (_home, paths) = setup();
    fs::remove_file(&paths.models).unwrap();
    let h = Headroom::load(&paths, now());
    assert!(h.models.is_empty());
    assert_eq!(h.notices.len(), 1);
    assert!(h.notices[0].contains("fleet-models.json"));
}

#[test]
fn headroom_view_renders_exhausted_model_with_marked_time() {
    let (_home, paths) = setup();
    write_state(
        &paths.state,
        r#"{"marks": {"opencode": {"until": "2026-11-30T15:00:00Z", "reason": "5h limit",
            "at": "2026-11-30T10:30:00Z"}}}"#,
    );
    let h = Headroom::load(&paths, now());
    let mut terminal = Terminal::new(TestBackend::new(220, 16)).unwrap();
    terminal
        .draw(|frame| headroom::render(frame, frame.area(), &h, Window::H5, Some(&[]), &[], now()))
        .unwrap();
    let screen: Vec<String> = {
        let buf = terminal.backend().buffer();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect()
    };
    let line = |needle: &str| screen.iter().find(|l| l.contains(needle)).unwrap();
    let opencode = line("zai-coding-plan/glm-*");
    assert!(opencode.contains("exhausted (opencode)"), "{opencode}");
    assert!(
        opencode.contains("marked 1h 30m ago, until 2026-11-30T15:00:00Z"),
        "{opencode}"
    );
    assert!(opencode.contains("5h limit"), "{opencode}");
    assert!(line("sonnet").contains(" ok"));
}

use std::fs;
use std::path::PathBuf;

use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};
use ratatui::Terminal;
use toktop::fleet::{FleetModels, FleetPaths, Headroom, Meter, OutputUsage, DEFAULT_THRESHOLD};
use toktop::sources::{CollectedSource, Harness, Roots, Status};
use toktop::tui::{self, headroom, App, View};
use toktop::usage::{parse_timestamp_ms, UsageEvent, Window};

/// Synthetic config: claude-code has a 5h cap, an uncalibrated 7d cap and an unknown `1h` key;
/// agy has no limits; opencode has no `limits` or `threshold` at all.
const MODELS: &str = r#"{
  "allowed": {
    "claude-code": ["claude-opus-*", "claude-sonnet-*"],
    "agy": ["gemini-4-neon-*"],
    "opencode": ["zai-coding-plan/glm-*"]
  },
  "harnesses": {
    "claude-code": {
      "limits": {"5h": {"output_tokens": 250000}, "7d": {"output_tokens": null}, "1h": {"output_tokens": 5}},
      "threshold": 0.8
    },
    "agy": {"limits": {}, "threshold": 0.5, "pools": {"gemini": ["gemini-*"]}},
    "opencode": {}
  }
}"#;

fn now() -> i64 {
    parse_timestamp_ms("2026-11-30T12:00:00Z").unwrap()
}

fn ts(hours_ago: i64) -> String {
    format!("2026-11-30T{:02}:00:00Z", 12 - hours_ago)
}

fn event(harness: Harness, model: &str, hours_ago: i64, output: u64) -> UsageEvent {
    UsageEvent {
        harness,
        model: model.to_owned(),
        project: "/workspace/demo".to_owned(),
        session: "sess-1".to_owned(),
        timestamp: ts(hours_ago),
        input: 1,
        output,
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

/// claude-code: opus 120k + 60k in the last 5h, sonnet 30k 1h ago, opus 500k 8h ago.
/// agy: 7k on one neon model.
fn collected() -> Vec<CollectedSource> {
    vec![
        source(
            Harness::ClaudeCode,
            vec![
                event(Harness::ClaudeCode, "claude-opus-5-5-x", 1, 120_000),
                event(Harness::ClaudeCode, "claude-opus-5-5-y", 2, 60_000),
                event(Harness::ClaudeCode, "claude-sonnet-5-5", 1, 30_000),
                event(Harness::ClaudeCode, "claude-opus-5-5-x", 8, 500_000),
            ],
        ),
        source(
            Harness::Agy,
            vec![event(Harness::Agy, "gemini-4-neon-medium", 1, 7_000)],
        ),
    ]
}

fn setup(models_json: Option<&str>) -> (tempfile::TempDir, Roots, FleetPaths) {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let paths = FleetPaths::resolve(&roots, None, None);
    if let Some(json) = models_json {
        fs::create_dir_all(paths.models.parent().unwrap()).unwrap();
        fs::write(&paths.models, json).unwrap();
    }
    (home, roots, paths)
}

fn load(json: &str) -> FleetModels {
    serde_json::from_str(json).unwrap()
}

/// Rendered buffer: one string per row, plus the buffer to inspect styles.
fn render(
    h: &Headroom,
    window: Window,
    collected: Option<&[CollectedSource]>,
) -> (Vec<String>, ratatui::buffer::Buffer) {
    let mut terminal = Terminal::new(TestBackend::new(200, 20)).unwrap();
    terminal
        .draw(|frame| headroom::render(frame, frame.area(), h, window, collected, now()))
        .unwrap();
    let buf = terminal.backend().buffer().clone();
    let lines = (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    (lines, buf)
}

fn line<'a>(screen: &'a [String], needle: &str) -> &'a str {
    screen
        .iter()
        .find(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("no line with {needle:?}:\n{}", screen.join("\n")))
}

/// Style of the first cell of `needle` on the first line containing `anchor`.
fn style_at(
    screen: &[String],
    buf: &ratatui::buffer::Buffer,
    anchor: &str,
    needle: &str,
) -> (Color, Modifier) {
    let y = screen.iter().position(|l| l.contains(anchor)).unwrap();
    let row = &screen[y];
    let byte = row.find(needle).unwrap();
    let x = row[..byte].chars().count() as u16;
    let cell = &buf[(x, y as u16)];
    (cell.fg, cell.modifier)
}

#[test]
fn limits_parse_present_null_absent_and_unknown_keys() {
    let models = load(MODELS);
    let claude = &models.harnesses["claude-code"];
    assert_eq!(claude.limit(Window::H5), Some(250_000));
    assert_eq!(claude.limit(Window::D7), None, "null is not calibrated");
    assert_eq!(claude.limit(Window::H24), None, "absent window");
    assert_eq!(models.harnesses["agy"].limit(Window::H5), None);
    assert_eq!(models.harnesses["opencode"].limit(Window::H5), None);
    assert!(claude.limits.contains_key("1h"), "unknown key parses");
    for window in Window::ALL {
        assert_ne!(
            claude.limit(window),
            Some(5),
            "unknown key never maps to {window}"
        );
    }
    let zero =
        load(r#"{"harnesses": {"x": {"limits": {"5h": {"output_tokens": 0}, "7d": null}}}}"#);
    assert_eq!(zero.harnesses["x"].limit(Window::H5), None, "0 is no limit");
    assert_eq!(zero.harnesses["x"].limit(Window::D7), None);
}

#[test]
fn threshold_defaults_to_point_eight() {
    let models = load(MODELS);
    assert_eq!(DEFAULT_THRESHOLD, 0.8);
    assert_eq!(models.harnesses["claude-code"].threshold(), 0.8);
    assert_eq!(models.harnesses["agy"].threshold(), 0.5);
    assert_eq!(models.harnesses["opencode"].threshold(), DEFAULT_THRESHOLD);
    let bad = load(r#"{"harnesses": {"x": {"threshold": 0}, "y": {"threshold": -1}}}"#);
    assert_eq!(bad.harnesses["x"].threshold(), DEFAULT_THRESHOLD);
    assert_eq!(bad.harnesses["y"].threshold(), DEFAULT_THRESHOLD);
}

#[test]
fn meter_warns_from_the_threshold_like_fleet_route() {
    let below = Meter::new(199_999, Some(250_000), 0.8);
    assert_eq!(
        below,
        Meter::Limited {
            used: 199_999,
            limit: 250_000,
            warning: false
        }
    );
    let at = Meter::new(200_000, Some(250_000), 0.8);
    assert!(matches!(at, Meter::Limited { warning: true, .. }));
    assert_eq!(at.ratio(), Some(0.8));
    let over = Meter::new(300_000, Some(250_000), 0.8);
    assert_eq!(over.ratio(), Some(1.2));
    assert_eq!(Meter::new(5, None, 0.8), Meter::NoLimit { used: 5 });
    assert_eq!(Meter::new(5, Some(0), 0.8), Meter::NoLimit { used: 5 });
    assert_eq!(Meter::new(5, None, 0.8).used(), 5);
}

#[test]
fn output_usage_sums_concrete_ids_matching_each_pattern_in_the_window() {
    let usage = OutputUsage::from_collected(&collected(), Window::H5, now());
    assert_eq!(usage.model("claude-code", "claude-opus-*"), 180_000);
    assert_eq!(usage.model("claude-code", "claude-sonnet-*"), 30_000);
    assert_eq!(usage.harness("claude-code"), 210_000);
    assert_eq!(usage.model("agy", "gemini-4-neon-*"), 7_000);
    assert_eq!(usage.harness("opencode"), 0);
    assert_eq!(usage.harness("copilot"), 0);

    let day = OutputUsage::from_collected(&collected(), Window::H24, now());
    assert_eq!(day.model("claude-code", "claude-opus-*"), 680_000);
}

#[test]
fn headroom_meter_uses_the_harness_limit_for_the_window() {
    let (_home, _roots, paths) = setup(Some(MODELS));
    let h = Headroom::load(&paths, now());
    assert!(h.notices.iter().all(|n| !n.contains("fleet-models")));
    assert!(matches!(
        h.meter("claude-code", 210_000, Window::H5),
        Meter::Limited {
            limit: 250_000,
            warning: true,
            ..
        }
    ));
    assert_eq!(
        h.meter("claude-code", 10, Window::D7),
        Meter::NoLimit { used: 10 }
    );
    assert_eq!(
        h.meter("copilot", 3, Window::H5),
        Meter::NoLimit { used: 3 }
    );
}

#[test]
fn headroom_view_shows_bars_against_the_limit_and_no_limit_text() {
    let (_home, _roots, paths) = setup(Some(MODELS));
    let h = Headroom::load(&paths, now());
    let data = collected();
    let (screen, buf) = render(&h, Window::H5, Some(&data));

    assert!(line(&screen, "window").contains(" 5h "));
    assert!(line(&screen, "harness").contains("output 5h / limit"));
    let opus = line(&screen, "claude-opus-*");
    assert!(opus.contains("███████░░░  72% 180.0k/250.0k"), "{opus}");
    let sonnet = line(&screen, "claude-sonnet-*");
    assert!(sonnet.contains("░  12% 30.0k/250.0k"), "{sonnet}");
    assert_eq!(
        style_at(&screen, &buf, "claude-sonnet-*", "█").0,
        Color::Green
    );

    // claude-code total: 210k of 250k is 84%, above the 0.8 threshold.
    let total = screen
        .iter()
        .find(|l| l.contains("total") && l.contains("250.0k"))
        .unwrap();
    assert!(total.contains("████████░░  84% 210.0k/250.0k"), "{total}");
    let y = screen.iter().position(|l| l == total).unwrap();
    let x = total[..total.find('█').unwrap()].chars().count() as u16;
    let cell = &buf[(x, y as u16)];
    assert_eq!(cell.fg, Color::Yellow);
    assert!(cell.modifier.contains(Modifier::BOLD));

    assert!(line(&screen, "gemini-4-neon-*").contains("7000 no limit"));
    assert!(line(&screen, "zai-coding-plan/glm-*").contains("0 no limit"));
    assert!(!line(&screen, "gemini-4-neon-*").contains('░'));
    assert!(line(&screen, "limits are per harness")
        .contains("its models share one 5h output-token cap"));
}

#[test]
fn model_above_the_threshold_is_highlighted_as_a_warning() {
    let (_home, _roots, paths) = setup(Some(MODELS));
    let h = Headroom::load(&paths, now());
    let data = vec![source(
        Harness::ClaudeCode,
        vec![event(Harness::ClaudeCode, "claude-sonnet-5-5", 1, 240_000)],
    )];
    let (screen, buf) = render(&h, Window::H5, Some(&data));
    assert!(line(&screen, "claude-sonnet-*").contains("96% 240.0k/250.0k"));
    let (fg, modifier) = style_at(&screen, &buf, "claude-sonnet-*", "█");
    assert_eq!(fg, Color::Yellow);
    assert!(modifier.contains(Modifier::BOLD));
    let (fg, _) = style_at(&screen, &buf, "claude-opus-*", "░");
    assert_eq!(fg, Color::Green, "0% stays a normal bar");
}

#[test]
fn uncalibrated_window_shows_usage_with_no_limit() {
    let (_home, _roots, paths) = setup(Some(MODELS));
    let h = Headroom::load(&paths, now());
    let data = collected();
    let (screen, _) = render(&h, Window::D7, Some(&data));
    assert!(line(&screen, "window").contains(" 7d "));
    assert!(line(&screen, "claude-opus-*").contains("680.0k no limit"));
    assert!(screen.iter().all(|l| !l.contains('█')));
}

#[test]
fn headroom_view_waits_for_the_first_collection() {
    let (_home, _roots, paths) = setup(Some(MODELS));
    let h = Headroom::load(&paths, now());
    let (screen, _) = render(&h, Window::H5, None);
    assert!(line(&screen, "claude-opus-*").contains("collecting..."));
}

#[test]
fn invalid_models_file_shows_path_and_parse_error_and_toktop_keeps_working() {
    let (_home, roots, paths) = setup(Some("{\"allowed\": {not json"));
    let h = Headroom::load(&paths, now());
    assert!(h.models.is_empty());
    let notice = &h.notices[0];
    assert!(
        notice.contains(&paths.models.display().to_string()),
        "{notice}"
    );
    assert!(
        notice.contains("key must be a string at line 1"),
        "{notice}"
    );

    // Through the dashboard: the headroom view shows the notice (wrapped, not clipped)
    // and the overview still renders the usage table.
    let fleet_paths = paths.clone();
    let data = collected();
    let mut app = App {
        view: View::Headroom,
        window: Window::H5,
        collected: Some(data),
        ..App::default()
    };
    let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
    terminal
        .draw(|frame| tui::draw(frame, &app, &roots, &fleet_paths, now()))
        .unwrap();
    let text: String = {
        let buf = terminal.backend().buffer();
        (0..buf.area.height)
            .flat_map(|y| (1..buf.area.width - 1).map(move |x| (x, y)))
            .map(|(x, y)| buf[(x, y)].symbol().to_owned())
            .collect()
    };
    assert!(text.contains("fleet-models.json"), "{text}");
    assert!(text.contains("key must be a string"), "{text}");

    app.view = View::Overview;
    terminal
        .draw(|frame| tui::draw(frame, &app, &roots, &fleet_paths, now()))
        .unwrap();
    let buf = terminal.backend().buffer();
    let overview: String = (0..buf.area.height)
        .flat_map(|y| (0..buf.area.width).map(move |x| (x, y)))
        .map(|(x, y)| buf[(x, y)].symbol().to_owned())
        .collect();
    assert!(overview.contains("claude-opus-5-5-x"), "{overview}");
}

#[test]
fn missing_models_file_shows_path_and_error() {
    let (_home, _roots, paths) = setup(None);
    let h = Headroom::load(&paths, now());
    let (screen, _) = render(&h, Window::H5, Some(&[]));
    let notice = line(&screen, "fleet-models.json");
    assert!(
        notice.contains(&paths.models.display().to_string()),
        "{notice}"
    );
    assert!(notice.contains("No such file or directory"), "{notice}");
}

#[test]
fn short_aliases_match_whole_segments_of_logged_model_ids() {
    let data = vec![
        source(
            Harness::ClaudeCode,
            vec![
                event(Harness::ClaudeCode, "claude-opus-5-5", 1, 100),
                event(Harness::ClaudeCode, "claude-sonnet-4", 1, 20),
                event(Harness::ClaudeCode, "claude-opusx-1", 1, 7),
            ],
        ),
        source(
            Harness::Agy,
            vec![
                event(Harness::Agy, "gemini-3-flash", 1, 5),
                event(Harness::Agy, "gemini-4-neon-medium", 1, 9),
            ],
        ),
    ];
    let usage = OutputUsage::from_collected(&data, Window::H5, now());
    assert_eq!(
        usage.model("claude-code", "opus"),
        100,
        "not claude-opusx-1"
    );
    assert_eq!(usage.model("claude-code", "sonnet"), 20);
    assert_eq!(usage.model("agy", "flash"), 5);
    assert_eq!(usage.model("agy", "neon"), 9);
    assert_eq!(
        usage.model("agy", "gemini-4-neon"),
        0,
        "a hyphenated name without * stays an exact match"
    );
}

#[test]
fn wrap_breaks_on_words_and_splits_long_tokens() {
    assert_eq!(headroom::wrap("ab cd ef", 5), vec!["ab cd", "ef"]);
    assert_eq!(headroom::wrap("x abcdefgh", 4), vec!["x", "abcd", "efgh"]);
    assert_eq!(headroom::wrap("", 4), vec![""]);
    assert_eq!(headroom::wrap("a\nb", 10), vec!["a", "b"]);
}

#[test]
fn long_path_parse_error_is_not_clipped_at_minimum_width() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let models = home
        .path()
        .join("a-rather-long-directory-name/nested/fleet-models.json");
    fs::create_dir_all(models.parent().unwrap()).unwrap();
    fs::write(&models, "{\"allowed\": {not json").unwrap();
    let paths = FleetPaths::resolve(&roots, Some(models.clone().into_os_string()), None);
    let mut h = Headroom::load(&paths, now());
    // A row so the state column can be checked at the minimum width.
    h.models.push(toktop::fleet::ModelHeadroom {
        harness: "claude-code".to_owned(),
        model: "opus".to_owned(),
        availability: toktop::fleet::Availability::Ok,
    });

    let mut terminal = Terminal::new(TestBackend::new(tui::MIN_WIDTH, 16)).unwrap();
    terminal
        .draw(|frame| headroom::render(frame, frame.area(), &h, Window::H5, Some(&[]), now()))
        .unwrap();
    let buf = terminal.backend().buffer();
    let rows: Vec<String> = (0..buf.area.height)
        .map(|y| {
            (1..buf.area.width - 1)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    let text: String = rows
        .iter()
        .map(|r| r.trim_end())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        text.contains("key must be a string at line 1 column 14; no models to show"),
        "{}",
        rows.join("\n")
    );
    let opus = line(&rows, "opus");
    assert!(opus.contains(" ok"), "{opus}");
}

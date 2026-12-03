use std::fs;
use std::path::PathBuf;

use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};
use ratatui::Terminal;
use toktop::fleet::{Calibration, FleetModels, FleetPaths, Headroom, DRIFT_THRESHOLD_PCT};
use toktop::sources::{CollectedSource, Harness, Roots, Status};
use toktop::tui::headroom;
use toktop::usage::{parse_timestamp_ms, UsageEvent, Window};

const MODELS: &str = r#"{
  "allowed": {
    "claude-code": ["claude-opus-*", "claude-sonnet-*", "claude-haiku-*"],
    "agy": ["gemini-4-neon-*", "flash"],
    "opencode": ["zai-coding-plan/glm-*"]
  },
  "harnesses": {
    "claude-code": {
      "limits": {"5h": {"output_tokens": 500000}},
      "calibration": {
        "claude-opus-*": {"5h": {"output_tokens": 150000}, "7d": {"output_tokens": null}, "1h": {"output_tokens": 10}},
        "claude-sonnet-*": {"5h": {"output_tokens": 100000}},
        "claude-haiku-*": {"5h": {"output_tokens": 100000}}
      },
      "threshold": 0.8
    },
    "agy": {
      "limits": {},
      "calibration": {
        "gemini-4-neon-*": {"5h": {"output_tokens": 100000}}
      }
    },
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

fn setup(models_json: &str) -> (tempfile::TempDir, FleetPaths) {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let paths = FleetPaths::resolve(&roots, None, None);
    fs::create_dir_all(paths.models.parent().unwrap()).unwrap();
    fs::write(&paths.models, models_json).unwrap();
    (home, paths)
}

fn load(json: &str) -> FleetModels {
    serde_json::from_str(json).unwrap()
}

fn render(
    h: &Headroom,
    window: Window,
    collected: Option<&[CollectedSource]>,
) -> (Vec<String>, ratatui::buffer::Buffer) {
    let mut terminal = Terminal::new(TestBackend::new(220, 20)).unwrap();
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
fn calibration_parses_present_null_zero_absent_unknown_and_globs() {
    let models = load(MODELS);
    let claude = &models.harnesses["claude-code"];
    assert_eq!(
        claude.calibration("claude-opus-*", Window::H5),
        Some(150_000)
    );
    assert_eq!(claude.calibration("claude-opus-*", Window::D7), None);
    assert_eq!(claude.calibration("claude-opus-*", Window::H24), None);
    for window in Window::ALL {
        assert_ne!(claude.calibration("claude-opus-*", window), Some(10));
    }
    assert_eq!(
        models.harnesses["agy"].calibration("flash", Window::H5),
        None
    );
    assert_eq!(
        models.harnesses["opencode"].calibration("zai-coding-plan/glm-*", Window::H5),
        None
    );

    let globs = load(
        r#"{
          "harnesses": {
            "claude-code": {
              "calibration": {
                "claude-*": {"5h": {"output_tokens": 100000}},
                "claude-opus-*": {"5h": {"output_tokens": 200000}},
                "claude-opus-zero": {"5h": {"output_tokens": 0}},
                "claude-opus-null": {"5h": null}
              }
            }
          }
        }"#,
    );
    let h = &globs.harnesses["claude-code"];
    assert_eq!(h.calibration("claude-opus-5-5", Window::H5), Some(200_000));
    assert_eq!(h.calibration("claude-sonnet-4", Window::H5), Some(100_000));
    assert_eq!(h.calibration("claude-opus-zero", Window::H5), None);
    assert_eq!(h.calibration("claude-opus-null", Window::H5), None);
}

#[test]
fn calibration_computes_signed_diff_and_exact_20_percent_drift_boundary() {
    assert_eq!(DRIFT_THRESHOLD_PCT, 20);
    assert_eq!(
        Calibration::new(100, None),
        Calibration::Uncalibrated { measured: 100 }
    );
    assert_eq!(
        Calibration::new(100, Some(0)),
        Calibration::Uncalibrated { measured: 100 }
    );

    assert_eq!(
        Calibration::new(100_000, Some(100_000)),
        Calibration::Calibrated {
            measured: 100_000,
            calibrated: 100_000,
            diff_pct: 0.0,
            drift: false,
        }
    );

    // Exact +20% and -20% are not above 20%.
    assert!(matches!(
        Calibration::new(120_000, Some(100_000)),
        Calibration::Calibrated { drift: false, .. }
    ));
    assert!(matches!(
        Calibration::new(80_000, Some(100_000)),
        Calibration::Calibrated { drift: false, .. }
    ));
    assert!(matches!(
        Calibration::new(84, Some(70)),
        Calibration::Calibrated { drift: false, .. }
    ));
    assert!(matches!(
        Calibration::new(56, Some(70)),
        Calibration::Calibrated { drift: false, .. }
    ));

    // Strictly above 20% in either direction is flagged as drift.
    assert!(matches!(
        Calibration::new(120_001, Some(100_000)),
        Calibration::Calibrated { drift: true, .. }
    ));
    assert!(matches!(
        Calibration::new(79_999, Some(100_000)),
        Calibration::Calibrated { drift: true, .. }
    ));
    assert!(matches!(
        Calibration::new(85, Some(70)),
        Calibration::Calibrated { drift: true, .. }
    ));
    assert!(matches!(
        Calibration::new(55, Some(70)),
        Calibration::Calibrated { drift: true, .. }
    ));
    assert_eq!(
        Calibration::new(0, Some(100_000)),
        Calibration::Calibrated {
            measured: 0,
            calibrated: 100_000,
            diff_pct: -100.0,
            drift: true,
        }
    );
}

#[test]
fn headroom_calibration_looks_up_harness_model_and_window() {
    let (_home, paths) = setup(MODELS);
    let h = Headroom::load(&paths, now());
    assert!(matches!(
        h.calibration("claude-code", "claude-opus-*", 180_000, Window::H5),
        Calibration::Calibrated {
            measured: 180_000,
            calibrated: 150_000,
            drift: false,
            ..
        }
    ));
    assert_eq!(
        h.calibration("claude-code", "claude-opus-*", 180_000, Window::D7),
        Calibration::Uncalibrated { measured: 180_000 }
    );
    assert_eq!(
        h.calibration("agy", "flash", 5_000, Window::H5),
        Calibration::Uncalibrated { measured: 5_000 }
    );
}

#[test]
fn headroom_view_shows_measured_calibrated_percent_diff_drift_and_na() {
    let (_home, paths) = setup(MODELS);
    let h = Headroom::load(&paths, now());
    let data = vec![
        source(
            Harness::ClaudeCode,
            vec![
                // 180k vs 150k -> +20%, within threshold
                event(Harness::ClaudeCode, "claude-opus-5-5", 1, 180_000),
                // 130k vs 100k -> +30%, drift
                event(Harness::ClaudeCode, "claude-sonnet-5-5", 1, 130_000),
                // 70k vs 100k -> -30%, drift
                event(Harness::ClaudeCode, "claude-haiku-5-5", 1, 70_000),
            ],
        ),
        source(
            Harness::Agy,
            vec![
                // 120.1k vs 100k -> +20.1% DRIFT (avoids confusing +20% DRIFT)
                event(Harness::Agy, "gemini-4-neon-medium", 1, 120_100),
                event(Harness::Agy, "gemini-3-flash", 1, 5_000),
            ],
        ),
    ];

    let (screen, buf) = render(&h, Window::H5, Some(&data));
    assert!(line(&screen, "harness").contains("calibration"));

    let opus = line(&screen, "claude-opus-*");
    assert!(opus.contains("180.0k/150.0k +20%"), "{opus}");
    assert!(!opus.contains("DRIFT"), "{opus}");
    assert_eq!(
        style_at(&screen, &buf, "claude-opus-*", "180.0k/150.0k").0,
        Color::Green
    );

    let sonnet = line(&screen, "claude-sonnet-*");
    assert!(sonnet.contains("130.0k/100.0k +30% DRIFT"), "{sonnet}");
    let (fg, modifier) = style_at(&screen, &buf, "claude-sonnet-*", "DRIFT");
    assert_eq!(fg, Color::Yellow);
    assert!(modifier.contains(Modifier::BOLD));

    let haiku = line(&screen, "claude-haiku-*");
    assert!(haiku.contains("70.0k/100.0k -30% DRIFT"), "{haiku}");
    let (fg, modifier) = style_at(&screen, &buf, "claude-haiku-*", "DRIFT");
    assert_eq!(fg, Color::Yellow);
    assert!(modifier.contains(Modifier::BOLD));

    let neon = line(&screen, "gemini-4-neon-*");
    assert!(neon.contains("120.1k/100.0k +20.1% DRIFT"), "{neon}");

    let flash = line(&screen, "flash");
    assert!(flash.contains("n/a"), "{flash}");
    assert_eq!(style_at(&screen, &buf, "flash", "n/a").0, Color::DarkGray);

    let glm = line(&screen, "zai-coding-plan/glm-*");
    assert!(glm.contains("n/a"), "{glm}");

    for total in screen.iter().filter(|l| l.contains("total")) {
        assert!(!total.contains("n/a"), "{total}");
        assert!(!total.contains("DRIFT"), "{total}");
    }
}

#[test]
fn headroom_view_updates_calibration_per_window_and_while_collecting() {
    let (_home, paths) = setup(MODELS);
    let h = Headroom::load(&paths, now());

    let (collecting, _) = render(&h, Window::H5, None);
    let opus = line(&collecting, "claude-opus-*");
    assert_eq!(opus.matches("collecting...").count(), 2, "{opus}");
    let flash = line(&collecting, "flash");
    assert!(flash.contains("n/a"), "{flash}");

    let (week, _) = render(&h, Window::D7, Some(&[]));
    assert!(line(&week, "claude-opus-*").contains("n/a"));
}

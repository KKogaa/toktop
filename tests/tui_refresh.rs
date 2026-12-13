use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use clap::Parser;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use toktop::cli::Cli;
use toktop::fleet::FleetPaths;
use toktop::sources::{CollectedSource, Harness, Roots, Status};
use toktop::tui::refresh::{self, Collector, HarnessRefresh, LiveCache, DEFAULT_REFRESH_SECS};
use toktop::tui::{self, App, View};
use toktop::usage::{parse_timestamp_ms, UsageEvent};

fn now() -> i64 {
    parse_timestamp_ms("2026-01-20T00:00:00Z").unwrap()
}

fn event(harness: Harness, model: &str, input: u64) -> UsageEvent {
    UsageEvent {
        harness,
        model: model.to_owned(),
        project: "/workspace/demo".to_owned(),
        cwd: None,
        subagent: None,
        session: "sess-1".to_owned(),
        timestamp: "2026-01-19T23:00:00Z".to_owned(),
        input,
        output: input * 2,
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

fn wait_for_finish(collector: &mut Collector, finish_at: Instant) -> Vec<HarnessRefresh> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(results) = collector.poll_finished(finish_at) {
            return results;
        }
        assert!(
            Instant::now() < deadline,
            "collector did not finish in time"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn claude_line(id: &str, input: u64) -> String {
    format!(
        r#"{{"type":"assistant","timestamp":"2026-01-19T23:00:00Z","sessionId":"s1","requestId":"req-{id}","cwd":"/workspace/demo","message":{{"id":"msg-{id}","model":"claude-opus-4","usage":{{"input_tokens":{input},"output_tokens":10,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}}}}}"#
    )
}

#[test]
fn cli_parses_default_and_custom_interval_and_rejects_zero() {
    let default_cli = Cli::try_parse_from(["toktop"]).unwrap();
    assert_eq!(default_cli.interval, DEFAULT_REFRESH_SECS);

    let custom_cli = Cli::try_parse_from(["toktop", "--interval", "5"]).unwrap();
    assert_eq!(custom_cli.interval, 5);

    assert!(Cli::try_parse_from(["toktop", "--interval", "0"]).is_err());
    assert!(Cli::try_parse_from(["toktop", "--interval", "-5"]).is_err());
}

#[test]
fn collector_respects_five_second_refresh_interval_without_overlapping() {
    let runs = Arc::new(AtomicUsize::new(0));
    let runs_clone = Arc::clone(&runs);
    let mut collector = Collector::with_fn(Duration::from_secs(5), move || {
        runs_clone.fetch_add(1, Ordering::SeqCst);
        vec![]
    });
    assert_eq!(collector.interval(), Duration::from_secs(5));

    let t0 = Instant::now();
    assert!(
        collector.start_if_due(t0),
        "initial pass starts immediately"
    );
    assert!(
        !collector.start_if_due(t0 + Duration::from_secs(10)),
        "never overlaps while a pass is in flight"
    );

    let t1 = t0 + Duration::from_millis(20);
    let _ = wait_for_finish(&mut collector, t1);
    assert_eq!(runs.load(Ordering::SeqCst), 1);

    assert!(!collector.start_if_due(t1 + Duration::from_secs(4)));
    assert!(!collector.start_if_due(t1 + Duration::from_millis(4999)));
    assert!(collector.start_if_due(t1 + Duration::from_secs(5)));

    let t2 = t1 + Duration::from_secs(5) + Duration::from_millis(20);
    let _ = wait_for_finish(&mut collector, t2);
    assert_eq!(runs.load(Ordering::SeqCst), 2);

    assert!(!collector.start_if_due(t2 + Duration::from_secs(4)));
    assert!(collector.start_if_due(t2 + Duration::from_secs(5)));
    let _ = wait_for_finish(&mut collector, t2 + Duration::from_secs(5));
    assert_eq!(runs.load(Ordering::SeqCst), 3);
}

#[test]
fn new_usage_written_to_disk_appears_on_next_refresh_without_keypress() {
    let home = tempfile::tempdir().unwrap();
    let projects_dir = home.path().join(".claude").join("projects").join("demo");
    fs::create_dir_all(&projects_dir).unwrap();
    let transcript = projects_dir.join("session.jsonl");
    fs::write(&transcript, format!("{}\n", claude_line("1", 100))).unwrap();

    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let mut app = App {
        view: toktop::tui::View::Models,
        ..App::default()
    };
    let mut collector = Collector::new(
        roots.clone(),
        Duration::from_secs(5),
        Duration::from_secs(60),
    );

    let t0 = Instant::now();
    assert!(collector.start_if_due(t0));
    let first = wait_for_finish(&mut collector, t0);
    app.apply_refresh(first);

    let before = screen(90, 16, &app, &roots);
    assert!(before.contains("100"), "initial usage missing:\n{before}");

    let mut file = OpenOptions::new().append(true).open(&transcript).unwrap();
    writeln!(file, "{}", claude_line("2", 250)).unwrap();
    file.flush().unwrap();

    let t1 = t0 + Duration::from_secs(5);
    assert!(collector.start_if_due(t1));
    let second = wait_for_finish(&mut collector, t1);
    app.apply_refresh(second);

    let after = screen(90, 16, &app, &roots);
    assert!(
        after.contains("350"),
        "updated usage missing after refresh:\n{after}"
    );
    app.view = View::Projects;
    let projects_after = screen(90, 16, &app, &roots);
    assert!(
        projects_after.contains("demo") && projects_after.contains("370"),
        "projects view did not reflect refreshed usage:\n{projects_after}"
    );
    assert!(app.stale.is_empty());
}

#[test]
fn dropping_the_collector_saves_what_the_save_interval_held_back() {
    let home = tempfile::tempdir().unwrap();
    let projects_dir = home.path().join(".claude").join("projects").join("demo");
    fs::create_dir_all(&projects_dir).unwrap();
    let transcript = projects_dir.join("session.jsonl");
    fs::write(&transcript, format!("{}\n", claude_line("1", 100))).unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let save_every = Duration::from_secs(3600);
    let mut collector = Collector::new(roots.clone(), Duration::from_secs(5), save_every);
    let t0 = Instant::now();
    assert!(collector.start_if_due(t0));
    wait_for_finish(&mut collector, t0);
    let mut file = OpenOptions::new().append(true).open(&transcript).unwrap();
    writeln!(file, "{}", claude_line("2", 250)).unwrap();
    let t1 = t0 + Duration::from_secs(5);
    assert!(collector.start_if_due(t1));
    wait_for_finish(&mut collector, t1);

    drop(collector);

    let (_, stats) = LiveCache::open(roots, save_every).refresh(Instant::now());
    assert_eq!(stats.bytes_parsed, 0);
}

fn screen_for(app: &mut App, harness: Harness, width: u16, roots: &Roots) -> String {
    app.models.harness = harness;
    screen(width, 18, app, roots)
}

#[test]
fn failing_harness_shows_stale_marker_while_other_harnesses_update_and_recovers() {
    let roots = Roots {
        home: PathBuf::from("/synthetic-home"),
    };
    let mut app = App {
        view: toktop::tui::View::Models,
        ..App::default()
    };

    app.apply_refresh(vec![
        HarnessRefresh {
            harness: Harness::ClaudeCode,
            result: Ok(source(
                Harness::ClaudeCode,
                vec![event(Harness::ClaudeCode, "claude-opus-4", 100)],
            )),
        },
        HarnessRefresh {
            harness: Harness::Agy,
            result: Ok(source(
                Harness::Agy,
                vec![event(Harness::Agy, "gemini-3", 50)],
            )),
        },
        HarnessRefresh {
            harness: Harness::Opencode,
            result: Ok(source(
                Harness::Opencode,
                vec![event(Harness::Opencode, "gpt-5", 200)],
            )),
        },
    ]);
    assert!(app.stale.is_empty());
    let initial = screen(90, 18, &app, &roots);
    assert!(!initial.contains("stale"), "unexpected stale:\n{initial}");

    // Second refresh: Claude Code and agy get new usage, OpenCode fails.
    app.apply_refresh(vec![
        HarnessRefresh {
            harness: Harness::ClaudeCode,
            result: Ok(source(
                Harness::ClaudeCode,
                vec![event(Harness::ClaudeCode, "claude-opus-4", 300)],
            )),
        },
        HarnessRefresh {
            harness: Harness::Agy,
            result: Ok(source(
                Harness::Agy,
                vec![event(Harness::Agy, "gemini-3", 80)],
            )),
        },
        HarnessRefresh {
            harness: Harness::Opencode,
            result: Err("sqlite database locked".to_owned()),
        },
    ]);

    assert_eq!(app.stale.len(), 1);
    assert!(app.stale.contains(&Harness::Opencode));

    for width in [tui::MIN_WIDTH, 90] {
        let claude = screen_for(&mut app, Harness::ClaudeCode, width, &roots);
        assert!(
            claude.contains("300"),
            "claude-code did not update:\n{claude}"
        );
        assert!(!claude.contains("stale"), "{claude}");
        let agy = screen_for(&mut app, Harness::Agy, width, &roots);
        assert!(agy.contains("80"), "agy did not update:\n{agy}");
        let opencode = screen_for(&mut app, Harness::Opencode, width, &roots);
        assert!(
            opencode.contains("200"),
            "opencode lost cached data:\n{opencode}"
        );
        assert!(
            opencode.contains("stale"),
            "expected the stale marker at width {width}:\n{opencode}"
        );
    }

    // Third refresh: OpenCode recovers and updates to 400; stale marker clears.
    app.apply_refresh(vec![
        HarnessRefresh {
            harness: Harness::ClaudeCode,
            result: Ok(source(
                Harness::ClaudeCode,
                vec![event(Harness::ClaudeCode, "claude-opus-4", 300)],
            )),
        },
        HarnessRefresh {
            harness: Harness::Agy,
            result: Ok(source(
                Harness::Agy,
                vec![event(Harness::Agy, "gemini-3", 80)],
            )),
        },
        HarnessRefresh {
            harness: Harness::Opencode,
            result: Ok(source(
                Harness::Opencode,
                vec![event(Harness::Opencode, "gpt-5", 400)],
            )),
        },
    ]);

    assert!(app.stale.is_empty());
    let recovered = screen_for(&mut app, Harness::Opencode, 90, &roots);
    assert!(
        recovered.contains("400"),
        "opencode did not recover:\n{recovered}"
    );
    assert!(
        !recovered.contains("stale"),
        "stale marker did not clear:\n{recovered}"
    );
}

#[test]
fn corrupt_opencode_db_marks_only_opencode_stale_while_claude_still_loads() {
    let home = tempfile::tempdir().unwrap();
    let projects_dir = home.path().join(".claude").join("projects").join("demo");
    fs::create_dir_all(&projects_dir).unwrap();
    fs::write(
        projects_dir.join("session.jsonl"),
        format!("{}\n", claude_line("1", 125)),
    )
    .unwrap();

    let opencode_dir = home.path().join(".local").join("share").join("opencode");
    fs::create_dir_all(&opencode_dir).unwrap();
    fs::write(opencode_dir.join("opencode.db"), b"not a valid sqlite file").unwrap();

    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let results = refresh::collect_all(&roots);
    let mut app = App {
        view: toktop::tui::View::Models,
        ..App::default()
    };
    app.apply_refresh(results);

    assert!(app.stale.contains(&Harness::Opencode));
    assert!(!app.stale.contains(&Harness::ClaudeCode));

    for width in [tui::MIN_WIDTH, 90] {
        let claude = screen_for(&mut app, Harness::ClaudeCode, width, &roots);
        assert!(
            claude.contains("125"),
            "claude-code missing at width {width}:\n{claude}"
        );
        assert!(!claude.contains("stale"), "{claude}");
        let opencode = screen_for(&mut app, Harness::Opencode, width, &roots);
        assert!(
            opencode.contains("stale"),
            "stale marker missing at width {width}:\n{opencode}"
        );
    }
}

use std::fs;
use std::process::Command;

use toktop::cli::summary;
use toktop::sources::{claude, Harness, Roots, Status};
use toktop::usage::total_by_model;

fn fixture_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let src =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude/projects");
    let dst = home.path().join(".claude/projects");
    fs::create_dir_all(&dst).unwrap();
    copy_dir(&src, &dst);
    home
}

fn copy_dir(src: &std::path::Path, dst: &std::path::Path) {
    for entry in fs::read_dir(src).unwrap().flatten() {
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            fs::create_dir_all(&target).unwrap();
            copy_dir(&path, &target);
        } else {
            fs::copy(&path, &target).unwrap();
        }
    }
}

#[test]
fn totals_are_summed_per_model() {
    let home = fixture_home();
    let collected = claude::collect(&home.path().join(".claude/projects"));
    let totals = total_by_model(&collected.events);

    let opus = totals.get("claude-opus-5-5").unwrap();
    assert_eq!(
        (opus.input, opus.output, opus.cache_read, opus.cache_write),
        (110, 220, 440, 330)
    );
    let sonnet = totals.get("claude-sonnet-4").unwrap();
    assert_eq!(
        (
            sonnet.input,
            sonnet.output,
            sonnet.cache_read,
            sonnet.cache_write
        ),
        (1, 2, 4, 3)
    );
    assert_eq!(totals.len(), 2);
}

#[test]
fn duplicate_messages_across_lines_and_files_are_counted_once() {
    let home = fixture_home();
    let collected = claude::collect(&home.path().join(".claude/projects"));
    let opus_count = collected
        .events
        .iter()
        .filter(|e| e.model == "claude-opus-5-5")
        .count();
    // msg_a1 appears twice in session one and once in session two: counted once.
    assert_eq!(opus_count, 2);
}

#[test]
fn malformed_lines_are_skipped_with_a_warning_count() {
    let home = fixture_home();
    let collected = claude::collect(&home.path().join(".claude/projects"));
    assert_eq!(collected.warnings, 1);
    // The rest of the file is still counted, including the synthetic entry being
    // skipped silently: 3 unique events overall.
    assert_eq!(collected.events.len(), 3);
}

#[test]
fn invalid_utf8_line_does_not_discard_other_events() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("projects");
    fs::create_dir(&root).unwrap();
    let contents = b"\xff\n{\"type\":\"assistant\",\"requestId\":\"req\",\"message\":{\"id\":\"msg\",\"model\":\"test-model\",\"usage\":{\"input_tokens\":12}}}\n";
    fs::write(root.join("session.jsonl"), contents).unwrap();

    let collected = claude::collect(&root);
    assert_eq!(collected.warnings, 1);
    assert_eq!(collected.events.len(), 1);
    assert_eq!(collected.events[0].input, 12);
}

#[test]
fn unreadable_project_root_is_reported() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("projects");
    fs::write(&root, b"not a directory").unwrap();

    let collected = claude::collect(&root);
    assert_eq!(collected.warnings, 1);
}

#[test]
fn events_carry_project_session_and_timestamp() {
    let home = fixture_home();
    let collected = claude::collect(&home.path().join(".claude/projects"));
    let event = collected
        .events
        .iter()
        .find(|e| e.model == "claude-sonnet-4")
        .unwrap();
    assert_eq!(event.project, "-tmp-demo-app");
    assert_eq!(event.session, "11111111-1111-1111-1111-111111111111");
    assert_eq!(event.timestamp, "2026-11-01T10:00:03.000Z");
}

#[test]
fn summary_reports_claude_usage_in_text_and_json() {
    let home = fixture_home();
    let report = summary(&Roots {
        home: home.path().to_path_buf(),
    });

    let claude_status = report
        .harnesses
        .iter()
        .find(|s| s.harness == Harness::ClaudeCode)
        .unwrap();
    assert_eq!(claude_status.status, Status::Found);
    assert_eq!(claude_status.usage.len(), 2);
    assert_eq!(claude_status.warnings, 1);

    let json = serde_json::to_value(&report).unwrap();
    let claude_json = &json["harnesses"][0];
    assert_eq!(claude_json["usage"][0]["model"], "claude-opus-5-5");
    assert_eq!(claude_json["usage"][0]["input"], 110);
    assert_eq!(claude_json["usage"][0]["cache_write"], 330);
    assert_eq!(claude_json["warnings"], 1);
}

#[test]
fn cli_summary_reports_totals_and_warnings() {
    let home = fixture_home();
    let output = Command::new(env!("CARGO_BIN_EXE_toktop"))
        .env("HOME", home.path())
        .arg("summary")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("claude-opus-5-5"));
    assert!(text.contains("in          110"));
    assert!(text.contains("cache-w          330"));
    assert!(text.contains("1 malformed or unreadable input warnings"));

    let output = Command::new(env!("CARGO_BIN_EXE_toktop"))
        .env("HOME", home.path())
        .args(["summary", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["harnesses"][0]["usage"][0]["input"], 110);
    assert_eq!(json["harnesses"][0]["warnings"], 1);
}

#[test]
fn missing_claude_dir_shows_not_found() {
    let home = tempfile::tempdir().unwrap();
    let report = summary(&Roots {
        home: home.path().to_path_buf(),
    });
    let claude_status = report
        .harnesses
        .iter()
        .find(|s| s.harness == Harness::ClaudeCode)
        .unwrap();
    assert_eq!(claude_status.status, Status::NotFound);
    assert!(claude_status.usage.is_empty());
}

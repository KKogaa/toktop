use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{json, Value};

/// Claude Code has two models (one malformed line), agy is present but empty, OpenCode is absent.
fn write_home(home: &Path) {
    let claude_dir = home.join(".claude/projects/demo-app");
    fs::create_dir_all(&claude_dir).unwrap();
    let event = |id: &str, model: &str, input: u64| {
        json!({
            "type": "assistant",
            "timestamp": "2020-01-01T00:00:00Z",
            "cwd": "/workspace/demo",
            "sessionId": "s-1",
            "requestId": format!("req-{id}"),
            "message": {
                "id": format!("msg-{id}"),
                "model": model,
                "usage": {
                    "input_tokens": input,
                    "output_tokens": 2,
                    "cache_read_input_tokens": 3,
                    "cache_creation_input_tokens": 4
                }
            }
        })
    };
    let lines = format!(
        "{}\n{{not json\n{}\n",
        event("1", "claude-opus-5-5", 10),
        event("2", "claude-sonnet-5-5", 100),
    );
    fs::write(claude_dir.join("session.jsonl"), lines).unwrap();
    fs::create_dir_all(home.join(".gemini/antigravity-cli/brain")).unwrap();
}

fn run_summary(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_toktop"))
        .arg("summary")
        .args(args)
        .env("HOME", home)
        .output()
        .unwrap()
}

/// The whole of stdout must parse as exactly one JSON document.
fn parse_stdout(output: &Output) -> Value {
    assert!(output.status.success(), "exit: {:?}", output.status);
    serde_json::from_slice(&output.stdout).expect("stdout is one valid JSON document")
}

fn harness<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["harnesses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["harness"] == name)
        .unwrap()
}

#[test]
fn json_has_schema_version_and_window_harness_and_model_totals() {
    let home = tempfile::tempdir().unwrap();
    write_home(home.path());

    let output = run_summary(home.path(), &["--json"]);
    let report = parse_stdout(&output);

    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["window"], "all");
    let windows: Vec<&str> = report["windows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["window"].as_str().unwrap())
        .collect();
    assert_eq!(windows, ["5h", "24h", "7d", "30d", "all"]);
    assert_eq!(
        report["windows"][4]["totals"],
        json!({"input": 110, "output": 4, "cache_read": 6, "cache_write": 8})
    );
    assert_eq!(report["windows"][0]["totals"]["input"], 0);

    let claude = harness(&report, "claude-code");
    assert_eq!(claude["status"], "found");
    assert_eq!(
        claude["totals"],
        json!({"input": 110, "output": 4, "cache_read": 6, "cache_write": 8})
    );
    let models: Vec<(&str, u64)> = claude["usage"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| (u["model"].as_str().unwrap(), u["input"].as_u64().unwrap()))
        .collect();
    assert_eq!(
        models,
        [("claude-opus-5-5", 10), ("claude-sonnet-5-5", 100)]
    );
}

#[test]
fn json_warnings_are_a_field_and_never_reach_stdout_as_text() {
    let home = tempfile::tempdir().unwrap();
    write_home(home.path());

    let output = run_summary(home.path(), &["--json"]);
    let report = parse_stdout(&output);

    assert_eq!(harness(&report, "claude-code")["warnings"], 1);
    assert!(
        output.stderr.is_empty(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn json_lists_missing_harness_as_not_found_with_zero_totals() {
    let home = tempfile::tempdir().unwrap();
    write_home(home.path());

    let report = parse_stdout(&run_summary(home.path(), &["--json"]));

    let opencode = harness(&report, "opencode");
    assert_eq!(opencode["status"], "not_found");
    assert_eq!(opencode["usage"], json!([]));
    assert_eq!(
        opencode["totals"],
        json!({"input": 0, "output": 0, "cache_read": 0, "cache_write": 0})
    );
    assert_eq!(opencode["warnings"], 0);
}

#[test]
fn json_with_window_scopes_harness_totals_to_that_window() {
    let home = tempfile::tempdir().unwrap();
    write_home(home.path());

    let report = parse_stdout(&run_summary(home.path(), &["--json", "--window", "5h"]));

    assert_eq!(report["window"], "5h");
    assert_eq!(report["windows"].as_array().unwrap().len(), 1);
    let claude = harness(&report, "claude-code");
    assert_eq!(claude["usage"], json!([]));
    assert_eq!(claude["totals"]["input"], 0);
}

#[test]
fn json_errors_go_to_stderr_and_leave_stdout_empty() {
    let output = Command::new(env!("CARGO_BIN_EXE_toktop"))
        .args(["summary", "--json"])
        .env_remove("HOME")
        .output()
        .unwrap();

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).starts_with("toktop: "));
}

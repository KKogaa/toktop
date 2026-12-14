#[path = "common/toktop_bin.rs"]
mod toktop_bin;

use std::fs;
use std::path::Path;
use std::process::Output;

use serde_json::{json, Value};

/// Two Claude projects: `demo` with sessions s-1 (opus, one malformed line) and s-2 (sonnet),
/// and `other` with session s-3.
fn write_home(home: &Path) {
    let event = |id: &str, model: &str, session: &str, cwd: &str, input: u64| {
        json!({
            "type": "assistant",
            "timestamp": "2020-01-01T00:00:00Z",
            "cwd": cwd,
            "sessionId": session,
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
    let demo = home.join(".claude/projects/demo");
    fs::create_dir_all(&demo).unwrap();
    fs::write(
        demo.join("a.jsonl"),
        format!(
            "{}\n{{not json\n{}\n",
            event("1", "claude-opus-5-5", "s-1", "/workspace/demo", 10),
            event("2", "claude-sonnet-5-5", "s-2", "/workspace/demo", 100),
        ),
    )
    .unwrap();
    let other = home.join(".claude/projects/other");
    fs::create_dir_all(&other).unwrap();
    fs::write(
        other.join("b.jsonl"),
        format!(
            "{}\n",
            event("3", "claude-opus-5-5", "s-3", "/workspace/other", 1)
        ),
    )
    .unwrap();
}

fn run(home: &Path, args: &[&str]) -> Output {
    toktop_bin::toktop()
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .output()
        .unwrap()
}

fn json_of(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("stdout is one JSON document")
}

#[test]
fn projects_json_lists_projects_with_totals_cost_and_warnings() {
    let home = tempfile::tempdir().unwrap();
    write_home(home.path());
    let report = json_of(&run(
        home.path(),
        &["projects", "--window", "all", "--json"],
    ));

    assert_eq!(report["schema_version"], toktop::JSON_SCHEMA_VERSION);
    assert_eq!(report["window"], "all");
    let projects = report["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 2);
    assert_eq!(projects[0]["project"], "/workspace/demo");
    assert_eq!(projects[0]["totals"]["input"], 110);
    assert!(projects[0]["cost_usd"].as_f64().unwrap() > 0.0);
    let claude = report["harnesses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["harness"] == "claude-code")
        .unwrap();
    assert_eq!(claude["warnings"], 1);
}

#[test]
fn projects_window_excludes_old_usage() {
    let home = tempfile::tempdir().unwrap();
    write_home(home.path());
    let report = json_of(&run(home.path(), &["projects", "--window", "7d", "--json"]));
    assert_eq!(report["window"], "7d");
    assert!(report["projects"].as_array().unwrap().is_empty());
}

#[test]
fn sessions_json_lists_only_the_named_projects_sessions() {
    let home = tempfile::tempdir().unwrap();
    write_home(home.path());
    let report = json_of(&run(
        home.path(),
        &["sessions", "--project", "/workspace/demo", "--json"],
    ));

    assert_eq!(report["schema_version"], toktop::JSON_SCHEMA_VERSION);
    assert_eq!(report["project"], "/workspace/demo");
    let sessions = report["sessions"].as_array().unwrap();
    let ids: Vec<&str> = sessions
        .iter()
        .map(|s| s["session"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["s-2", "s-1"]);
    assert_eq!(sessions[0]["harness"], "claude-code");
    assert_eq!(sessions[0]["totals"]["input"], 100);
    assert!(sessions[0]["cost_usd"].as_f64().unwrap() > 0.0);
    assert_eq!(sessions[0]["last_activity"], "2020-01-01T00:00:00Z");
}

#[test]
fn sessions_unknown_project_is_not_found_with_exit_code_1() {
    let home = tempfile::tempdir().unwrap();
    write_home(home.path());
    for extra in [&[][..], &["--json"][..]] {
        let mut args = vec!["sessions", "--project", "nope"];
        args.extend(extra);
        let output = run(home.path(), &args);
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("not found"), "stderr: {stderr}");
    }
}

#[test]
fn text_tables_list_rows_and_warnings() {
    let home = tempfile::tempdir().unwrap();
    write_home(home.path());
    let projects = run(home.path(), &["projects"]);
    let text = String::from_utf8(projects.stdout).unwrap();
    assert!(
        text.contains("/workspace/demo") && text.contains("/workspace/other"),
        "{text}"
    );
    assert!(text.contains("1 malformed"), "{text}");
    let sessions = run(home.path(), &["sessions", "--project", "/workspace/other"]);
    let text = String::from_utf8(sessions.stdout).unwrap();
    assert!(text.contains("s-3") && !text.contains("s-1"), "{text}");
}

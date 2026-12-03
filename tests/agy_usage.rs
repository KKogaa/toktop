use std::fs;
use std::path::Path;
use std::process::Command;

use toktop::cli::summary;
use toktop::sources::{self, agy, Harness, Roots, Status};
use toktop::usage::total_by_model;

fn fixture_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agy");
    let dst = home.path().join(".gemini");
    fs::create_dir_all(&dst).unwrap();
    copy_dir(&src, &dst);
    home
}

fn copy_dir(src: &Path, dst: &Path) {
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

fn write_transcript(brain_root: &Path, conv: &str, contents: &[u8]) {
    let logs = brain_root.join(conv).join(".system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    fs::write(logs.join("transcript.jsonl"), contents).unwrap();
}

#[test]
fn totals_are_summed_per_model_across_acp_and_cli() {
    let home = fixture_home();
    let roots = agy::roots(home.path());
    let collected = agy::collect_all(&roots);
    let totals = total_by_model(&collected.events);

    let pro = totals.get("gemini-3-pro").unwrap();
    assert_eq!(
        (pro.input, pro.output, pro.cache_read, pro.cache_write),
        (150, 50, 300, 0)
    );
    let flash = totals.get("gemini-3-flash").unwrap();
    assert_eq!(
        (
            flash.input,
            flash.output,
            flash.cache_read,
            flash.cache_write
        ),
        (20, 5, 50, 0)
    );
    assert_eq!(totals.len(), 2);
}

#[test]
fn events_carry_harness_session_unattributed_project_and_timestamp() {
    let home = fixture_home();
    let collected = agy::collect_all(&agy::roots(home.path()));
    assert_eq!(collected.events.len(), 3);

    let acp_pro = collected
        .events
        .iter()
        .find(|e| e.session == "conv-acp-1" && e.model == "gemini-3-pro")
        .unwrap();
    assert_eq!(acp_pro.harness, Harness::Agy);
    assert_eq!(acp_pro.project, "unattributed");
    assert_eq!(acp_pro.timestamp, "2026-11-01T10:00:01Z");
    assert_eq!(acp_pro.cache_write, 0);

    let cli_pro = collected
        .events
        .iter()
        .find(|e| e.session == "conv-cli-1")
        .unwrap();
    assert_eq!(cli_pro.harness, Harness::Agy);
    assert_eq!(cli_pro.project, "unattributed");
    assert_eq!(cli_pro.timestamp, "2026-11-01T11:00:01Z");
    assert_eq!(cli_pro.input, 50);
    assert_eq!(cli_pro.output, 10);
    assert_eq!(cli_pro.cache_read, 100);
    assert_eq!(cli_pro.cache_write, 0);
}

#[test]
fn malformed_and_incomplete_lines_are_skipped_with_warnings() {
    let home = fixture_home();
    let collected = agy::collect_all(&agy::roots(home.path()));
    assert_eq!(collected.warnings, 2);
    assert_eq!(collected.events.len(), 3);
}

#[test]
fn validation_handles_other_types_and_missing_fields() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("brain");
    fs::create_dir_all(&root).unwrap();

    let cases = [
        (
            serde_json::json!({"type":"USER_INPUT","model":123,"input_tokens":"bad","content":["hi"]}),
            0,
            0,
        ),
        (
            serde_json::json!({"type":"SYSTEM_MESSAGE","output_tokens":null}),
            0,
            0,
        ),
        (
            serde_json::json!({"type":"GENERIC","cache_read_tokens":{"nested":true}}),
            0,
            0,
        ),
        (
            serde_json::json!({"type":"PLANNER_RESPONSE","output_tokens":5,"cache_read_tokens":1,"model":"m"}),
            1,
            0,
        ),
        (
            serde_json::json!({"type":"PLANNER_RESPONSE","input_tokens":5,"cache_read_tokens":1,"model":"m"}),
            1,
            0,
        ),
        (
            serde_json::json!({"type":"PLANNER_RESPONSE","input_tokens":5,"output_tokens":1,"model":"m"}),
            1,
            0,
        ),
        (
            serde_json::json!({"type":"PLANNER_RESPONSE","input_tokens":5,"output_tokens":1,"cache_read_tokens":0}),
            1,
            0,
        ),
        (
            serde_json::json!({"type":"PLANNER_RESPONSE","model":"","input_tokens":5,"output_tokens":1,"cache_read_tokens":0}),
            1,
            0,
        ),
        (
            serde_json::json!({"type":"PLANNER_RESPONSE","model":"m","input_tokens":-1,"output_tokens":1,"cache_read_tokens":0}),
            1,
            0,
        ),
        (
            serde_json::json!({"type":"PLANNER_RESPONSE","model":"m","input_tokens":"5","output_tokens":1,"cache_read_tokens":0}),
            1,
            0,
        ),
        (serde_json::json!({"type":123}), 1, 0),
        (serde_json::json!([1, 2, 3]), 1, 0),
        (
            serde_json::json!({"type":"PLANNER_RESPONSE","model":"m","input_tokens":0,"output_tokens":0,"cache_read_tokens":0}),
            0,
            1,
        ),
    ];

    for (line, warnings, events) in cases {
        write_transcript(&root, "conv-1", line.to_string().as_bytes());
        let collected = agy::collect(&root);
        assert_eq!(collected.warnings, warnings, "{line}");
        assert_eq!(collected.events.len(), events, "{line}");
    }
}

#[test]
fn invalid_utf8_line_does_not_discard_other_events() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("brain");
    let contents = b"\xff\n{\"type\":\"PLANNER_RESPONSE\",\"created_at\":\"2026-11-01T00:00:00Z\",\"model\":\"test-model\",\"input_tokens\":12,\"output_tokens\":3,\"cache_read_tokens\":4}\n";
    write_transcript(&root, "conv-utf8", contents);

    let collected = agy::collect(&root);
    assert_eq!(collected.warnings, 1);
    assert_eq!(collected.events.len(), 1);
    assert_eq!(collected.events[0].input, 12);
    assert_eq!(collected.events[0].output, 3);
    assert_eq!(collected.events[0].cache_read, 4);
}

#[test]
fn whitespace_only_lines_are_ignored() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("brain");
    write_transcript(&root, "conv-ws", b" \t\r\n\n\t  ");

    let collected = agy::collect(&root);
    assert_eq!(collected.warnings, 0);
    assert!(collected.events.is_empty());
}

#[test]
fn unreadable_brain_root_is_reported() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("brain");
    fs::write(&root, b"not a directory").unwrap();

    let collected = agy::collect(&root);
    assert_eq!(collected.warnings, 1);
    assert!(collected.events.is_empty());
}

#[test]
fn conversation_without_transcript_is_skipped_without_warning() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("brain");
    fs::create_dir_all(root.join("conv-empty")).unwrap();
    fs::create_dir_all(root.join("conv-no-file/.system_generated/logs")).unwrap();

    let collected = agy::collect(&root);
    assert_eq!(collected.warnings, 0);
    assert!(collected.events.is_empty());
}

#[test]
fn traversal_ignores_symlinks_at_every_level() {
    use std::os::unix::fs::symlink;

    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("brain");
    let outside = home.path().join("outside");
    let outside_logs = outside.join(".system_generated/logs");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&outside_logs).unwrap();

    let valid = serde_json::json!({
        "type": "PLANNER_RESPONSE",
        "model": "test-model",
        "input_tokens": 10,
        "output_tokens": 5,
        "cache_read_tokens": 2
    })
    .to_string();
    fs::write(outside_logs.join("transcript.jsonl"), &valid).unwrap();

    symlink(&root, root.join("conv-cycle")).unwrap();
    symlink(&outside, root.join("conv-external")).unwrap();

    let conv_sys_link = root.join("conv-sys-link");
    fs::create_dir_all(&conv_sys_link).unwrap();
    symlink(
        outside.join(".system_generated"),
        conv_sys_link.join(".system_generated"),
    )
    .unwrap();

    let conv_logs_link = root.join("conv-logs-link/.system_generated");
    fs::create_dir_all(&conv_logs_link).unwrap();
    symlink(&outside_logs, conv_logs_link.join("logs")).unwrap();

    let conv_file_link = root.join("conv-file-link/.system_generated/logs");
    fs::create_dir_all(&conv_file_link).unwrap();
    symlink(
        outside_logs.join("transcript.jsonl"),
        conv_file_link.join("transcript.jsonl"),
    )
    .unwrap();

    let collected = agy::collect(&root);
    assert!(collected.events.is_empty());
    assert_eq!(collected.warnings, 0);
}

#[test]
fn traversal_order_is_deterministic() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("brain");
    for conv in ["z-conv", "a-conv", "m-conv"] {
        let line = serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "model": "test-model",
            "input_tokens": 1,
            "output_tokens": 1,
            "cache_read_tokens": 0
        })
        .to_string();
        write_transcript(&root, conv, line.as_bytes());
    }

    let collected = agy::collect(&root);
    let sessions: Vec<&str> = collected
        .events
        .iter()
        .map(|e| e.session.as_str())
        .collect();
    assert_eq!(sessions, vec!["a-conv", "m-conv", "z-conv"]);
}

#[test]
fn detection_does_not_read_transcripts_but_summary_does() {
    let home = fixture_home();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let detected = sources::detect(&roots);
    let agy_detected = detected
        .iter()
        .find(|source| source.harness == Harness::Agy)
        .unwrap();
    assert_eq!(agy_detected.status, Status::Found);
    assert_eq!(agy_detected.paths.len(), 2);
    assert!(agy_detected.usage.is_empty());
    assert_eq!(agy_detected.warnings, 0);

    let report = summary(&roots);
    let agy_summary = report
        .harnesses
        .iter()
        .find(|source| source.harness == Harness::Agy)
        .unwrap();
    assert_eq!(agy_summary.status, Status::Found);
    assert_eq!(agy_summary.usage.len(), 2);
    assert_eq!(agy_summary.warnings, 2);
}

#[test]
fn cli_summary_reports_agy_totals_and_warnings_in_text_and_json() {
    let home = fixture_home();
    let output = Command::new(env!("CARGO_BIN_EXE_toktop"))
        .env("HOME", home.path())
        .arg("summary")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("agy          found"));
    let pro: Vec<&str> = text
        .lines()
        .find(|l| l.trim_start().starts_with("gemini-3-pro "))
        .unwrap()
        .split_whitespace()
        .collect();
    // model, input, output, cache-r, cache-w, cache %, ...; agy has no cache-write field.
    assert_eq!(pro[1..6], ["150", "50", "300", "n/a", "66.7%"], "{text}");
    assert!(text.contains("gemini-3-flash"));
    assert!(text.contains("2 malformed or unreadable input warnings"));

    let output = Command::new(env!("CARGO_BIN_EXE_toktop"))
        .env("HOME", home.path())
        .args(["summary", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["schema_version"], 1);
    let agy_json = json["harnesses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["harness"] == "agy")
        .unwrap();
    assert_eq!(agy_json["status"], "found");
    assert_eq!(agy_json["warnings"], 2);
    assert_eq!(agy_json["usage"][0]["model"], "gemini-3-flash");
    assert_eq!(agy_json["usage"][0]["input"], 20);
    assert_eq!(agy_json["usage"][0]["output"], 5);
    assert_eq!(agy_json["usage"][0]["cache_read"], 50);
    assert_eq!(agy_json["usage"][0]["cache_write"], 0);
    assert_eq!(agy_json["usage"][1]["model"], "gemini-3-pro");
    assert_eq!(agy_json["usage"][1]["input"], 150);
    assert_eq!(agy_json["usage"][1]["output"], 50);
    assert_eq!(agy_json["usage"][1]["cache_read"], 300);
    assert_eq!(agy_json["usage"][1]["cache_write"], 0);
}

#[test]
fn missing_agy_dirs_shows_not_found() {
    let home = tempfile::tempdir().unwrap();
    let report = summary(&Roots {
        home: home.path().to_path_buf(),
    });
    let agy_status = report
        .harnesses
        .iter()
        .find(|s| s.harness == Harness::Agy)
        .unwrap();
    assert_eq!(agy_status.status, Status::NotFound);
    assert!(agy_status.usage.is_empty());
    assert_eq!(agy_status.warnings, 0);

    let output = Command::new(env!("CARGO_BIN_EXE_toktop"))
        .env("HOME", home.path())
        .arg("summary")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("agy          not found"));
}

#[test]
fn explicit_workspace_headers_and_cwd_attribute_agy_session() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("brain");

    let active_ws = format!(
        "{}\n{}\n{}\n",
        serde_json::json!({
            "type": "USER_INPUT",
            "content": "Active Workspaces:\n- /workspace/toktop\n"
        }),
        serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-11-01T10:00:01Z",
            "model": "gemini-3-pro",
            "input_tokens": 100,
            "output_tokens": 20,
            "cache_read_tokens": 50
        }),
        serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-11-01T10:00:05Z",
            "model": "gemini-3-pro",
            "input_tokens": 40,
            "output_tokens": 10,
            "cache_read_tokens": 10
        }),
    );
    write_transcript(&root, "conv-active-ws", active_ws.as_bytes());

    let cwd_header = format!(
        "{}\n{}\n",
        serde_json::json!({
            "type": "SYSTEM_MESSAGE",
            "content": "Command Working Directory: /workspace/other/\n"
        }),
        serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-11-01T11:00:01Z",
            "model": "gemini-3-flash",
            "input_tokens": 10,
            "output_tokens": 5,
            "cache_read_tokens": 0
        }),
    );
    write_transcript(&root, "conv-cwd-header", cwd_header.as_bytes());

    let direct_cwd = format!(
        "{}\n",
        serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "cwd": "/workspace/direct",
            "created_at": "2026-11-01T12:00:01Z",
            "model": "gemini-3-pro",
            "input_tokens": 15,
            "output_tokens": 3,
            "cache_read_tokens": 0
        }),
    );
    write_transcript(&root, "conv-direct-cwd", direct_cwd.as_bytes());

    let collected = agy::collect(&root);
    assert_eq!(collected.warnings, 0);
    assert_eq!(collected.events.len(), 4);

    let active_projects: Vec<&str> = collected
        .events
        .iter()
        .filter(|e| e.session == "conv-active-ws")
        .map(|e| e.project.as_str())
        .collect();
    assert_eq!(
        active_projects,
        vec!["/workspace/toktop", "/workspace/toktop"]
    );

    let other = collected
        .events
        .iter()
        .find(|e| e.session == "conv-cwd-header")
        .unwrap();
    assert_eq!(other.project, "/workspace/other");

    let direct = collected
        .events
        .iter()
        .find(|e| e.session == "conv-direct-cwd")
        .unwrap();
    assert_eq!(direct.project, "/workspace/direct");
}

#[test]
fn tool_calls_and_file_uris_resolve_git_roots_worktrees_and_common_ancestors() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("brain");

    let repo_dir = home.path().join("my-repo");
    fs::create_dir_all(repo_dir.join(".git")).unwrap();
    fs::create_dir_all(repo_dir.join("src")).unwrap();
    let repo_file = repo_dir.join("src/main.rs");
    fs::write(&repo_file, "fn main() {}\n").unwrap();

    let quoted_path = format!("\"{}\"", repo_file.display());
    let tool_call_transcript = format!(
        "{}\n{}\n",
        serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-11-01T10:00:01Z",
            "model": "gemini-3-pro",
            "input_tokens": 50,
            "output_tokens": 10,
            "cache_read_tokens": 20
        }),
        serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-11-01T10:00:02Z",
            "model": "gemini-3-pro",
            "input_tokens": 60,
            "output_tokens": 15,
            "cache_read_tokens": 30,
            "tool_calls": [
                {
                    "name": "read_file",
                    "args": { "Path": quoted_path }
                }
            ]
        }),
    );
    write_transcript(&root, "conv-git-repo", tool_call_transcript.as_bytes());

    let wt_dir = home.path().join("wt-repo");
    fs::create_dir_all(wt_dir.join("docs")).unwrap();
    fs::write(
        wt_dir.join(".git"),
        "gitdir: /synthetic/.git/worktrees/wt\n",
    )
    .unwrap();
    let wt_doc = wt_dir.join("docs/brief.md");
    fs::write(&wt_doc, "# brief\n").unwrap();

    let uri_transcript = format!(
        "{}\n",
        serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-11-01T10:05:00Z",
            "model": "gemini-3-pro",
            "input_tokens": 30,
            "output_tokens": 5,
            "cache_read_tokens": 10,
            "content": format!("See [brief.md](file://{}#L1-L5).", wt_doc.display())
        }),
    );
    write_transcript(&root, "conv-git-wt", uri_transcript.as_bytes());

    let deleted_ao_wt = format!(
        "{}\n",
        serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-11-01T10:10:00Z",
            "model": "gemini-3-pro",
            "input_tokens": 25,
            "output_tokens": 5,
            "cache_read_tokens": 0,
            "tool_calls": [
                {
                    "name": "read_file",
                    "args": { "Path": "\"/home/tester/.ao/data/worktrees/toktop/toktop-52/src/tui/projects.rs\"" }
                }
            ]
        }),
    );
    write_transcript(&root, "conv-ao-wt", deleted_ao_wt.as_bytes());

    let common_ancestor_transcript = format!(
        "{}\n",
        serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-11-01T10:15:00Z",
            "model": "gemini-3-pro",
            "input_tokens": 20,
            "output_tokens": 4,
            "cache_read_tokens": 0,
            "tool_calls": [
                { "name": "read_file", "args": { "Path": "/work/demo/src/lib.rs" } },
                { "name": "read_file", "args": { "Path": "/work/demo/Cargo.toml" } }
            ]
        }),
    );
    write_transcript(
        &root,
        "conv-common-ancestor",
        common_ancestor_transcript.as_bytes(),
    );

    let collected = agy::collect(&root);
    assert_eq!(collected.warnings, 0);

    let repo_projects: Vec<&str> = collected
        .events
        .iter()
        .filter(|e| e.session == "conv-git-repo")
        .map(|e| e.project.as_str())
        .collect();
    let expected_repo = repo_dir.to_str().unwrap();
    assert_eq!(repo_projects, vec![expected_repo, expected_repo]);

    let wt_event = collected
        .events
        .iter()
        .find(|e| e.session == "conv-git-wt")
        .unwrap();
    assert_eq!(wt_event.project, wt_dir.to_str().unwrap());

    let ao_wt_event = collected
        .events
        .iter()
        .find(|e| e.session == "conv-ao-wt")
        .unwrap();
    assert_eq!(
        ao_wt_event.project,
        "/home/tester/.ao/data/worktrees/toktop/toktop-52"
    );

    let common_event = collected
        .events
        .iter()
        .find(|e| e.session == "conv-common-ancestor")
        .unwrap();
    assert_eq!(common_event.project, "/work/demo");
}

#[test]
fn internal_and_temp_paths_only_fall_back_to_unattributed() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("brain");

    let transcript = format!(
        "{}\n",
        serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-11-01T10:00:01Z",
            "model": "gemini-3-pro",
            "input_tokens": 80,
            "output_tokens": 10,
            "cache_read_tokens": 40,
            "content": "Read file:///home/tester/.gemini/antigravity-acp/brain/conv-1/notes.md",
            "tool_calls": [
                { "name": "read_file", "args": { "Path": "\"/home/tester/.aiglobal/fleet-models.json\"" } },
                { "name": "read_file", "args": { "Path": "\"/home/tester/.ao/data/artifacts/toktop-1/out.md\"" } },
                { "name": "read_file", "args": { "Path": "\"/tmp/scratch.txt\"" } }
            ]
        }),
    );
    write_transcript(&root, "conv-internal-only", transcript.as_bytes());

    let collected = agy::collect(&root);
    assert_eq!(collected.warnings, 0);
    assert_eq!(collected.events.len(), 1);
    assert_eq!(collected.events[0].project, "unattributed");
}

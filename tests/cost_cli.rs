#[path = "common/toktop_bin.rs"]
mod toktop_bin;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Output;

use rusqlite::Connection;
use serde_json::{json, Value};
use toktop::cost::{canonicalize_path, cost_at, write_table, DEFAULT_WINDOW};
use toktop::pricing::Prices;
use toktop::sources::Roots;
use toktop::usage::{parse_timestamp_ms, Window};

fn claude_line(
    id: &str,
    model: &str,
    session: &str,
    cwd: Option<&str>,
    timestamp: &str,
    input: u64,
    output: u64,
) -> String {
    let mut obj = json!({
        "type": "assistant",
        "timestamp": timestamp,
        "sessionId": session,
        "requestId": format!("req-{id}"),
        "message": {
            "id": format!("msg-{id}"),
            "model": model,
            "usage": {
                "input_tokens": input,
                "output_tokens": output,
                "cache_read_input_tokens": 0,
                "cache_creation_input_tokens": 0
            }
        }
    });
    if let Some(dir) = cwd {
        obj["cwd"] = json!(dir);
    }
    obj.to_string()
}

fn write_opencode_db(
    home: &Path,
    sessions: &[(&str, &str, Option<&str>)],
    messages: &[(&str, Value)],
) {
    let db_dir = home.join(".local/share/opencode");
    fs::create_dir_all(&db_dir).unwrap();
    let conn = Connection::open(db_dir.join("opencode.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT, parent_id TEXT);
         CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, data TEXT);",
    )
    .unwrap();
    for (id, directory, parent_id) in sessions {
        conn.execute(
            "INSERT INTO session (id, directory, parent_id) VALUES (?1, ?2, ?3)",
            rusqlite::params![id, directory, parent_id],
        )
        .unwrap();
    }
    for (idx, (session_id, data)) in messages.iter().enumerate() {
        conn.execute(
            "INSERT INTO message (id, session_id, data) VALUES (?1, ?2, ?3)",
            rusqlite::params![format!("msg-{idx}"), session_id, data.to_string()],
        )
        .unwrap();
    }
}

fn write_agy_conversation(home: &Path, variant: &str, conv_id: &str, lines: &[Value]) {
    let logs_dir = home
        .join(".gemini")
        .join(variant)
        .join("brain")
        .join(conv_id)
        .join(".system_generated/logs");
    fs::create_dir_all(&logs_dir).unwrap();
    let content = lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(logs_dir.join("transcript.jsonl"), format!("{content}\n")).unwrap();
}

fn write_agy_summaries_db(home: &Path, variant: &str, rows: &[(&str, &str, &str, &str)]) {
    let base = home.join(".gemini").join(variant);
    fs::create_dir_all(&base).unwrap();
    let conn = Connection::open(base.join("conversation_summaries.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE conversation_summaries (
            conversation_id TEXT PRIMARY KEY,
            workspace_uris TEXT,
            agent_name TEXT,
            parent_conversation_id TEXT
        );",
    )
    .unwrap();
    for (conv_id, uris, agent_name, parent_id) in rows {
        conn.execute(
            "INSERT INTO conversation_summaries (conversation_id, workspace_uris, agent_name, parent_conversation_id)
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![conv_id, uris, agent_name, parent_id],
        )
        .unwrap();
    }
}

fn run_cli(home: &Path, args: &[&str]) -> Output {
    toktop_bin::toktop()
        .args(args)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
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
fn cwd_grouping_subagent_split_and_priced_aliases_across_harnesses() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let now = parse_timestamp_ms("2026-12-12T12:00:00Z").unwrap();

    let claude_dir = home.path().join(".claude/projects/-workspace-alpha");
    fs::create_dir_all(claude_dir.join("sess-1/subagents")).unwrap();
    fs::write(
        claude_dir.join("sess-1.jsonl"),
        format!(
            "{}\n{}\n{}\n",
            claude_line(
                "1",
                "claude-sonnet-5-5",
                "sess-1",
                Some("/workspace/alpha"),
                "2026-12-12T10:00:00Z",
                1_000_000,
                0,
            ),
            claude_line(
                "2",
                "claude-sonnet-5-5",
                "sess-2",
                Some("/workspace/alpha"),
                "2026-12-12T11:00:00Z",
                500_000,
                100_000,
            ),
            claude_line(
                "3",
                "claude-sonnet-5-5",
                "sess-no-cwd",
                None,
                "2026-12-12T11:30:00Z",
                999,
                0,
            ),
        ),
    )
    .unwrap();
    fs::write(
        claude_dir.join("sess-1/subagents/agent-rev1.meta.json"),
        r#"{"agentType":"reviewer","description":"Review PR"}"#,
    )
    .unwrap();
    fs::write(
        claude_dir.join("sess-1/subagents/agent-rev1.jsonl"),
        format!(
            "{}\n",
            claude_line(
                "4",
                "claude-sonnet-5-5",
                "sess-1",
                Some("/workspace/alpha"),
                "2026-12-12T10:30:00Z",
                200_000,
                50_000,
            ),
        ),
    )
    .unwrap();

    let created_main = parse_timestamp_ms("2026-12-12T09:00:00Z").unwrap();
    let created_sub = parse_timestamp_ms("2026-12-12T09:30:00Z").unwrap();
    write_opencode_db(
        home.path(),
        &[
            ("oc-main", "/workspace/alpha", None),
            ("oc-sub", "/workspace/alpha", Some("oc-main")),
        ],
        &[
            (
                "oc-main",
                json!({
                    "role": "assistant",
                    "modelID": "glm-5.4",
                    "providerID": "zai-coding-plan",
                    "agent": "build",
                    "time": { "created": created_main },
                    "tokens": { "input": 1000, "output": 200, "reasoning": 50, "cache": { "read": 300, "write": 0 } }
                }),
            ),
            (
                "oc-sub",
                json!({
                    "role": "assistant",
                    "modelID": "glm-5.3-flash",
                    "providerID": "zai-coding-plan",
                    "agent": "review-verifier",
                    "path": { "cwd": "/workspace/alpha" },
                    "time": { "created": created_sub },
                    "tokens": { "input": 400, "output": 100, "reasoning": 0, "cache": { "read": 50, "write": 0 } }
                }),
            ),
        ],
    );

    write_agy_conversation(
        home.path(),
        "antigravity-acp",
        "conv-main",
        &[json!({
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-12T08:00:00Z",
            "model": "gemini-4-neon-high",
            "input_tokens": 500,
            "output_tokens": 100,
            "cache_read_tokens": 200
        })],
    );
    write_agy_conversation(
        home.path(),
        "antigravity-acp",
        "conv-sub",
        &[json!({
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-12T08:15:00Z",
            "model": "claude-opus-5-5-medium",
            "input_tokens": 1_000_000,
            "output_tokens": 0,
            "cache_read_tokens": 0
        })],
    );
    write_agy_conversation(
        home.path(),
        "antigravity-acp",
        "conv-unattributed",
        &[json!({
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-12T08:20:00Z",
            "model": "gemini-4-neon-high",
            "input_tokens": 999,
            "output_tokens": 10,
            "cache_read_tokens": 0
        })],
    );
    write_agy_summaries_db(
        home.path(),
        "antigravity-acp",
        &[
            ("conv-main", r#"["file:///workspace/alpha"]"#, "", ""),
            (
                "conv-sub",
                r#"["file:///workspace/alpha"]"#,
                "Explore",
                "conv-main",
            ),
        ],
    );

    let cold = cost_at(&roots, None, &[], &Prices::builtin(), now);
    let warm = cost_at(&roots, None, &[], &Prices::builtin(), now);
    assert_eq!(cold.window, DEFAULT_WINDOW);
    assert_eq!(cold.generated_at, "2026-12-12T12:00:00Z");
    assert_eq!(cold.entries, warm.entries);

    let json_val = serde_json::to_value(&cold).unwrap();
    assert_eq!(json_val["schema_version"], toktop::JSON_SCHEMA_VERSION);
    assert_eq!(json_val["window"], "30d");
    let entries = json_val["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 6);

    let claude_main = entries
        .iter()
        .find(|e| e["harness"] == "claude-code" && e["subagent"].is_null())
        .unwrap();
    assert_eq!(claude_main["cwd"], "/workspace/alpha");
    assert_eq!(claude_main["sessions"], 2);
    assert_eq!(claude_main["first_at"], "2026-12-12T10:00:00Z");
    assert_eq!(claude_main["last_at"], "2026-12-12T11:00:00Z");
    assert_eq!(claude_main["input"], 1_500_000);
    assert_eq!(claude_main["output"], 100_000);
    assert!((claude_main["cost_usd"].as_f64().unwrap() - 4.0).abs() < 1e-9);

    let claude_rev = entries
        .iter()
        .find(|e| e["harness"] == "claude-code" && e["subagent"] == "reviewer")
        .unwrap();
    assert_eq!(claude_rev["sessions"], 1);
    assert_eq!(claude_rev["input"], 200_000);
    assert!((claude_rev["cost_usd"].as_f64().unwrap() - 0.9).abs() < 1e-9);

    let oc_main = entries
        .iter()
        .find(|e| e["harness"] == "opencode" && e["subagent"].is_null())
        .unwrap();
    assert_eq!(oc_main["model"], "zai-coding-plan/glm-5.4");
    assert_eq!(oc_main["output"], 250);
    assert!(
        (oc_main["cost_usd"].as_f64().unwrap() - 0.002578).abs() < 1e-12,
        "{:?}",
        oc_main["cost_usd"]
    );

    let oc_sub = entries
        .iter()
        .find(|e| e["harness"] == "opencode" && e["subagent"] == "review-verifier")
        .unwrap();
    assert_eq!(oc_sub["model"], "zai-coding-plan/glm-5.3-flash");
    assert!((oc_sub["cost_usd"].as_f64().unwrap() - 0.0001115).abs() < 1e-12);

    let agy_main = entries
        .iter()
        .find(|e| e["harness"] == "agy" && e["subagent"].is_null())
        .unwrap();
    assert_eq!(agy_main["model"], "gemini-4-neon-high");
    assert!((agy_main["cost_usd"].as_f64().unwrap() - 0.00303).abs() < 1e-12);

    let agy_sub = entries
        .iter()
        .find(|e| e["harness"] == "agy" && e["subagent"] == "Explore")
        .unwrap();
    assert_eq!(agy_sub["model"], "claude-opus-5-5-medium");
    assert!((agy_sub["cost_usd"].as_f64().unwrap() - 4.0).abs() < 1e-9);
}

#[test]
fn canonicalizes_symlinks_and_matches_subfolders_without_prefix_leak() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let real_root = temp.path().join("real");
    let target_dir = real_root.join("a/b");
    let subfolder = target_dir.join("packages/web");
    let sibling_dir = real_root.join("a/bc");
    fs::create_dir_all(&subfolder).unwrap();
    fs::create_dir_all(&sibling_dir).unwrap();

    let symlink_root = temp.path().join("link");
    symlink(&real_root, &symlink_root).unwrap();

    let canonical_target = fs::canonicalize(&target_dir).unwrap();
    let canonical_deleted = canonical_target.parent().unwrap().join("deleted-wt");
    let symlink_target = symlink_root.join("a/b");
    let symlink_sub = symlink_root.join("a/b/packages/web");
    let symlink_deleted = symlink_root.join("a/deleted-wt");

    assert_eq!(canonicalize_path(&symlink_deleted), canonical_deleted);

    let claude_dir = home.join(".claude/projects/work");
    fs::create_dir_all(&claude_dir).unwrap();
    fs::write(
        claude_dir.join("s.jsonl"),
        format!(
            "{}\n{}\n{}\n{}\n",
            claude_line(
                "1",
                "claude-sonnet-5-5",
                "s-root",
                Some(symlink_target.to_str().unwrap()),
                "2026-12-12T10:00:00Z",
                100,
                10,
            ),
            claude_line(
                "2",
                "claude-sonnet-5-5",
                "s-sub",
                Some(symlink_sub.to_str().unwrap()),
                "2026-12-12T11:00:00Z",
                200,
                20,
            ),
            claude_line(
                "3",
                "claude-sonnet-5-5",
                "s-sibling",
                Some(sibling_dir.to_str().unwrap()),
                "2026-12-12T11:00:00Z",
                9_000,
                900,
            ),
            claude_line(
                "4",
                "claude-sonnet-5-5",
                "s-deleted",
                Some(symlink_deleted.to_str().unwrap()),
                "2026-12-12T11:30:00Z",
                50,
                5,
            ),
        ),
    )
    .unwrap();

    let roots = Roots { home };
    let now = parse_timestamp_ms("2026-12-12T12:00:00Z").unwrap();

    let filtered = cost_at(
        &roots,
        Some(Window::D30),
        &[symlink_target.clone()],
        &Prices::builtin(),
        now,
    );
    assert_eq!(filtered.entries.len(), 1);
    let entry = &filtered.entries[0];
    assert_eq!(entry.cwd, canonical_target.to_string_lossy());
    assert_eq!(entry.sessions, 2);
    assert_eq!(entry.input, 300);
    assert_eq!(entry.output, 30);

    let deleted_filter = cost_at(
        &roots,
        Some(Window::D30),
        &[symlink_deleted],
        &Prices::builtin(),
        now,
    );
    assert_eq!(deleted_filter.entries.len(), 1);
    assert_eq!(
        deleted_filter.entries[0].cwd,
        canonical_deleted.to_string_lossy()
    );
    assert_eq!(deleted_filter.entries[0].input, 50);

    let nested = cost_at(
        &roots,
        Some(Window::D30),
        &[real_root.join("a"), target_dir.clone()],
        &Prices::builtin(),
        now,
    );
    assert_eq!(nested.entries.len(), 2);
    let in_b = nested
        .entries
        .iter()
        .find(|e| e.cwd == canonical_target.to_string_lossy())
        .unwrap();
    assert_eq!(in_b.input, 300);
    let in_a = nested
        .entries
        .iter()
        .find(|e| {
            e.cwd
                == fs::canonicalize(real_root.join("a"))
                    .unwrap()
                    .to_string_lossy()
        })
        .unwrap();
    assert_eq!(in_a.input, 9_050);
}

#[test]
fn window_filtering_defaults_to_30d_and_honors_explicit_windows() {
    let home = tempfile::tempdir().unwrap();
    let claude_dir = home.path().join(".claude/projects/win");
    fs::create_dir_all(&claude_dir).unwrap();
    fs::write(
        claude_dir.join("w.jsonl"),
        format!(
            "{}\n{}\n{}\n",
            claude_line(
                "recent",
                "claude-sonnet-5-5",
                "s-1",
                Some("/workspace/win"),
                "2026-12-12T10:00:00Z",
                100,
                0,
            ),
            claude_line(
                "week",
                "claude-sonnet-5-5",
                "s-2",
                Some("/workspace/win"),
                "2026-12-01T10:00:00Z",
                200,
                0,
            ),
            claude_line(
                "old",
                "claude-sonnet-5-5",
                "s-3",
                Some("/workspace/win"),
                "2026-10-01T10:00:00Z",
                400,
                0,
            ),
        ),
    )
    .unwrap();

    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let now = parse_timestamp_ms("2026-12-12T12:00:00Z").unwrap();

    let h5 = cost_at(&roots, Some(Window::H5), &[], &Prices::builtin(), now);
    assert_eq!(h5.entries.len(), 1);
    assert_eq!(h5.entries[0].input, 100);

    let default_30d = cost_at(&roots, None, &[], &Prices::builtin(), now);
    assert_eq!(default_30d.window, Window::D30);
    assert_eq!(default_30d.entries.len(), 1);
    assert_eq!(default_30d.entries[0].input, 300);

    let all = cost_at(&roots, Some(Window::All), &[], &Prices::builtin(), now);
    assert_eq!(all.entries.len(), 1);
    assert_eq!(all.entries[0].input, 700);
}

#[test]
fn cli_cost_json_table_and_pricing_override() {
    let home = tempfile::tempdir().unwrap();
    let claude_dir = home.path().join(".claude/projects/cli");
    fs::create_dir_all(&claude_dir).unwrap();
    fs::write(
        claude_dir.join("c.jsonl"),
        format!(
            "{}\n{}\n",
            claude_line(
                "1",
                "claude-sonnet-5-5",
                "s-1",
                Some("/workspace/one"),
                "2026-12-12T10:00:00Z",
                1_000_000,
                0,
            ),
            claude_line(
                "2",
                "custom-unpriced-model",
                "s-2",
                Some("/workspace/two"),
                "2026-12-12T10:00:00Z",
                500_000,
                0,
            ),
        ),
    )
    .unwrap();

    let report = json_of(&run_cli(
        home.path(),
        &["cost", "--json", "--window", "all"],
    ));
    assert_eq!(report["schema_version"], toktop::JSON_SCHEMA_VERSION);
    assert_eq!(report["window"], "all");
    assert!(report["generated_at"].as_str().unwrap().ends_with('Z'));
    let entries = report["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["cwd"], "/workspace/one");
    assert!((entries[0]["cost_usd"].as_f64().unwrap() - 2.0).abs() < 1e-9);
    assert_eq!(entries[1]["cwd"], "/workspace/two");
    assert!(entries[1]["cost_usd"].is_null());

    let table_out = run_cli(home.path(), &["cost", "--window", "all"]);
    assert!(table_out.status.success());
    let table = String::from_utf8(table_out.stdout).unwrap();
    assert!(table.contains("/workspace/one"), "{table}");
    assert!(table.contains("/workspace/two"), "{table}");
    assert!(table.contains("claude-sonnet-5-5"), "{table}");
    assert!(table.contains("custom-unpriced-model"), "{table}");
    assert!(table.contains("$2.00"), "{table}");
    assert!(table.contains("n/a"), "{table}");
    assert!(table.contains("total (all)"), "{table}");
    assert!(
        table
            .contains("note: API-equivalent estimate excludes models with no known price: custom-unpriced-model"),
        "{table}"
    );

    let cfg_dir = home.path().join(".config/toktop");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("pricing.toml"),
        "[[price]]\nmodel = \"custom-unpriced-*\"\ninput = 4.0\noutput = 8.0\ncache_read = 0.4\ncache_write = 5.0\n",
    )
    .unwrap();

    let overridden = json_of(&run_cli(
        home.path(),
        &[
            "cost",
            "--json",
            "--window",
            "all",
            "--cwd",
            "/workspace/two",
        ],
    ));
    let entries = overridden["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert!((entries[0]["cost_usd"].as_f64().unwrap() - 2.0).abs() < 1e-9);
}

#[test]
fn empty_table_reports_no_usage() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let report = cost_at(
        &roots,
        Some(Window::H24),
        &[PathBuf::from("/no/such/worktree")],
        &Prices::builtin(),
        parse_timestamp_ms("2026-12-12T12:00:00Z").unwrap(),
    );
    assert!(report.entries.is_empty());
    let mut buf = Vec::new();
    write_table(&mut buf, &report).unwrap();
    assert_eq!(String::from_utf8(buf).unwrap(), "no usage in window 24h\n");
}

#[test]
fn fallbacks_without_session_table_summaries_db_or_valid_meta_json() {
    let home = tempfile::tempdir().unwrap();
    let now = parse_timestamp_ms("2026-12-12T12:00:00Z").unwrap();

    let claude_sub = home.path().join(".claude/projects/p/s-1/subagents");
    fs::create_dir_all(&claude_sub).unwrap();
    fs::write(claude_sub.join("agent-bad.meta.json"), "{not valid json").unwrap();
    fs::write(
        claude_sub.join("agent-bad.jsonl"),
        format!(
            "{}\n{}\n",
            claude_line(
                "bad-meta",
                "claude-sonnet-5-5",
                "s-1",
                Some("/workspace/fallback"),
                "2026-12-12T10:00:00Z",
                100,
                50,
            ),
            claude_line(
                "relative-cwd",
                "claude-sonnet-5-5",
                "s-rel",
                Some("relative/dir"),
                "2026-12-12T10:01:00Z",
                999,
                999,
            )
        ),
    )
    .unwrap();

    let oc_dir = home.path().join(".local/share/opencode");
    fs::create_dir_all(&oc_dir).unwrap();
    let conn = Connection::open(oc_dir.join("opencode.db")).unwrap();
    conn.execute_batch("CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, data TEXT);")
        .unwrap();
    let created = parse_timestamp_ms("2026-12-12T10:05:00Z").unwrap();
    conn.execute(
        "INSERT INTO message (id, session_id, data) VALUES (?1, ?2, ?3)",
        rusqlite::params![
            "m1",
            "oc-1",
            json!({
                "role": "assistant",
                "modelID": "glm-5.4",
                "providerID": "zai-coding-plan",
                "path": { "cwd": "/workspace/fallback" },
                "time": { "created": created },
                "tokens": { "input": 200, "output": 20, "reasoning": 0, "cache": { "read": 0, "write": 0 } }
            })
            .to_string()
        ],
    )
    .unwrap();

    write_agy_conversation(
        home.path(),
        "antigravity-cli",
        "conv-fallback",
        &[
            json!({
                "type": "USER_INPUT",
                "cwd": "/workspace/fallback"
            }),
            json!({
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-12-12T10:10:00Z",
                "model": "claude-sonnet-5-5",
                "input_tokens": 300,
                "output_tokens": 30,
                "cache_read_tokens": 0
            }),
        ],
    );

    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let unfiltered = cost_at(&roots, Some(Window::D30), &[], &Prices::builtin(), now);
    assert_eq!(unfiltered.entries.len(), 3);
    assert!(unfiltered
        .entries
        .iter()
        .all(|e| e.cwd == "/workspace/fallback"));

    let report = cost_at(
        &roots,
        Some(Window::D30),
        &[PathBuf::from("/workspace/fallback")],
        &Prices::builtin(),
        now,
    );
    assert_eq!(report.entries.len(), 3);
    assert!(report
        .entries
        .iter()
        .all(|e| e.cwd == "/workspace/fallback"));
    assert!(report.entries.iter().all(|e| e.subagent.is_none()));
}

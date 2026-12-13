use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use rusqlite::Connection;
use toktop::cache::{cache_path, resolve_cache_path, CACHE_VERSION};
use toktop::settings::Settings;
use toktop::sources::{self, claude, Harness, Roots};
use toktop::tui::refresh::LiveCache;
use toktop::usage::UsageTotals;

const TS: &str = "2025-12-31T22:00:00.000Z";

fn claude_line(msg_id: &str, req_id: &str, input: u64, output: u64) -> String {
    serde_json::json!({
        "type": "assistant",
        "timestamp": TS,
        "cwd": "/workspace/demo",
        "sessionId": "sess-1",
        "requestId": req_id,
        "message": {
            "id": msg_id,
            "model": "claude-opus-5-5",
            "usage": {
                "input_tokens": input,
                "output_tokens": output,
                "cache_read_input_tokens": 10,
                "cache_creation_input_tokens": 5
            }
        }
    })
    .to_string()
        + "\n"
}

fn agy_line(model: &str, input: u64, output: u64) -> String {
    serde_json::json!({
        "type": "PLANNER_RESPONSE",
        "created_at": TS,
        "model": model,
        "input_tokens": input,
        "output_tokens": output,
        "cache_read_tokens": 20
    })
    .to_string()
        + "\n"
}

fn create_opencode_db(home: &Path, wal_mode: bool) -> std::path::PathBuf {
    let dir = home.join(".local/share/opencode");
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("opencode.db");
    let conn = Connection::open(&db_path).unwrap();
    if wal_mode {
        conn.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
    }
    conn.execute_batch(
        "CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, data TEXT NOT NULL);",
    )
    .unwrap();
    insert_opencode_message(&conn, "m-1", "s-1", 100, 25);
    db_path
}

fn insert_opencode_message(conn: &Connection, id: &str, session: &str, input: u64, output: u64) {
    let data = serde_json::json!({
        "role": "assistant",
        "modelID": "glm-5",
        "providerID": "zai-coding-plan",
        "path": { "cwd": "/workspace/demo" },
        "time": { "created": 1_767_218_400_000_i64 },
        "tokens": {
            "input": input,
            "output": output,
            "reasoning": 0,
            "cache": { "read": 5, "write": 2 }
        }
    })
    .to_string();
    conn.execute(
        "INSERT INTO message (id, session_id, data) VALUES (?1, ?2, ?3)",
        rusqlite::params![id, session, data],
    )
    .unwrap();
}

fn totals_for(collected: &[sources::CollectedSource], harness: Harness) -> UsageTotals {
    let mut totals = UsageTotals::default();
    if let Some(src) = collected.iter().find(|s| s.harness == harness) {
        for event in &src.events {
            totals.add_event(event);
        }
    }
    totals
}

#[test]
fn warm_cache_skips_reparsing_all_harnesses() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };

    let claude_dir = home.path().join(".claude/projects/demo");
    fs::create_dir_all(&claude_dir).unwrap();
    let c_line = claude_line("msg-1", "req-1", 500, 50);
    fs::write(claude_dir.join("s1.jsonl"), &c_line).unwrap();

    let agy_dir = home
        .path()
        .join(".gemini/antigravity-cli/brain/conv-1/.system_generated/logs");
    fs::create_dir_all(&agy_dir).unwrap();
    let a_line = agy_line("gemini-4-neon-medium", 300, 40);
    fs::write(agy_dir.join("transcript.jsonl"), &a_line).unwrap();

    create_opencode_db(home.path(), true);

    let (cold, cold_stats) = sources::collect_with_stats(&roots);
    assert!(!cold_stats.rebuilt);
    assert_eq!(cold_stats.files_reparsed, 2);
    assert_eq!(cold_stats.files_reused, 0);
    assert!(!cold_stats.db_reused);
    assert_eq!(
        cold_stats.bytes_parsed,
        (c_line.len() + a_line.len()) as u64
    );
    assert!(cache_path(&roots).exists());

    let (warm, warm_stats) = sources::collect_with_stats(&roots);
    assert!(!warm_stats.rebuilt);
    assert_eq!(warm_stats.files_reused, 2);
    assert_eq!(warm_stats.files_incremental, 0);
    assert_eq!(warm_stats.files_reparsed, 0);
    assert_eq!(warm_stats.bytes_parsed, 0);
    assert!(warm_stats.db_reused);

    for harness in Harness::ALL {
        assert_eq!(totals_for(&warm, harness), totals_for(&cold, harness));
    }
}

#[test]
fn appended_claude_lines_parse_only_new_bytes_and_preserve_dedup() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let claude_dir = home.path().join(".claude/projects/demo");
    fs::create_dir_all(&claude_dir).unwrap();
    let transcript = claude_dir.join("s1.jsonl");

    let initial = claude_line("msg-1", "req-1", 100, 20);
    fs::write(&transcript, &initial).unwrap();

    let (first, first_stats) = sources::collect_with_stats(&roots);
    assert_eq!(first_stats.files_reparsed, 1);
    assert_eq!(first_stats.bytes_parsed, initial.len() as u64);
    assert_eq!(totals_for(&first, Harness::ClaudeCode).input, 100);

    // Append a duplicate content-block line for (msg-1, req-1) plus a genuinely new request.
    let dup_line = claude_line("msg-1", "req-1", 100, 20);
    let new_line = claude_line("msg-2", "req-2", 250, 40);
    let appended = format!("{dup_line}{new_line}");
    {
        let mut file = OpenOptions::new().append(true).open(&transcript).unwrap();
        file.write_all(appended.as_bytes()).unwrap();
    }

    let (second, second_stats) = sources::collect_with_stats(&roots);
    assert_eq!(second_stats.files_incremental, 1);
    assert_eq!(second_stats.files_reparsed, 0);
    assert_eq!(second_stats.files_reused, 0);
    assert_eq!(second_stats.bytes_parsed, appended.len() as u64);

    let totals = totals_for(&second, Harness::ClaudeCode);
    assert_eq!(totals.input, 350);
    assert_eq!(totals.output, 60);

    // Must match a fresh uncached scan identically.
    let uncached = claude::collect(&home.path().join(".claude/projects"));
    let mut uncached_totals = UsageTotals::default();
    for event in &uncached.events {
        uncached_totals.add_event(event);
    }
    assert_eq!(totals, uncached_totals);
}

#[test]
fn changed_claude_subagent_metadata_reparses_cached_transcript() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let transcript = home
        .path()
        .join(".claude/projects/demo/sess-1/subagents/agent-1.jsonl");
    fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    fs::write(&transcript, claude_line("msg-1", "req-1", 100, 20)).unwrap();
    let sidecar = transcript.with_extension("meta.json");
    fs::write(&sidecar, r#"{"agentType":"reviewer"}"#).unwrap();

    let (first, first_stats) = sources::collect_with_stats(&roots);
    assert_eq!(first_stats.files_reparsed, 1);
    let first_claude = first
        .iter()
        .find(|source| source.harness == Harness::ClaudeCode)
        .unwrap();
    assert_eq!(first_claude.events[0].subagent.as_deref(), Some("reviewer"));

    fs::write(&sidecar, r#"{"agentType":"reviewer-two"}"#).unwrap();
    let (second, second_stats) = sources::collect_with_stats(&roots);
    assert_eq!(second_stats.files_reparsed, 1);
    assert_eq!(second_stats.files_reused, 0);
    let second_claude = second
        .iter()
        .find(|source| source.harness == Harness::ClaudeCode)
        .unwrap();
    assert_eq!(
        second_claude.events[0].subagent.as_deref(),
        Some("reviewer-two")
    );
}

#[test]
fn claude_cross_file_dedup_survives_cache_and_file_deletion() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let claude_dir = home.path().join(".claude/projects/demo");
    fs::create_dir_all(&claude_dir).unwrap();
    let file_a = claude_dir.join("a.jsonl");
    let file_b = claude_dir.join("b.jsonl");

    fs::write(&file_a, claude_line("msg-shared", "req-shared", 100, 10)).unwrap();
    fs::write(
        &file_b,
        format!(
            "{}{}",
            claude_line("msg-shared", "req-shared", 100, 10),
            claude_line("msg-b", "req-b", 200, 20)
        ),
    )
    .unwrap();

    let (first, _) = sources::collect_with_stats(&roots);
    assert_eq!(totals_for(&first, Harness::ClaudeCode).input, 300);

    let (warm, warm_stats) = sources::collect_with_stats(&roots);
    assert_eq!(warm_stats.files_reused, 2);
    assert_eq!(totals_for(&warm, Harness::ClaudeCode).input, 300);

    // Deleting a.jsonl must keep b.jsonl's copy of (msg-shared, req-shared).
    fs::remove_file(&file_a).unwrap();
    let (after_delete, del_stats) = sources::collect_with_stats(&roots);
    assert_eq!(del_stats.files_reused, 1);
    assert_eq!(totals_for(&after_delete, Harness::ClaudeCode).input, 300);
}

#[test]
fn appended_agy_lines_parse_only_new_bytes() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let agy_dir = home
        .path()
        .join(".gemini/antigravity-acp/brain/conv-1/.system_generated/logs");
    fs::create_dir_all(&agy_dir).unwrap();
    let transcript = agy_dir.join("transcript.jsonl");

    let initial = agy_line("gemini-4-neon-medium", 120, 30);
    fs::write(&transcript, &initial).unwrap();

    let (first, first_stats) = sources::collect_with_stats(&roots);
    assert_eq!(first_stats.bytes_parsed, initial.len() as u64);
    assert_eq!(totals_for(&first, Harness::Agy).input, 120);

    let appended = agy_line("gemini-4-neon-medium", 80, 15);
    {
        let mut file = OpenOptions::new().append(true).open(&transcript).unwrap();
        file.write_all(appended.as_bytes()).unwrap();
    }

    let (second, second_stats) = sources::collect_with_stats(&roots);
    assert_eq!(second_stats.files_incremental, 1);
    assert_eq!(second_stats.files_reparsed, 0);
    assert_eq!(second_stats.bytes_parsed, appended.len() as u64);
    assert_eq!(totals_for(&second, Harness::Agy).input, 200);
    assert_eq!(totals_for(&second, Harness::Agy).output, 45);
}

#[test]
fn appended_agy_workspace_backfills_previously_unattributed_events() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let agy_dir = home
        .path()
        .join(".gemini/antigravity-acp/brain/conv-1/.system_generated/logs");
    fs::create_dir_all(&agy_dir).unwrap();
    let transcript = agy_dir.join("transcript.jsonl");

    let initial = agy_line("gemini-4-neon-medium", 120, 30);
    fs::write(&transcript, &initial).unwrap();

    let (first, _) = sources::collect_with_stats(&roots);
    let first_agy = first.iter().find(|s| s.harness == Harness::Agy).unwrap();
    assert_eq!(first_agy.events.len(), 1);
    assert_eq!(first_agy.events[0].project, "unattributed");

    let with_workspace = serde_json::json!({
        "type": "PLANNER_RESPONSE",
        "created_at": TS,
        "model": "gemini-4-neon-medium",
        "input_tokens": 80,
        "output_tokens": 15,
        "cache_read_tokens": 20,
        "tool_calls": [
            { "name": "read_file", "args": { "Path": "\"/work/demo/Cargo.toml\"" } }
        ]
    })
    .to_string()
        + "\n";
    {
        let mut file = OpenOptions::new().append(true).open(&transcript).unwrap();
        file.write_all(with_workspace.as_bytes()).unwrap();
    }

    let (second, second_stats) = sources::collect_with_stats(&roots);
    assert_eq!(second_stats.files_incremental, 1);
    assert_eq!(second_stats.bytes_parsed, with_workspace.len() as u64);
    let second_agy = second.iter().find(|s| s.harness == Harness::Agy).unwrap();
    let projects: Vec<&str> = second_agy
        .events
        .iter()
        .map(|e| e.project.as_str())
        .collect();
    assert_eq!(projects, vec!["/work/demo", "/work/demo"]);

    let third_line = agy_line("gemini-4-neon-medium", 50, 10);
    {
        let mut file = OpenOptions::new().append(true).open(&transcript).unwrap();
        file.write_all(third_line.as_bytes()).unwrap();
    }

    let (third, third_stats) = sources::collect_with_stats(&roots);
    assert_eq!(third_stats.files_incremental, 1);
    assert_eq!(third_stats.bytes_parsed, third_line.len() as u64);
    let third_agy = third.iter().find(|s| s.harness == Harness::Agy).unwrap();
    let projects: Vec<&str> = third_agy
        .events
        .iter()
        .map(|e| e.project.as_str())
        .collect();
    assert_eq!(projects, vec!["/work/demo", "/work/demo", "/work/demo"]);
}

#[test]
fn truncated_file_triggers_full_reparse() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let claude_dir = home.path().join(".claude/projects/demo");
    fs::create_dir_all(&claude_dir).unwrap();
    let transcript = claude_dir.join("s1.jsonl");

    let two_lines = format!(
        "{}{}",
        claude_line("msg-1", "req-1", 100, 10),
        claude_line("msg-2", "req-2", 200, 20)
    );
    fs::write(&transcript, &two_lines).unwrap();
    let (first, _) = sources::collect_with_stats(&roots);
    assert_eq!(totals_for(&first, Harness::ClaudeCode).input, 300);

    // Truncate to a single line.
    let one_line = claude_line("msg-3", "req-3", 50, 5);
    fs::write(&transcript, &one_line).unwrap();

    let (second, stats) = sources::collect_with_stats(&roots);
    assert_eq!(stats.files_reparsed, 1);
    assert_eq!(stats.files_incremental, 0);
    assert_eq!(stats.bytes_parsed, one_line.len() as u64);
    assert_eq!(totals_for(&second, Harness::ClaudeCode).input, 50);
}

#[test]
fn opencode_sqlite_detects_new_rows_in_rollback_and_wal_modes() {
    for wal_mode in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let roots = Roots {
            home: home.path().to_path_buf(),
        };
        let db_path = create_opencode_db(home.path(), wal_mode);

        let (first, first_stats) = sources::collect_with_stats(&roots);
        assert!(!first_stats.db_reused);
        assert_eq!(totals_for(&first, Harness::Opencode).input, 100);

        let (warm, warm_stats) = sources::collect_with_stats(&roots);
        assert!(warm_stats.db_reused, "wal_mode={wal_mode}");
        assert_eq!(totals_for(&warm, Harness::Opencode).input, 100);

        // Insert a second row immediately (same filesystem mtime tick and page count).
        let conn = Connection::open(&db_path).unwrap();
        insert_opencode_message(&conn, "m-2", "s-1", 250, 35);
        drop(conn);

        let (updated, updated_stats) = sources::collect_with_stats(&roots);
        assert!(
            !updated_stats.db_reused,
            "new SQLite row must invalidate cache (wal_mode={wal_mode})"
        );
        assert_eq!(totals_for(&updated, Harness::Opencode).input, 350);

        let (warm_again, warm_again_stats) = sources::collect_with_stats(&roots);
        assert!(warm_again_stats.db_reused, "wal_mode={wal_mode}");
        assert_eq!(totals_for(&warm_again, Harness::Opencode).input, 350);
    }
}

#[test]
fn corrupt_cache_rebuilds_and_reports_correctly() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let claude_dir = home.path().join(".claude/projects/demo");
    fs::create_dir_all(&claude_dir).unwrap();
    fs::write(
        claude_dir.join("s1.jsonl"),
        claude_line("msg-1", "req-1", 400, 40),
    )
    .unwrap();

    let path = cache_path(&roots);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"{corrupt json!!!").unwrap();

    let (rebuilt, rebuilt_stats) = sources::collect_with_stats(&roots);
    assert!(rebuilt_stats.rebuilt);
    assert_eq!(rebuilt_stats.files_reparsed, 1);
    assert_eq!(totals_for(&rebuilt, Harness::ClaudeCode).input, 400);

    // Subsequent run uses the freshly rebuilt cache cleanly.
    let (warm, warm_stats) = sources::collect_with_stats(&roots);
    assert!(!warm_stats.rebuilt);
    assert_eq!(warm_stats.files_reused, 1);
    assert_eq!(warm_stats.bytes_parsed, 0);
    assert_eq!(totals_for(&warm, Harness::ClaudeCode).input, 400);
}

#[test]
fn older_version_cache_rebuilds_and_reports_correctly() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let agy_dir = home
        .path()
        .join(".gemini/antigravity-cli/brain/conv-1/.system_generated/logs");
    fs::create_dir_all(&agy_dir).unwrap();
    fs::write(
        agy_dir.join("transcript.jsonl"),
        agy_line("gemini-4-neon-medium", 750, 75),
    )
    .unwrap();

    let path = cache_path(&roots);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let old_cache = serde_json::json!({
        "version": CACHE_VERSION - 1,
        "claude_files": {},
        "agy_files": {},
        "opencode_dbs": {},
        "opencode_legacy_files": {}
    });
    fs::write(&path, old_cache.to_string()).unwrap();

    let (rebuilt, rebuilt_stats) = sources::collect_with_stats(&roots);
    assert!(rebuilt_stats.rebuilt);
    assert_eq!(rebuilt_stats.files_reparsed, 1);
    assert_eq!(totals_for(&rebuilt, Harness::Agy).input, 750);

    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["version"], CACHE_VERSION);

    let (warm, warm_stats) = sources::collect_with_stats(&roots);
    assert!(!warm_stats.rebuilt);
    assert_eq!(warm_stats.files_reused, 1);
    assert_eq!(warm_stats.bytes_parsed, 0);
    assert_eq!(totals_for(&warm, Harness::Agy).input, 750);
}

#[test]
fn opencode_legacy_json_reuses_unchanged_and_reparses_modified() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let msg_dir = home
        .path()
        .join(".local/share/opencode/storage/message/s-1");
    fs::create_dir_all(&msg_dir).unwrap();
    let msg_file = msg_dir.join("m-1.json");
    let make_msg = |input: u64| {
        serde_json::json!({
            "role": "assistant",
            "modelID": "glm-5",
            "providerID": "zai-coding-plan",
            "path": { "cwd": "/workspace/demo" },
            "time": { "created": 1_767_218_400_000_i64 },
            "tokens": {
                "input": input,
                "output": 20,
                "reasoning": 0,
                "cache": { "read": 5, "write": 2 }
            }
        })
        .to_string()
    };
    fs::write(&msg_file, make_msg(150)).unwrap();

    let (cold, cold_stats) = sources::collect_with_stats(&roots);
    assert_eq!(cold_stats.files_reparsed, 1);
    assert_eq!(totals_for(&cold, Harness::Opencode).input, 150);

    let (warm, warm_stats) = sources::collect_with_stats(&roots);
    assert_eq!(warm_stats.files_reused, 1);
    assert_eq!(warm_stats.bytes_parsed, 0);
    assert_eq!(totals_for(&warm, Harness::Opencode).input, 150);

    fs::write(&msg_file, make_msg(2750)).unwrap();
    let (updated, updated_stats) = sources::collect_with_stats(&roots);
    assert_eq!(updated_stats.files_reparsed, 1);
    assert_eq!(totals_for(&updated, Harness::Opencode).input, 2750);
}

#[test]
fn tui_refresh_rebuilds_corrupt_cache_and_warms_subsequent_runs() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let claude_dir = home.path().join(".claude/projects/demo");
    fs::create_dir_all(&claude_dir).unwrap();
    fs::write(
        claude_dir.join("s1.jsonl"),
        claude_line("msg-1", "req-1", 600, 60),
    )
    .unwrap();

    let path = cache_path(&roots);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"corrupt-tui-cache").unwrap();

    let refreshes = toktop::tui::refresh::collect_all(&roots);
    let claude = refreshes
        .into_iter()
        .find(|r| r.harness == Harness::ClaudeCode)
        .unwrap()
        .result
        .unwrap();
    assert_eq!(claude.events.len(), 1);
    assert_eq!(claude.events[0].input, 600);

    // TUI refresh must have rebuilt a valid cache file that subsequent runs reuse cleanly.
    let (warm, warm_stats) = sources::collect_with_stats(&roots);
    assert!(!warm_stats.rebuilt);
    assert_eq!(warm_stats.files_reused, 1);
    assert_eq!(warm_stats.bytes_parsed, 0);
    assert_eq!(totals_for(&warm, Harness::ClaudeCode).input, 600);
}

#[test]
fn dashboard_refreshes_write_the_cache_once_and_parse_only_appended_bytes() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let claude_dir = home.path().join(".claude/projects/demo");
    fs::create_dir_all(&claude_dir).unwrap();
    let transcript = claude_dir.join("s1.jsonl");
    let first = claude_line("msg-0", "req-0", 100, 10);
    fs::write(&transcript, &first).unwrap();

    let save_every = Settings::bundled().cache_save_interval;
    let mut live = LiveCache::open(roots.clone(), save_every);
    let start = Instant::now();
    let (_, cold) = live.refresh(start);
    assert_eq!(cold.bytes_parsed, first.len() as u64);

    for tick in 1..=10u64 {
        let line = claude_line(&format!("msg-{tick}"), &format!("req-{tick}"), 100, 10);
        append(&transcript, &line);
        let (_, stats) = live.refresh(start + Duration::from_secs(2 * tick));
        assert_eq!(stats.bytes_parsed, line.len() as u64);
        assert_eq!(stats.files_reparsed, 0);
    }
    assert_eq!(live.writes(), 1);

    let (_, stats) = live.refresh(start + save_every);
    assert_eq!(stats.bytes_parsed, 0);
    assert_eq!(live.writes(), 2);

    append(&transcript, &claude_line("msg-11", "req-11", 100, 10));
    live.refresh(start + save_every + Duration::from_secs(2));
    live.flush();
    assert_eq!(live.writes(), 3);
    let (saved, saved_stats) = sources::collect_with_stats(&roots);
    assert_eq!(saved_stats.bytes_parsed, 0);
    assert_eq!(totals_for(&saved, Harness::ClaudeCode).input, 1_200);
}

#[test]
fn a_half_written_line_is_read_once_it_is_complete_without_a_full_reparse() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let claude_dir = home.path().join(".claude/projects/demo");
    let agy_dir = home
        .path()
        .join(".gemini/antigravity-cli/brain/conv-1/.system_generated/logs");
    fs::create_dir_all(&claude_dir).unwrap();
    fs::create_dir_all(&agy_dir).unwrap();
    let claude = claude_dir.join("s1.jsonl");
    let agy = agy_dir.join("transcript.jsonl");
    let next_claude = claude_line("msg-2", "req-2", 200, 20);
    let next_agy = agy_line("gemini-4-neon-medium", 400, 40);
    let (claude_head, claude_tail) = next_claude.split_at(next_claude.len() / 2);
    let (agy_head, agy_tail) = next_agy.split_at(next_agy.len() / 2);

    fs::write(&claude, claude_line("msg-1", "req-1", 100, 10)).unwrap();
    fs::write(&agy, agy_line("gemini-4-neon-medium", 300, 30)).unwrap();
    sources::collect_with_stats(&roots);
    append(&claude, claude_head);
    append(&agy, agy_head);
    sources::collect_with_stats(&roots);

    append(&claude, claude_tail);
    append(&agy, agy_tail);
    let (done, stats) = sources::collect_with_stats(&roots);
    assert_eq!(stats.files_reparsed, 0);
    assert_eq!(stats.files_incremental, 2);
    assert_eq!(
        stats.bytes_parsed,
        (next_claude.len() + next_agy.len()) as u64
    );
    assert_eq!(totals_for(&done, Harness::ClaudeCode).input, 300);
    assert_eq!(totals_for(&done, Harness::Agy).input, 700);
    assert!(done.iter().all(|source| source.warnings == 0));
}

fn append(path: &Path, text: &str) {
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(text.as_bytes()).unwrap();
}

#[test]
fn resolve_cache_path_respects_xdg_cache_home_and_falls_back() {
    let roots = Roots {
        home: "/home/tester".into(),
    };
    assert_eq!(
        resolve_cache_path(&roots, Some("/var/tmp/xdg-cache".into())),
        Path::new("/var/tmp/xdg-cache/toktop/usage-cache.json")
    );
    assert_eq!(
        resolve_cache_path(&roots, None),
        Path::new("/home/tester/.cache/toktop/usage-cache.json")
    );
    assert_eq!(
        resolve_cache_path(&roots, Some("".into())),
        Path::new("/home/tester/.cache/toktop/usage-cache.json")
    );
}

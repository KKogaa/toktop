use std::fs;
use std::path::Path;
use std::process::Command;

use rusqlite::Connection;
use toktop::cli::summary;
use toktop::sources::{self, opencode, Harness, Roots, Status};
use toktop::usage::total_by_model;

fn opencode_dir(home: &Path) -> std::path::PathBuf {
    home.join(".local/share/opencode")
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

fn legacy_fixture_home() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/opencode");
    let dst = opencode_dir(home.path());
    fs::create_dir_all(&dst).unwrap();
    copy_dir(&src, &dst);
    home
}

fn create_sample_db(db_path: &Path) {
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE message (
            id TEXT PRIMARY KEY,
            session_id TEXT,
            data TEXT NOT NULL
        );",
    )
    .unwrap();

    let rows = [
        (
            "msg-1",
            "ses-1",
            serde_json::json!({
                "role": "assistant",
                "sessionID": "ses-1",
                "providerID": "zai-coding-plan",
                "modelID": "glm-4.5",
                "path": { "cwd": "/workspace/alpha" },
                "time": { "created": 1793527200000_i64 },
                "tokens": {
                    "input": 100,
                    "output": 40,
                    "reasoning": 10,
                    "cache": { "read": 200, "write": 25 }
                }
            })
            .to_string(),
        ),
        (
            "msg-2",
            "ses-1",
            serde_json::json!({
                "role": "user",
                "sessionID": "ses-1",
                "time": { "created": 1793527190000_i64 },
                "tokens": "not-an-object"
            })
            .to_string(),
        ),
        (
            "msg-3",
            "ses-1",
            serde_json::json!({
                "role": "assistant",
                "sessionID": "ses-1",
                "providerID": "zai-coding-plan",
                "modelID": "glm-4.5",
                "time": { "created": 1793527260000_i64 },
                "tokens": {
                    "input": 0,
                    "output": 0,
                    "reasoning": 0,
                    "cache": { "read": 0, "write": 0 }
                }
            })
            .to_string(),
        ),
        (
            "msg-4",
            "ses-2",
            serde_json::json!({
                "role": "assistant",
                "providerID": "anthropic",
                "modelID": "anthropic/claude-sonnet-4",
                "path": { "cwd": "/workspace/beta" },
                "time": { "created": 1793530800000_i64 },
                "tokens": {
                    "input": 50,
                    "output": 15,
                    "reasoning": 5,
                    "cache": { "read": 80, "write": 10 }
                }
            })
            .to_string(),
        ),
        ("msg-5", "ses-2", "{not valid json".to_string()),
    ];

    for (id, session_id, data) in rows {
        conn.execute(
            "INSERT INTO message (id, session_id, data) VALUES (?1, ?2, ?3)",
            (id, session_id, data),
        )
        .unwrap();
    }
}

#[test]
fn sqlite_and_legacy_json_produce_identical_totals_and_metadata() {
    let db_home = tempfile::tempdir().unwrap();
    let db_path = opencode_dir(db_home.path()).join("opencode.db");
    create_sample_db(&db_path);

    let db_collected = opencode::collect_db(&db_path);
    assert!(db_collected.unsupported_schema.is_none());
    assert_eq!(db_collected.warnings, 1);
    assert_eq!(db_collected.events.len(), 2);

    let legacy_home = legacy_fixture_home();
    let legacy_dir = opencode_dir(legacy_home.path()).join("storage/message");
    let legacy_collected = opencode::collect_legacy(&legacy_dir);
    assert!(legacy_collected.unsupported_schema.is_none());
    assert_eq!(legacy_collected.warnings, 1);
    assert_eq!(legacy_collected.events.len(), 2);

    let db_totals = total_by_model(&db_collected.events);
    let legacy_totals = total_by_model(&legacy_collected.events);
    assert_eq!(db_totals, legacy_totals);

    let glm = db_totals.get("zai-coding-plan/glm-4.5").unwrap();
    assert_eq!(
        (glm.input, glm.output, glm.cache_read, glm.cache_write),
        (100, 50, 200, 25)
    );
    let claude = db_totals.get("anthropic/claude-sonnet-4").unwrap();
    assert_eq!(
        (
            claude.input,
            claude.output,
            claude.cache_read,
            claude.cache_write
        ),
        (50, 20, 80, 10)
    );

    let alpha = db_collected
        .events
        .iter()
        .find(|e| e.model == "zai-coding-plan/glm-4.5")
        .unwrap();
    assert_eq!(alpha.harness, Harness::Opencode);
    assert_eq!(alpha.project, "/workspace/alpha");
    assert_eq!(alpha.session, "ses-1");
    assert_eq!(alpha.timestamp, "2026-11-01T10:00:00Z");

    let beta = db_collected
        .events
        .iter()
        .find(|e| e.model == "anthropic/claude-sonnet-4")
        .unwrap();
    assert_eq!(beta.harness, Harness::Opencode);
    assert_eq!(beta.project, "/workspace/beta");
    assert_eq!(beta.session, "ses-2");
    assert_eq!(beta.timestamp, "2026-11-01T11:00:00Z");
}

#[test]
fn db_takes_precedence_over_legacy_storage_to_avoid_double_counting() {
    let home = legacy_fixture_home();
    let db_path = opencode_dir(home.path()).join("opencode.db");
    create_sample_db(&db_path);

    let report = summary(&Roots {
        home: home.path().to_path_buf(),
    });
    let oc = report
        .harnesses
        .iter()
        .find(|h| h.harness == Harness::Opencode)
        .unwrap();
    assert_eq!(oc.status, Status::Found);
    assert_eq!(oc.usage.len(), 2);
    let glm = oc
        .usage
        .iter()
        .find(|u| u.model == "zai-coding-plan/glm-4.5")
        .unwrap();
    assert_eq!(glm.input, 100);
    assert_eq!(glm.output, 50);
    assert_eq!(oc.warnings, 1);
}

#[test]
fn wal_db_with_active_writer_reads_cleanly_without_blocking() {
    let home = tempfile::tempdir().unwrap();
    let db_path = opencode_dir(home.path()).join("opencode.db");
    create_sample_db(&db_path);

    let writer = Connection::open(&db_path).unwrap();
    writer.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
    writer.execute_batch("BEGIN IMMEDIATE;").unwrap();
    writer
        .execute(
            "INSERT INTO message (id, session_id, data) VALUES (?1, ?2, ?3)",
            (
                "msg-uncommitted",
                "ses-3",
                serde_json::json!({
                    "role": "assistant",
                    "modelID": "uncommitted-model",
                    "tokens": { "input": 999, "output": 1 }
                })
                .to_string(),
            ),
        )
        .unwrap();

    let collected = opencode::collect_db(&db_path);
    assert!(collected.unsupported_schema.is_none());
    assert_eq!(collected.events.len(), 2);
    assert!(collected
        .events
        .iter()
        .all(|e| e.model != "uncommitted-model"));

    writer.execute_batch("ROLLBACK;").unwrap();
}

#[test]
fn exclusively_locked_db_degrades_gracefully_without_crashing() {
    let home = tempfile::tempdir().unwrap();
    let db_path = opencode_dir(home.path()).join("opencode.db");
    create_sample_db(&db_path);

    let locker = Connection::open(&db_path).unwrap();
    locker.execute_batch("BEGIN EXCLUSIVE;").unwrap();

    let collected = opencode::collect_db(&db_path);
    assert!(collected.unsupported_schema.is_none());
    assert!(collected.events.is_empty());
    assert_eq!(collected.warnings, 1);

    locker.execute_batch("ROLLBACK;").unwrap();
}

#[test]
fn unknown_sqlite_schema_reports_unsupported_schema_with_hint() {
    let home = tempfile::tempdir().unwrap();
    let db_path = opencode_dir(home.path()).join("opencode.db");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch("CREATE TABLE future_events (id INTEGER PRIMARY KEY, payload TEXT);")
            .unwrap();
    }

    let report = summary(&Roots {
        home: home.path().to_path_buf(),
    });
    let oc = report
        .harnesses
        .iter()
        .find(|h| h.harness == Harness::Opencode)
        .unwrap();
    assert_eq!(oc.status, Status::UnsupportedSchema);
    assert!(oc.usage.is_empty());
    assert!(oc.hint.as_deref().is_some_and(|h| h.contains("message")));

    let output = Command::new(env!("CARGO_BIN_EXE_toktop"))
        .env("HOME", home.path())
        .arg("summary")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("opencode     unsupported schema"));
    assert!(text.contains("hint:"));

    let output = Command::new(env!("CARGO_BIN_EXE_toktop"))
        .env("HOME", home.path())
        .args(["summary", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let oc_json = json["harnesses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["harness"] == "opencode")
        .unwrap();
    assert_eq!(oc_json["status"], "unsupported_schema");
    assert!(oc_json["hint"].as_str().is_some_and(|h| !h.is_empty()));
}

#[test]
fn message_table_without_data_column_reports_unsupported_schema() {
    let home = tempfile::tempdir().unwrap();
    let db_path = opencode_dir(home.path()).join("opencode.db");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch("CREATE TABLE message (id TEXT PRIMARY KEY, body TEXT);")
            .unwrap();
    }

    let collected = opencode::collect_db(&db_path);
    assert!(collected.unsupported_schema.is_some());
    assert!(collected.events.is_empty());
    assert_eq!(collected.warnings, 0);
}

#[test]
fn legacy_traversal_ignores_symlinks() {
    use std::os::unix::fs::symlink;

    let home = tempfile::tempdir().unwrap();
    let legacy_dir = opencode_dir(home.path()).join("storage/message");
    let outside = home.path().join("outside");
    fs::create_dir_all(&legacy_dir).unwrap();
    fs::create_dir_all(&outside).unwrap();

    let valid = serde_json::json!({
        "role": "assistant",
        "modelID": "glm-4.5",
        "tokens": { "input": 10, "output": 5 }
    })
    .to_string();
    fs::write(outside.join("msg.json"), &valid).unwrap();

    symlink(&legacy_dir, legacy_dir.join("cycle")).unwrap();
    symlink(&outside, legacy_dir.join("external-dir")).unwrap();
    symlink(outside.join("msg.json"), legacy_dir.join("linked.json")).unwrap();

    let collected = opencode::collect_legacy(&legacy_dir);
    assert!(collected.events.is_empty());
    assert_eq!(collected.warnings, 0);
}

#[test]
fn detection_is_existence_only_and_missing_opencode_shows_not_found() {
    let home = tempfile::tempdir().unwrap();
    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let report = summary(&roots);
    let oc = report
        .harnesses
        .iter()
        .find(|h| h.harness == Harness::Opencode)
        .unwrap();
    assert_eq!(oc.status, Status::NotFound);
    assert!(oc.hint.is_none());

    let json = serde_json::to_value(&report).unwrap();
    let oc_json = json["harnesses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["harness"] == "opencode")
        .unwrap();
    assert!(oc_json.get("hint").is_none());

    let db_path = opencode_dir(home.path()).join("opencode.db");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch("CREATE TABLE unrelated (id INT);")
            .unwrap();
    }
    let detected = sources::detect(&roots);
    let oc_detected = detected
        .iter()
        .find(|h| h.harness == Harness::Opencode)
        .unwrap();
    assert_eq!(oc_detected.status, Status::Found);
    assert!(oc_detected.usage.is_empty());
    assert!(oc_detected.hint.is_none());
}

#[test]
fn cli_summary_reports_opencode_db_totals_in_text_and_json() {
    let home = tempfile::tempdir().unwrap();
    let db_path = opencode_dir(home.path()).join("opencode.db");
    create_sample_db(&db_path);

    let output = Command::new(env!("CARGO_BIN_EXE_toktop"))
        .env("HOME", home.path())
        .arg("summary")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("opencode     found"));
    assert!(text.contains("zai-coding-plan/glm-4.5"));
    assert!(text.contains("anthropic/claude-sonnet-4"));
    assert!(text.contains("1 malformed or unreadable input warnings"));

    let output = Command::new(env!("CARGO_BIN_EXE_toktop"))
        .env("HOME", home.path())
        .args(["summary", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["schema_version"], 1);
    let oc_json = json["harnesses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["harness"] == "opencode")
        .unwrap();
    assert_eq!(oc_json["status"], "found");
    assert_eq!(oc_json["warnings"], 1);
    assert!(oc_json.get("hint").is_none());
    assert_eq!(oc_json["usage"][0]["model"], "anthropic/claude-sonnet-4");
    assert_eq!(oc_json["usage"][0]["input"], 50);
    assert_eq!(oc_json["usage"][0]["output"], 20);
    assert_eq!(oc_json["usage"][0]["cache_read"], 80);
    assert_eq!(oc_json["usage"][0]["cache_write"], 10);
    assert_eq!(oc_json["usage"][1]["model"], "zai-coding-plan/glm-4.5");
    assert_eq!(oc_json["usage"][1]["input"], 100);
    assert_eq!(oc_json["usage"][1]["output"], 50);
    assert_eq!(oc_json["usage"][1]["cache_read"], 200);
    assert_eq!(oc_json["usage"][1]["cache_write"], 25);
}

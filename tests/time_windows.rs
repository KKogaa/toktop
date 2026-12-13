use std::fs;
use std::path::Path;
use std::process::Command;
use std::str::FromStr;

use rusqlite::Connection;
use toktop::cli::{summary_at, write_table};
use toktop::pricing::Prices;
use toktop::sources::{Harness, Roots};
use toktop::usage::{
    event_in_window, filter_window, now_ms, parse_timestamp_ms, UsageEvent, UsageTotals, Window,
};

fn make_event(harness: Harness, model: &str, timestamp: &str, input: u64) -> UsageEvent {
    UsageEvent {
        harness,
        model: model.to_string(),
        project: "/workspace/demo".to_string(),
        cwd: None,
        subagent: None,
        session: "sess-1".to_string(),
        timestamp: timestamp.to_string(),
        input,
        output: input * 2,
        cache_read: input * 3,
        cache_write: input * 4,
    }
}

fn format_utc_ms(ms: i64) -> String {
    let total_secs = ms.div_euclid(1_000);
    let rem_ms = ms.rem_euclid(1_000);
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(m <= 2);

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}.{rem_ms:03}Z")
}

fn write_multi_harness_fixture(home: &Path, now: i64) {
    let hour = 3_600_000_i64;
    let day = 24 * hour;

    let ts_2h = format_utc_ms(now - 2 * hour);
    let ts_10h = format_utc_ms(now - 10 * hour);
    let ts_3d_ms = now - 3 * day;
    let ts_15d = format_utc_ms(now - 15 * day);
    let ts_45d = format_utc_ms(now - 45 * day);

    // Claude Code: one event inside 5h (10 in), one inside 30d (40 in).
    let claude_dir = home.join(".claude/projects/demo-app");
    fs::create_dir_all(&claude_dir).unwrap();
    let claude_lines = format!(
        "{}\n{}\n",
        serde_json::json!({
            "type": "assistant",
            "timestamp": ts_2h,
            "cwd": "/workspace/demo",
            "sessionId": "s-claude",
            "requestId": "req-1",
            "message": {
                "id": "msg-1",
                "model": "claude-opus-5-5",
                "usage": {
                    "input_tokens": 10,
                    "output_tokens": 20,
                    "cache_read_input_tokens": 30,
                    "cache_creation_input_tokens": 40
                }
            }
        }),
        serde_json::json!({
            "type": "assistant",
            "timestamp": ts_15d,
            "cwd": "/workspace/demo",
            "sessionId": "s-claude",
            "requestId": "req-2",
            "message": {
                "id": "msg-2",
                "model": "claude-sonnet-4",
                "usage": {
                    "input_tokens": 40,
                    "output_tokens": 50,
                    "cache_read_input_tokens": 60,
                    "cache_creation_input_tokens": 70
                }
            }
        }),
    );
    fs::write(claude_dir.join("session.jsonl"), claude_lines).unwrap();

    // Antigravity: one event inside 24h (20 in), one older than 30d (50 in).
    let agy_logs = home.join(".gemini/antigravity-acp/brain/conv-1/.system_generated/logs");
    fs::create_dir_all(&agy_logs).unwrap();
    let agy_lines = format!(
        "{}\n{}\n",
        serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "created_at": ts_10h,
            "model": "gemini-3-pro",
            "input_tokens": 20,
            "output_tokens": 25,
            "cache_read_tokens": 35
        }),
        serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "created_at": ts_45d,
            "model": "gemini-3-flash",
            "input_tokens": 50,
            "output_tokens": 55,
            "cache_read_tokens": 65
        }),
    );
    fs::write(agy_logs.join("transcript.jsonl"), agy_lines).unwrap();

    // OpenCode SQLite: one event inside 7d (30 in).
    let db_path = home.join(".local/share/opencode/opencode.db");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE message (
            id TEXT PRIMARY KEY,
            session_id TEXT,
            data TEXT NOT NULL
        );",
    )
    .unwrap();
    let oc_data = serde_json::json!({
        "role": "assistant",
        "sessionID": "ses-oc",
        "providerID": "zai-coding-plan",
        "modelID": "glm-4.5",
        "path": { "cwd": "/workspace/demo" },
        "time": { "created": ts_3d_ms },
        "tokens": {
            "input": 30,
            "output": 30,
            "reasoning": 5,
            "cache": { "read": 45, "write": 15 }
        }
    })
    .to_string();
    conn.execute(
        "INSERT INTO message (id, session_id, data) VALUES (?1, ?2, ?3)",
        ("msg-oc-1", "ses-oc", oc_data),
    )
    .unwrap();
}

#[test]
fn rfc3339_parsing_handles_offsets_fractions_leap_years_and_invalid_inputs() {
    assert_eq!(parse_timestamp_ms("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(
        parse_timestamp_ms("2026-11-01T10:00:00Z"),
        Some(1_793_527_200_000)
    );
    assert_eq!(
        parse_timestamp_ms("2026-11-01t10:00:00.25z"),
        Some(1_793_527_200_250)
    );
    assert_eq!(
        parse_timestamp_ms("2026-11-01T10:00:00.123456789Z"),
        Some(1_793_527_200_123)
    );
    assert_eq!(
        parse_timestamp_ms("2026-11-01T15:30:00+05:30"),
        Some(1_793_527_200_000)
    );
    assert_eq!(
        parse_timestamp_ms("2026-11-01T05:00:00-05:00"),
        Some(1_793_527_200_000)
    );

    // Leap years vs non-leap years.
    assert!(parse_timestamp_ms("2024-02-29T12:00:00Z").is_some());
    assert!(parse_timestamp_ms("2000-02-29T00:00:00Z").is_some());
    assert_eq!(parse_timestamp_ms("2023-02-29T00:00:00Z"), None);
    assert_eq!(parse_timestamp_ms("1900-02-29T00:00:00Z"), None);

    // Invalid formats and out-of-range fields.
    for bad in [
        "",
        "not-a-timestamp",
        "2026-11-01 10:00:00Z",
        "2026-11-01T10:00:00",
        "2026-11-01T10:00:00.Z",
        "2026-11-01T10:00:00Zextra",
        "2026-13-01T10:00:00Z",
        "2026-00-01T10:00:00Z",
        "2026-04-31T10:00:00Z",
        "2026-11-01T24:00:00Z",
        "2026-11-01T10:60:00Z",
        "2026-11-01T10:00:60Z",
        "2026-11-01T10:00:00+24:00",
        "2026-11-01T10:00:00-05:60",
        "2026-11-01T10:00:00+0500",
    ] {
        assert_eq!(parse_timestamp_ms(bad), None, "expected None for {bad:?}");
    }
}

#[test]
fn window_from_str_accepts_valid_names_and_lists_them_on_error() {
    assert_eq!(Window::from_str("5h").unwrap(), Window::H5);
    assert_eq!(Window::from_str("24h").unwrap(), Window::H24);
    assert_eq!(Window::from_str("7d").unwrap(), Window::D7);
    assert_eq!(Window::from_str("30d").unwrap(), Window::D30);
    assert_eq!(Window::from_str("all").unwrap(), Window::All);
    assert_eq!(Window::from_str("all-time").unwrap(), Window::All);
    assert_eq!(Window::from_str("5H").unwrap(), Window::H5);

    let err = Window::from_str("3x").unwrap_err();
    for valid in ["5h", "24h", "7d", "30d", "all"] {
        assert!(err.contains(valid), "error {err:?} missing {valid}");
    }
}

#[test]
fn exact_window_boundaries_include_start_and_now_and_exclude_outside() {
    let now = parse_timestamp_ms("2026-11-30T12:00:00.000Z").unwrap();
    let hour = 3_600_000_i64;
    let day = 24 * hour;

    let cases = [
        ("future", now + 1, [false, false, false, false, true]),
        ("at_now", now, [true, true, true, true, true]),
        ("exact_5h", now - 5 * hour, [true, true, true, true, true]),
        (
            "past_5h",
            now - 5 * hour - 1,
            [false, true, true, true, true],
        ),
        (
            "exact_24h",
            now - 24 * hour,
            [false, true, true, true, true],
        ),
        (
            "past_24h",
            now - 24 * hour - 1,
            [false, false, true, true, true],
        ),
        ("exact_7d", now - 7 * day, [false, false, true, true, true]),
        (
            "past_7d",
            now - 7 * day - 1,
            [false, false, false, true, true],
        ),
        (
            "exact_30d",
            now - 30 * day,
            [false, false, false, true, true],
        ),
        (
            "past_30d",
            now - 30 * day - 1,
            [false, false, false, false, true],
        ),
    ];

    for (label, ts_ms, expected) in cases {
        let ev = make_event(Harness::ClaudeCode, "m", &format_utc_ms(ts_ms), 1);
        for (window, &want) in Window::ALL.iter().zip(expected.iter()) {
            assert_eq!(
                event_in_window(&ev, *window, now),
                want,
                "case {label} in window {window}"
            );
        }
    }

    let bad_ts = make_event(Harness::Agy, "m", "unparseable", 7);
    assert!(!event_in_window(&bad_ts, Window::H5, now));
    assert!(!event_in_window(&bad_ts, Window::D30, now));
    assert!(event_in_window(&bad_ts, Window::All, now));

    let events = vec![
        make_event(Harness::ClaudeCode, "m", &format_utc_ms(now - 5 * hour), 10),
        make_event(Harness::Agy, "m", &format_utc_ms(now - 5 * hour - 1), 100),
    ];
    let filtered = filter_window(&events, Window::H5, now);
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].input, 10);
}

#[test]
fn summary_at_aggregates_all_five_windows_and_single_window_across_harnesses() {
    let now = parse_timestamp_ms("2026-11-30T12:00:00.000Z").unwrap();
    let home = tempfile::tempdir().unwrap();
    write_multi_harness_fixture(home.path(), now);
    let roots = Roots {
        home: home.path().to_path_buf(),
    };

    let full = summary_at(&roots, None, now);
    assert_eq!(full.schema_version, 1);
    assert_eq!(full.windows.len(), 5);
    let names: Vec<&str> = full.windows.iter().map(|w| w.window.name()).collect();
    assert_eq!(names, vec!["5h", "24h", "7d", "30d", "all"]);

    // 5h: Claude (10, 20, 30, 40)
    assert_eq!(
        full.windows[0].totals,
        UsageTotals {
            input: 10,
            output: 20,
            cache_read: 30,
            cache_write: 40,
        }
    );
    // 24h: + agy (20, 25, 35, 0)
    assert_eq!(
        full.windows[1].totals,
        UsageTotals {
            input: 30,
            output: 45,
            cache_read: 65,
            cache_write: 40,
        }
    );
    // 7d: + OpenCode (30, 35 [30+5 reasoning], 45, 15)
    assert_eq!(
        full.windows[2].totals,
        UsageTotals {
            input: 60,
            output: 80,
            cache_read: 110,
            cache_write: 55,
        }
    );
    // 30d: + Claude (40, 50, 60, 70)
    assert_eq!(
        full.windows[3].totals,
        UsageTotals {
            input: 100,
            output: 130,
            cache_read: 170,
            cache_write: 125,
        }
    );
    // all: + agy (50, 55, 65, 0)
    assert_eq!(
        full.windows[4].totals,
        UsageTotals {
            input: 150,
            output: 185,
            cache_read: 235,
            cache_write: 125,
        }
    );

    // Single-window selection returns only that window and filters harnesses to it.
    for (idx, &window) in Window::ALL.iter().enumerate() {
        let single = summary_at(&roots, Some(window), now);
        assert_eq!(single.windows.len(), 1);
        assert_eq!(single.windows[0].window, window);
        assert_eq!(single.windows[0].totals, full.windows[idx].totals);

        let mut buf = Vec::new();
        write_table(&mut buf, &single, &Prices::builtin()).unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(text.contains(&format!("  {:<18}", window.name())));
    }

    let only_5h = summary_at(&roots, Some(Window::H5), now);
    let claude_5h = only_5h
        .harnesses
        .iter()
        .find(|h| h.harness == Harness::ClaudeCode)
        .unwrap();
    assert_eq!(claude_5h.usage.len(), 1);
    assert_eq!(claude_5h.usage[0].model, "claude-opus-5-5");
    assert_eq!(claude_5h.usage[0].input, 10);
    let agy_5h = only_5h
        .harnesses
        .iter()
        .find(|h| h.harness == Harness::Agy)
        .unwrap();
    assert!(agy_5h.usage.is_empty());
}

#[test]
fn empty_windows_display_zero_instead_of_being_omitted() {
    let now = parse_timestamp_ms("2026-11-30T12:00:00.000Z").unwrap();
    let home = tempfile::tempdir().unwrap();
    // Only one event older than 30 days, so 5h/24h/7d/30d are all empty.
    let claude_dir = home.path().join(".claude/projects/old-app");
    fs::create_dir_all(&claude_dir).unwrap();
    let old_line = serde_json::json!({
        "type": "assistant",
        "timestamp": "2026-01-01T00:00:00Z",
        "cwd": "/workspace/old",
        "sessionId": "s-old",
        "requestId": "req-old",
        "message": {
            "id": "msg-old",
            "model": "claude-opus-5-5",
            "usage": {
                "input_tokens": 99,
                "output_tokens": 11,
                "cache_read_input_tokens": 0,
                "cache_creation_input_tokens": 0
            }
        }
    });
    fs::write(claude_dir.join("session.jsonl"), format!("{old_line}\n")).unwrap();

    let roots = Roots {
        home: home.path().to_path_buf(),
    };
    let report = summary_at(&roots, None, now);
    assert_eq!(report.windows.len(), 5);
    for empty in &report.windows[..4] {
        assert_eq!(empty.totals, UsageTotals::default());
    }
    assert_eq!(report.windows[4].totals.input, 99);

    let mut buf = Vec::new();
    write_table(&mut buf, &report, &Prices::builtin()).unwrap();
    let text = String::from_utf8(buf).unwrap();
    for name in ["5h", "24h", "7d", "30d"] {
        let row = text
            .lines()
            .find(|l| l.trim_start().starts_with(&format!("{name} ")))
            .unwrap_or_else(|| panic!("missing zero row for {name} in:\n{text}"));
        let cells: Vec<&str> = row.split_whitespace().collect();
        // window, input, output, cache-r, cache-w, cache % (no tokens), est. cost, saved
        assert_eq!(
            cells,
            [name, "0", "0", "0", "0", "-", "$0.00", "$0.00"],
            "{text}"
        );
    }
}

#[test]
fn cli_summary_window_flag_filters_events_and_default_shows_all_five() {
    let now = now_ms();
    let recent = format_utc_ms(now - 60_000);
    let old = format_utc_ms(now - 48 * 3_600_000);

    let home = tempfile::tempdir().unwrap();
    let claude_dir = home.path().join(".claude/projects/cli-test");
    fs::create_dir_all(&claude_dir).unwrap();
    let lines = format!(
        "{}\n{}\n",
        serde_json::json!({
            "type": "assistant",
            "timestamp": recent,
            "cwd": "/workspace/cli",
            "sessionId": "s1",
            "requestId": "r-recent",
            "message": {
                "id": "m-recent",
                "model": "claude-opus-5-5",
                "usage": {
                    "input_tokens": 123,
                    "output_tokens": 45,
                    "cache_read_input_tokens": 6,
                    "cache_creation_input_tokens": 7
                }
            }
        }),
        serde_json::json!({
            "type": "assistant",
            "timestamp": old,
            "cwd": "/workspace/cli",
            "sessionId": "s1",
            "requestId": "r-old",
            "message": {
                "id": "m-old",
                "model": "claude-opus-5-5",
                "usage": {
                    "input_tokens": 900,
                    "output_tokens": 100,
                    "cache_read_input_tokens": 0,
                    "cache_creation_input_tokens": 0
                }
            }
        }),
    );
    fs::write(claude_dir.join("session.jsonl"), lines).unwrap();

    // No --window flag: all five windows shown.
    let all_out = Command::new(env!("CARGO_BIN_EXE_toktop"))
        .env("HOME", home.path())
        .args(["summary", "--json"])
        .output()
        .unwrap();
    assert!(all_out.status.success());
    let all_json: serde_json::Value = serde_json::from_slice(&all_out.stdout).unwrap();
    assert_eq!(all_json["schema_version"], 1);
    let windows = all_json["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 5);
    assert_eq!(windows[0]["window"], "5h");
    assert_eq!(windows[0]["totals"]["input"], 123);
    assert_eq!(windows[1]["window"], "24h");
    assert_eq!(windows[1]["totals"]["input"], 123);
    assert_eq!(windows[2]["window"], "7d");
    assert_eq!(windows[2]["totals"]["input"], 1023);
    assert_eq!(windows[3]["window"], "30d");
    assert_eq!(windows[3]["totals"]["input"], 1023);
    assert_eq!(windows[4]["window"], "all");
    assert_eq!(windows[4]["totals"]["input"], 1023);

    // --window 5h: only the last 5h event is totaled.
    let h5_out = Command::new(env!("CARGO_BIN_EXE_toktop"))
        .env("HOME", home.path())
        .args(["summary", "--window", "5h", "--json"])
        .output()
        .unwrap();
    assert!(h5_out.status.success());
    let h5_json: serde_json::Value = serde_json::from_slice(&h5_out.stdout).unwrap();
    let h5_windows = h5_json["windows"].as_array().unwrap();
    assert_eq!(h5_windows.len(), 1);
    assert_eq!(h5_windows[0]["window"], "5h");
    assert_eq!(h5_windows[0]["totals"]["input"], 123);
    assert_eq!(h5_json["harnesses"][0]["usage"][0]["input"], 123);

    // Plain text table with no --window shows all five windows.
    let text_out = Command::new(env!("CARGO_BIN_EXE_toktop"))
        .env("HOME", home.path())
        .arg("summary")
        .output()
        .unwrap();
    assert!(text_out.status.success());
    let text = String::from_utf8(text_out.stdout).unwrap();
    for name in ["5h", "24h", "7d", "30d", "all"] {
        assert!(
            text.contains(&format!("  {name:<18}")),
            "missing {name} in:\n{text}"
        );
    }
}

#[test]
fn cli_invalid_window_exits_with_code_2_and_lists_valid_windows() {
    let home = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_toktop"))
        .env("HOME", home.path())
        .args(["summary", "--window", "3x"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr).unwrap();
    for valid in ["5h", "24h", "7d", "30d", "all"] {
        assert!(
            stderr.contains(valid),
            "stderr {stderr:?} did not list valid window {valid}"
        );
    }
}
